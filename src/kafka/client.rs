use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use rdkafka::admin::{
    AdminClient, AdminOptions, AlterConfig, NewPartitions,
    NewTopic, ResourceSpecifier, TopicReplication,
};
use rdkafka::client::ClientContext;
use rdkafka::config::{ClientConfig, RDKafkaLogLevel};
use rdkafka::consumer::{BaseConsumer, Consumer, ConsumerContext};
use rdkafka::message::{Headers, Message};
use rdkafka::producer::{FutureProducer, FutureRecord, ProducerContext};
use rdkafka::TopicPartitionList;

use crate::app::state::{
    BrokerInfo, ConsumerGroupDetail, ConsumerGroupInfo, GroupMember, KafkaMessage, OffsetMode,
    PartitionInfo, PartitionOffset, TopicDetail, TopicInfo, TopicPartition,
};
use crate::error::{AppError, AppResult};
use crate::kafka::config::{KafkaConfig, KafkaSaslMechanism, SecurityConfig};

/// Custom Kafka context that routes rdkafka logs to tracing.
#[derive(Clone)]
struct LoggingContext;

impl ClientContext for LoggingContext {
    fn log(&self, level: RDKafkaLogLevel, fac: &str, msg: &str) {
        match level {
            RDKafkaLogLevel::Emerg | RDKafkaLogLevel::Alert | RDKafkaLogLevel::Critical => {
                tracing::error!(target: "rdkafka", facility = fac, "{}", msg);
            }
            RDKafkaLogLevel::Error => {
                tracing::error!(target: "rdkafka", facility = fac, "{}", msg);
            }
            RDKafkaLogLevel::Warning | RDKafkaLogLevel::Notice => {
                tracing::warn!(target: "rdkafka", facility = fac, "{}", msg);
            }
            RDKafkaLogLevel::Info => {
                tracing::debug!(target: "rdkafka", facility = fac, "{}", msg);
            }
            RDKafkaLogLevel::Debug => {
                tracing::debug!(target: "rdkafka", facility = fac, "{}", msg);
            }
        }
    }

    fn error(&self, err: rdkafka::error::KafkaError, msg: &str) {
        tracing::warn!(target: "rdkafka", error = %err, "{}", msg);
    }
}

impl ConsumerContext for LoggingContext {}

impl ProducerContext for LoggingContext {
    type DeliveryOpaque = ();
    fn delivery(&self, _: &rdkafka::producer::DeliveryResult<'_>, _: ()) {}
}

pub struct KafkaClient {
    config: KafkaConfig,
    admin: AdminClient<LoggingContext>,
    producer: FutureProducer<LoggingContext>,
    /// Shared consumer for metadata and watermark queries.
    /// Not used for assign/poll operations (those need per-request consumers).
    consumer: Arc<BaseConsumer<LoggingContext>>,
}

impl KafkaClient {
    pub async fn new(config: KafkaConfig) -> AppResult<Arc<Self>> {
        debug_assert!(!config.brokers.is_empty(), "brokers must not be empty");
        let mut base = Self::base_config(&config);

        let admin = base.clone()
            .create_with_context(LoggingContext)
            .map_err(|e| AppError::Kafka(format!("Admin client: {}", e)))?;

        let producer = base
            .set("message.timeout.ms", "5000")
            .create_with_context(LoggingContext)
            .map_err(|e| AppError::Kafka(format!("Producer: {}", e)))?;

        let consumer = Arc::new(Self::create_metadata_consumer(&config)?);

        Ok(Arc::new(Self { config, admin, producer, consumer }))
    }

