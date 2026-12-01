use std::time::Duration;

use anyhow::Context;

use kafka_tui::app::state::OffsetMode;
use kafka_tui::kafka::{KafkaClient, KafkaConfig};
use rdkafka::consumer::{BaseConsumer, CommitMode, Consumer};
use rdkafka::producer::{FutureProducer, FutureRecord};
use rdkafka::{ClientConfig, Offset, TopicPartitionList};

#[tokio::test]
#[ignore = "requires a disposable broker via KAFKA_TEST_BROKERS"]
async fn topic_admin_browsing_and_inactive_group_offsets() -> anyhow::Result<()> {
    let brokers = std::env::var("KAFKA_TEST_BROKERS")?;
    let topic = format!("kafka-tui-test-{}", uuid::Uuid::new_v4());
    let group = format!("{topic}-group");
    let client = KafkaClient::new(KafkaConfig {
        brokers: brokers.clone(),
        consumer_group: None,
        security: Default::default(),
        connection_timeout_ms: 5_000,
        request_timeout_ms: 5_000,
    })
    .await?;
    client
        .test_connection()
        .await
        .context("Connect to test broker")?;
    client
        .create_topic(&topic, 2, 1)
        .await
        .context("Create test topic")?;

    let result = verify_topic(&client, &brokers, &topic, &group).await;
    let cleanup = client.delete_topic(&topic).await;
    result?;
    cleanup.context("Delete test topic")?;
    Ok(())
}

async fn verify_topic(
    client: &KafkaClient,
    brokers: &str,
    topic: &str,
    group: &str,
) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !client
            .get_topic_details(topic)
            .await
            .is_ok_and(|detail| detail.partitions.len() == 2)
        {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .context("Wait for test topic metadata")?;

    client
        .alter_topic_config(
            topic,
            &[
                ("retention.ms".into(), "86400000".into()),
                ("segment.ms".into(), "7200000".into()),
            ],
        )
        .await
        .context("Set both topic overrides")?;
    client
        .alter_topic_config(topic, &[("segment.ms".into(), "3600000".into())])
        .await
        .context("Edit only segment.ms")?;
    let detail = client
        .get_topic_details(topic)
        .await
        .context("Read modified topic config")?;
    assert!(detail
        .config
        .contains(&("retention.ms".into(), "86400000".into())));
    assert!(detail
        .config
        .contains(&("segment.ms".into(), "3600000".into())));

    let producer: FutureProducer = ClientConfig::new()
        .set("bootstrap.servers", brokers)
        .create()?;
    let now = chrono::Utc::now().timestamp_millis();
    for (partition, value, seconds_ago) in [
        (0, "a", 5),
        (0, "b", 4),
        (0, "c", 3),
        (1, "d", 2),
        (1, "e", 1),
    ] {
        let record = FutureRecord::<str, str>::to(topic)
            .payload(value)
            .partition(partition)
            .timestamp(now - seconds_ago * 1_000);
        producer
            .send(record, Duration::from_secs(5))
            .await
            .map_err(|(error, _)| error)?;
    }
    let batch = client
        .fetch_messages(topic, OffsetMode::Latest, None, 2)
        .await
        .context("Read latest messages")?;
    assert_eq!(batch.warning, None);
    assert_eq!(
        batch
            .messages
            .iter()
            .map(|record| record.value.as_str())
            .collect::<Vec<_>>(),
        ["e", "d"]
    );

    let consumer: BaseConsumer = ClientConfig::new()
        .set("bootstrap.servers", brokers)
        .set("group.id", group)
        .set("enable.auto.commit", "false")
        .create()?;
    let mut commits = TopicPartitionList::new();
    commits.add_partition_offset(topic, 0, Offset::Offset(1))?;
    commits.add_partition_offset(topic, 1, Offset::Offset(1))?;
    consumer
        .commit(&commits, CommitMode::Sync)
        .context("Commit offsets without active members")?;
    drop(consumer);

    let lag = client
        .get_consumer_group_details(group)
        .await
        .context("Read inactive consumer group")?
        .offsets
        .map_err(anyhow::Error::msg)
        .context("Read committed offsets")?;
    assert_eq!(
        lag.iter()
            .map(|entry| (entry.partition, entry.lag()))
            .collect::<Vec<_>>(),
        [(0, Some(2)), (1, Some(1))]
    );
    assert_eq!(
        client
            .list_brokers()
            .await?
            .0
            .iter()
            .filter(|broker| broker.is_controller)
            .count(),
        1
    );

    assert!(client
        .fetch_messages(topic, OffsetMode::Latest, Some(99), 2)
        .await
        .is_err());

    client
        .delete_records(topic, 1)
        .await
        .context("Purge records before offset 1")?;
    let detail = client
        .get_topic_details(topic)
        .await
        .context("Read offset after purge")?;
    assert!(detail
        .partitions
        .iter()
        .all(|partition| partition.low_watermark == Some(1)));
    client
        .delete_records(topic, i64::MAX)
        .await
        .context("Purge all existing records")?;
    let empty = client
        .fetch_messages(topic, OffsetMode::Latest, None, 2)
        .await?;
    assert_eq!(empty.warning, None);
    assert!(empty.messages.is_empty());
    Ok(())
}