    fn base_config(config: &KafkaConfig) -> ClientConfig {
        let mut client_config = ClientConfig::new();
        client_config
            .set("bootstrap.servers", &config.brokers)
            .set("socket.timeout.ms", config.connection_timeout_ms.to_string())
            .set("request.timeout.ms", config.request_timeout_ms.to_string())
            .set("socket.connection.setup.timeout.ms", "5000")
            .set("reconnect.backoff.ms", "100")
            .set("reconnect.backoff.max.ms", "1000");

        match &config.security {
            SecurityConfig::None => {}
            SecurityConfig::SaslPlain { username, password } => {
                client_config
                    .set("security.protocol", "SASL_PLAINTEXT")
                    .set("sasl.mechanism", "PLAIN")
                    .set("sasl.username", username)
                    .set("sasl.password", password);
            }
            SecurityConfig::SaslScram256 { username, password } => {
                client_config
                    .set("security.protocol", "SASL_PLAINTEXT")
                    .set("sasl.mechanism", "SCRAM-SHA-256")
                    .set("sasl.username", username)
                    .set("sasl.password", password);
            }
            SecurityConfig::SaslScram512 { username, password } => {
                client_config
                    .set("security.protocol", "SASL_PLAINTEXT")
                    .set("sasl.mechanism", "SCRAM-SHA-512")
                    .set("sasl.username", username)
                    .set("sasl.password", password);
            }
            SecurityConfig::Ssl { ca_location, cert_location, key_location, key_password } => {
                client_config.set("security.protocol", "SSL");
                if let Some(loc) = ca_location { client_config.set("ssl.ca.location", loc); }
                if let Some(loc) = cert_location {
                    client_config.set("ssl.certificate.location", loc);
                }
                if let Some(loc) = key_location { client_config.set("ssl.key.location", loc); }
                if let Some(pwd) = key_password { client_config.set("ssl.key.password", pwd); }
            }
            SecurityConfig::SaslSsl { mechanism, username, password, ca_location } => {
                let mech = match mechanism {
                    KafkaSaslMechanism::Plain => "PLAIN",
                    KafkaSaslMechanism::ScramSha256 => "SCRAM-SHA-256",
                    KafkaSaslMechanism::ScramSha512 => "SCRAM-SHA-512",
                };
                client_config
                    .set("security.protocol", "SASL_SSL")
                    .set("sasl.mechanism", mech)
                    .set("sasl.username", username)
                    .set("sasl.password", password);
                if let Some(loc) = ca_location { client_config.set("ssl.ca.location", loc); }
            }
        }
        client_config
    }

    /// Create a consumer for metadata-only queries (no assign/poll).
    fn create_metadata_consumer(
        config: &KafkaConfig,
    ) -> AppResult<BaseConsumer<LoggingContext>> {
        Self::create_consumer(config, None)
    }

    /// Create a consumer with an optional group.id override.
    fn create_consumer(
        config: &KafkaConfig,
        group_id_override: Option<&str>,
    ) -> AppResult<BaseConsumer<LoggingContext>> {
        let group_id = group_id_override
            .or(config.consumer_group.as_deref())
            .unwrap_or("kafka-tui-temp");
        Self::base_config(config)
            .set("group.id", group_id)
            .set("enable.auto.commit", "false")
            .create_with_context(LoggingContext)
            .map_err(|e| AppError::Kafka(format!("Consumer: {}", e)))
    }

    pub async fn test_connection(&self) -> AppResult<()> {
        let consumer = self.consumer.clone();
        tokio::task::spawn_blocking(move || {
            consumer
                .fetch_metadata(None, Duration::from_secs(10))
                .map_err(|e| AppError::Kafka(format!("Connection failed: {}", e)))?;
            Ok(())
        })
        .await
        .map_err(|e| AppError::Kafka(format!("Connection task failed: {}", e)))?
    }

    pub async fn list_topics(&self) -> AppResult<Vec<TopicInfo>> {
        let consumer = self.consumer.clone();
        tokio::task::spawn_blocking(move || {
            let metadata = consumer
                .fetch_metadata(None, Duration::from_secs(30))
                .map_err(|e| AppError::Kafka(format!("Metadata fetch failed: {}", e)))?;

            let mut topics: Vec<_> = metadata.topics().iter().map(|t| {
                let partitions = t.partitions();
                TopicInfo {
                    name: t.name().to_string(),
                    partition_count: partitions.len() as i32,
                    replication_factor: partitions.first()
                        .map(|p| p.replicas().len() as i32)
                        .unwrap_or(0),
                    message_count: None,
                    is_internal: t.name().starts_with("__"),
                }
            }).collect();

            topics.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(topics)
        })
        .await
        .map_err(|e| AppError::Kafka(format!("List topics task failed: {}", e)))?
    }

    pub async fn create_topic(
        &self, name: &str, partitions: i32, replication: i32,
    ) -> AppResult<()> {
        debug_assert!(!name.is_empty(), "topic name must not be empty");
        debug_assert!(partitions > 0, "partitions must be positive");
        debug_assert!(replication > 0, "replication factor must be positive");
        let topic = NewTopic::new(name, partitions, TopicReplication::Fixed(replication));
        let opts = AdminOptions::new().operation_timeout(Some(Duration::from_secs(30)));

        let results = self.admin.create_topics(&[topic], &opts).await
            .map_err(|e| AppError::Kafka(format!("Create topic failed: {}", e)))?;

        for r in results {
            if let Err((_, e)) = r {
                return Err(AppError::Kafka(format!("Create topic failed: {:?}", e)));
            }
        }
        Ok(())
    }

    pub async fn delete_topic(&self, name: &str) -> AppResult<()> {
        debug_assert!(!name.is_empty(), "topic name must not be empty");
        let opts = AdminOptions::new().operation_timeout(Some(Duration::from_secs(30)));

        let results = self.admin.delete_topics(&[name], &opts).await
            .map_err(|e| AppError::Kafka(format!("Delete topic failed: {}", e)))?;

        for r in results {
            if let Err((_, e)) = r {
                return Err(AppError::Kafka(format!("Delete topic failed: {:?}", e)));
            }
        }
        Ok(())
    }

    pub async fn fetch_messages(
        &self,
        topic: &str,
        offset_mode: OffsetMode,
        partition: Option<i32>,
        limit: usize,
    ) -> AppResult<Vec<KafkaMessage>> {
        debug_assert!(!topic.is_empty(), "topic must not be empty");
        debug_assert!(limit > 0, "limit must be positive");
        tracing::debug!(topic, ?offset_mode, ?partition, limit, "Fetching messages");
        let config = self.config.clone();
        let topic = topic.to_string();

        tokio::task::spawn_blocking(move || {
            let consumer = Self::create_consumer(&config, None)?;

            let metadata = consumer
                .fetch_metadata(Some(&topic), Duration::from_secs(10))
                .map_err(|e| AppError::Kafka(format!("Topic metadata: {}", e)))?;

            let topic_meta = metadata.topics().first()
                .ok_or_else(|| AppError::Kafka("Topic not found".into()))?;

            let partitions: Vec<i32> = partition
                .map(|p| vec![p])
                .unwrap_or_else(|| topic_meta.partitions().iter().map(|p| p.id()).collect());

            let mut tpl = TopicPartitionList::new();
            for &p in &partitions {
                tpl.add_partition(&topic, p);
                let offset = match &offset_mode {
                    OffsetMode::Earliest => rdkafka::Offset::Beginning,
                    OffsetMode::Specific(o) => rdkafka::Offset::Offset(*o),
                    OffsetMode::Timestamp(ts) => rdkafka::Offset::Offset(ts.timestamp_millis()),
                    OffsetMode::Latest => {
                        let (low, high) = consumer
                            .fetch_watermarks(&topic, p, Duration::from_secs(10))
                            .map_err(|e| AppError::Kafka(format!("Watermarks: {}", e)))?;
                        tracing::debug!(
                            topic, partition = p,
                            low_watermark = low, high_watermark = high,
                            "Watermark fetched",
                        );
                        rdkafka::Offset::Offset((high - limit as i64).max(low))
                    }
                };
                tpl.set_partition_offset(&topic, p, offset)
                    .map_err(|e| AppError::Kafka(format!("Set offset: {}", e)))?;
            }

            consumer.assign(&tpl)
                .map_err(|e| AppError::Kafka(format!("Assign: {}", e)))?;

            let mut messages = Vec::with_capacity(limit);
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut consecutive_nones: u32 = 0;

            while messages.len() < limit && std::time::Instant::now() < deadline {
                match consumer.poll(Duration::from_millis(100)) {
                    Some(Ok(msg)) => {
                        messages.push(Self::parse_message(&msg));
                        consecutive_nones = 0;
                    }
                    Some(Err(e)) => {
                        tracing::warn!(topic, error = %e, "Poll error");
                    }
                    None if messages.is_empty() => continue,
                    None => {
                        consecutive_nones += 1;
                        if consecutive_nones >= 5 {
                            break;
                        }
                    }
                }
            }

            tracing::debug!(topic, fetched = messages.len(), "Messages fetched");
            consumer.unassign().ok();
            Ok(messages)
        })
        .await
        .map_err(|e| AppError::Kafka(format!("Fetch messages task failed: {}", e)))?
    }

    fn parse_message(msg: &rdkafka::message::BorrowedMessage<'_>) -> KafkaMessage {
        KafkaMessage {
            partition: msg.partition(),
            offset: msg.offset(),
            timestamp: msg.timestamp().to_millis()
                .and_then(chrono::DateTime::from_timestamp_millis),
            key: msg.key().map(|k| String::from_utf8_lossy(k).into()),
            value: msg.payload().map(|v| String::from_utf8_lossy(v).into()).unwrap_or_default(),
            headers: msg.headers().map(|h| {
                h.iter()
                    .filter_map(|hdr| {
                        hdr.value.map(|v| (hdr.key.into(), String::from_utf8_lossy(v).into()))
                    })
                    .collect()
            }).unwrap_or_default(),
        }
    }

    pub async fn produce_message(
        &self,
        topic: &str,
        key: Option<&str>,
        value: &str,
        headers: &HashMap<String, String>,
    ) -> AppResult<()> {
        debug_assert!(!topic.is_empty(), "topic must not be empty");
        let mut record: FutureRecord<'_, str, str> = FutureRecord::to(topic).payload(value);
        if let Some(k) = key {
            record = record.key(k);
        }

        let owned_headers = headers.iter().fold(
            rdkafka::message::OwnedHeaders::new(),
            |h, (k, v)| h.insert(rdkafka::message::Header { key: k, value: Some(v.as_bytes()) })
        );

        let delivery = self.producer
            .send(record.headers(owned_headers), Duration::from_secs(5))
            .await
            .map_err(|(e, _)| AppError::Kafka(format!("Produce failed: {}", e)))?;

        tracing::debug!(
            topic, partition = delivery.partition,
            offset = delivery.offset, "Message produced",
        );
        Ok(())
    }

    pub async fn list_consumer_groups(&self) -> AppResult<Vec<ConsumerGroupInfo>> {
        let consumer = self.consumer.clone();
        tokio::task::spawn_blocking(move || {
            let groups = consumer.client()
                .fetch_group_list(None, Duration::from_secs(30))
                .map_err(|e| AppError::Kafka(format!("Fetch groups: {}", e)))?;

            Ok(groups.groups().iter()
                .filter(|g| g.name() != "kafka-tui-browser" && g.name() != "kafka-tui-temp")
                .map(|g| ConsumerGroupInfo {
                    group_id: g.name().into(),
                    state: g.state().into(),
                    members_count: g.members().len(),
                    topics: vec![],
                    total_lag: 0,
                })
                .collect())
        })
        .await
        .map_err(|e| AppError::Kafka(format!("List consumer groups task failed: {}", e)))?
    }

    pub async fn get_topic_details(&self, topic_name: &str) -> AppResult<TopicDetail> {
        let topic_name = topic_name.to_string();

        // First get partition info using spawn_blocking
        let partitions = tokio::task::spawn_blocking({
            let consumer = self.consumer.clone();
            let topic_name = topic_name.clone();
            move || {
                let metadata = consumer
                    .fetch_metadata(Some(&topic_name), Duration::from_secs(10))
                    .map_err(|e| AppError::Kafka(format!("Metadata fetch: {}", e)))?;

                let topic_meta = metadata.topics().first()
                    .ok_or_else(|| AppError::Kafka("Topic not found".into()))?;

                let mut partitions = Vec::new();
                for p in topic_meta.partitions() {
                    let (low, high) = match consumer
                        .fetch_watermarks(&topic_name, p.id(), Duration::from_secs(5))
                    {
                        Ok(wm) => wm,
                        Err(e) => {
                            tracing::warn!(
                                topic = topic_name, partition = p.id(),
                                error = %e, "Failed to fetch watermarks, using 0"
                            );
                            (0, 0)
                        }
                    };

                    partitions.push(PartitionInfo {
                        id: p.id(),
                        leader: p.leader(),
                        replicas: p.replicas().to_vec(),
                        isr: p.isr().to_vec(),
                        low_watermark: low,
                        high_watermark: high,
                    });
                }

                partitions.sort_by_key(|p| p.id);
                Ok::<_, AppError>(partitions)
            }
        })
        .await
        .map_err(|e| AppError::Kafka(format!("Get topic details task failed: {}", e)))??;

        // Fetch config using admin API (already async)
        let topic_config = match self.get_topic_config(&topic_name).await {
            Ok(config) => config,
            Err(e) => {
                tracing::warn!(
                    topic = topic_name, error = %e,
                    "Failed to fetch topic config"
                );
                vec![]
            }
        };

        Ok(TopicDetail {
            name: topic_name.clone(),
            partitions,
            config: topic_config,
            is_internal: topic_name.starts_with("__"),
        })
    }

    async fn get_topic_config(&self, topic_name: &str) -> AppResult<Vec<(String, String)>> {
        use rdkafka::admin::ResourceSpecifier;

        let opts = AdminOptions::new().operation_timeout(Some(Duration::from_secs(10)));
        let resource = ResourceSpecifier::Topic(topic_name);

        let results = self.admin.describe_configs([&resource], &opts).await
            .map_err(|e| AppError::Kafka(format!("Describe config: {}", e)))?;

        let mut config = Vec::new();
        for result in results {
            match result {
                Ok(resource) => {
                    for entry in resource.entries {
                        if let Some(value) = entry.value {
                            config.push((entry.name, value));
                        }
                    }
                }
                Err(e) => return Err(AppError::Kafka(format!("Config error: {:?}", e))),
            }
        }

        config.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(config)
    }

    pub async fn get_consumer_group_details(
        &self,
        group_id: &str,
    ) -> AppResult<ConsumerGroupDetail> {
        let group_id_owned = group_id.to_string();

        // Get group description using spawn_blocking
        let (state, members) = tokio::task::spawn_blocking({
            let consumer = self.consumer.clone();
            let group_id = group_id_owned.clone();
            move || {
                let groups = consumer.client()
                    .fetch_group_list(Some(&group_id), Duration::from_secs(10))
                    .map_err(|e| AppError::Kafka(format!("Fetch group: {}", e)))?;

                let group = groups.groups().iter()
                    .find(|g| g.name() == group_id)
                    .ok_or_else(|| AppError::Kafka("Group not found".into()))?;

                let state = group.state().to_string();
                let members: Vec<GroupMember> = group.members().iter().map(|m| {
                    GroupMember {
                        member_id: m.id().to_string(),
                        client_id: m.client_id().to_string(),
                        client_host: m.client_host().to_string(),
                        assignments: Self::parse_member_assignment(m.assignment().unwrap_or(&[])),
                    }
                }).collect();

                Ok::<_, AppError>((state, members))
            }
        })
        .await
        .map_err(|e| AppError::Kafka(format!("Get group details task failed: {}", e)))??;

        // Get committed offsets for the group
        let offsets = match self.get_group_offsets(&group_id_owned).await {
            Ok(offsets) => offsets,
            Err(e) => {
                tracing::warn!(
                    group_id = group_id_owned, error = %e,
                    "Failed to fetch group offsets"
                );
                vec![]
            }
        };

        Ok(ConsumerGroupDetail {
            group_id: group_id_owned,
            state,
            coordinator: None,
            members,
            offsets,
        })
    }

    /// Parse consumer group member assignment from binary protocol data.
    ///
    /// Parses version 0 of the consumer protocol assignment format.
    /// Applies upper bounds on topic and partition counts to guard against
    /// malformed or malicious payloads.
    fn parse_member_assignment(data: &[u8]) -> Vec<TopicPartition> {
        // Reasonable upper bounds for untrusted binary data.
        const MAX_TOPICS: usize = 10_000;
        const MAX_PARTITIONS_PER_TOPIC: usize = 10_000;

        // Format: version(2) + topic_count(4)
        //   + [topic_name_len(2) + topic_name + partition_count(4) + [partition(4)]]
        if data.len() < 6 {
            return vec![];
        }

        let mut result = Vec::new();
        let mut pos = 2; // skip version

        if pos + 4 > data.len() { return result; }
        let raw_topic_count = i32::from_be_bytes(
            [data[pos], data[pos+1], data[pos+2], data[pos+3]],
        );
        pos += 4;
        if raw_topic_count < 0 { return result; }
        let topic_count = (raw_topic_count as usize).min(MAX_TOPICS);

        for _ in 0..topic_count {
            if pos + 2 > data.len() { break; }
            let raw_topic_len = i16::from_be_bytes([data[pos], data[pos+1]]);
            pos += 2;
            if raw_topic_len < 0 { break; }
            let topic_len = raw_topic_len as usize;

            if pos + topic_len > data.len() { break; }
            let topic = String::from_utf8_lossy(&data[pos..pos+topic_len]).to_string();
            pos += topic_len;

            if pos + 4 > data.len() { break; }
            let raw_partition_count = i32::from_be_bytes(
                [data[pos], data[pos+1], data[pos+2], data[pos+3]],
            );
            pos += 4;
            if raw_partition_count < 0 { break; }
            let partition_count = (raw_partition_count as usize).min(MAX_PARTITIONS_PER_TOPIC);

            for _ in 0..partition_count {
                if pos + 4 > data.len() { break; }
                let partition = i32::from_be_bytes(
                    [data[pos], data[pos+1], data[pos+2], data[pos+3]],
                );
                pos += 4;
                result.push(TopicPartition { topic: topic.clone(), partition });
            }
        }

        result
    }

    async fn get_group_offsets(&self, group_id: &str) -> AppResult<Vec<PartitionOffset>> {
        let config = self.config.clone();
        let group_id = group_id.to_string();

        tokio::task::spawn_blocking(move || {
            let consumer = Self::create_consumer(
                &config,
                Some(&group_id),
            )?;

            let committed = consumer
                .committed(Duration::from_secs(10))
                .map_err(|e| AppError::Kafka(format!("Fetch committed: {}", e)))?;

            let mut offsets = Vec::new();
            for elem in committed.elements() {
                let current_offset = match elem.offset() {
                    rdkafka::Offset::Offset(o) => o,
                    _ => continue,
                };

                // Get log end offset (high watermark)
                let (_, high) = match consumer
                    .fetch_watermarks(elem.topic(), elem.partition(), Duration::from_secs(5))
                {
                    Ok(wm) => wm,
                    Err(e) => {
                        tracing::warn!(
                            topic = elem.topic(), partition = elem.partition(),
                            error = %e, "Failed to fetch watermarks for lag, using 0"
                        );
                        (0, 0)
                    }
                };

                offsets.push(PartitionOffset {
                    topic: elem.topic().to_string(),
                    partition: elem.partition(),
                    current_offset,
                    log_end_offset: high,
                    lag: (high - current_offset).max(0),
                });
            }

            offsets.sort_by(|a, b| (&a.topic, a.partition).cmp(&(&b.topic, b.partition)));
            Ok(offsets)
        })
        .await
        .map_err(|e| AppError::Kafka(format!("Get group offsets task failed: {}", e)))?
    }

    pub async fn list_brokers(&self) -> AppResult<(Vec<BrokerInfo>, Option<String>)> {
        let consumer = self.consumer.clone();
        tokio::task::spawn_blocking(move || {
            let metadata = consumer
                .fetch_metadata(None, Duration::from_secs(10))
                .map_err(|e| AppError::Kafka(format!("Metadata fetch: {}", e)))?;

            let controller_id = metadata.orig_broker_id();

            let brokers: Vec<BrokerInfo> = metadata.brokers().iter().map(|b| {
                BrokerInfo {
                    id: b.id(),
                    host: b.host().to_string(),
                    port: b.port(),
                    is_controller: b.id() == controller_id,
                }
            }).collect();

            Ok((brokers, None)) // cluster_id not easily available in rdkafka
        })
        .await
        .map_err(|e| AppError::Kafka(format!("List brokers task failed: {}", e)))?
    }

    pub fn brokers(&self) -> &str {
        &self.config.brokers
    }

    /// Increase the number of partitions for a topic
    pub async fn add_partitions(&self, topic: &str, new_count: i32) -> AppResult<()> {
        debug_assert!(!topic.is_empty(), "topic must not be empty");
        debug_assert!(new_count > 0, "new_count must be positive");
        let new_count: usize = usize::try_from(new_count)
            .map_err(|_| AppError::Kafka("Partition count must be >= 0".into()))?;
        let partitions = NewPartitions::new(topic, new_count);
        let opts = AdminOptions::new().operation_timeout(Some(Duration::from_secs(30)));

        let results = self.admin.create_partitions(&[partitions], &opts).await
            .map_err(|e| AppError::Kafka(format!("Add partitions failed: {}", e)))?;

        for r in results {
            if let Err((_, e)) = r {
                return Err(AppError::Kafka(format!("Add partitions failed: {:?}", e)));
            }
        }
        Ok(())
    }

    /// Alter topic configuration
    pub async fn alter_topic_config(
        &self,
        topic: &str,
        configs: &[(String, String)],
    ) -> AppResult<()> {
        debug_assert!(!topic.is_empty(), "topic must not be empty");
        debug_assert!(!configs.is_empty(), "configs must not be empty");
        let resource = ResourceSpecifier::Topic(topic);
        let alter_config = configs.iter().fold(
            AlterConfig::new(resource),
            |acc, (k, v)| acc.set(k, v)
        );

        let opts = AdminOptions::new().operation_timeout(Some(Duration::from_secs(30)));

        let results = self.admin.alter_configs(&[alter_config], &opts).await
            .map_err(|e| AppError::Kafka(format!("Alter config failed: {}", e)))?;

        for r in results {
            if let Err((_, err)) = r {
                return Err(AppError::Kafka(format!("Alter config failed: {:?}", err)));
            }
        }
        Ok(())
    }

    /// Delete records (purge) from a topic up to specified offsets
    pub async fn delete_records(&self, topic: &str, before_offset: i64) -> AppResult<()> {
        if before_offset < 0 {
            return Err(AppError::Kafka("Offset must be >= 0".into()));
        }

        let consumer = self.consumer.clone();
        let topic = topic.to_string();

        tokio::task::spawn_blocking(move || {
            let metadata = consumer
                .fetch_metadata(Some(&topic), Duration::from_secs(10))
                .map_err(|e| AppError::Kafka(format!("Metadata fetch: {}", e)))?;

            let topic_meta = metadata.topics().iter()
                .find(|t| t.name() == topic)
                .ok_or_else(|| AppError::Kafka("Topic not found".into()))?;

            let mut tpl = TopicPartitionList::new();
            for p in topic_meta.partitions() {
                let (_, high) = consumer
                    .fetch_watermarks(&topic, p.id(), Duration::from_secs(5))
                    .map_err(|e| AppError::Kafka(format!("Fetch watermarks: {}", e)))?;

                let offset = before_offset.min(high);
                tpl.add_partition_offset(&topic, p.id(), rdkafka::Offset::Offset(offset))
                    .map_err(|e| AppError::Kafka(format!("Set offset: {}", e)))?;
            }

            // Get raw pointer to pass to the FFI module
            let client_ptr = consumer.client().native_ptr() as usize;
            super::admin_ffi::delete_records(client_ptr, tpl, 30_000)
        })
        .await
        .map_err(|e| AppError::Kafka(format!("DeleteRecords task failed: {}", e)))?
    }
}
