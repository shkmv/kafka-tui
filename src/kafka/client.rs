use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rdkafka::admin::{
    AdminClient, AdminOptions, NewPartitions,
    NewTopic, TopicReplication,
};
use rdkafka::client::ClientContext;
use rdkafka::config::{ClientConfig, RDKafkaLogLevel};
use rdkafka::consumer::{BaseConsumer, Consumer, ConsumerContext};
use rdkafka::error::KafkaError;
use rdkafka::message::{Headers, Message};
use rdkafka::producer::{FutureProducer, FutureRecord, ProducerContext};
use rdkafka::{Offset, TopicPartitionList};

use crate::app::state::{
    BrokerInfo, ConsumerGroupDetail, ConsumerGroupInfo, GroupMember, KafkaMessage, OffsetMode,
    MessageBatch, PartitionInfo, PartitionOffset, TopicDetail, TopicInfo, TopicPartition,
};
use crate::error::{AppError, AppResult};
use crate::kafka::config::{KafkaConfig, KafkaSaslMechanism, SecurityConfig};

use super::admin_ffi::{self, PartitionOffsets};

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
                tracing::info!(target: "rdkafka", facility = fac, "{}", msg);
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

        let consumer = Arc::new(Self::create_consumer(&config, false)?);

        Ok(Arc::new(Self { config, admin, producer, consumer }))
    }

    fn base_config(config: &KafkaConfig) -> ClientConfig {
        let mut client_config = ClientConfig::new();
        let log_level = if tracing::enabled!(target: "rdkafka", tracing::Level::DEBUG) {
            RDKafkaLogLevel::Debug
        } else if tracing::enabled!(target: "rdkafka", tracing::Level::INFO) {
            RDKafkaLogLevel::Info
        } else {
            RDKafkaLogLevel::Warning
        };
        client_config
            .set_log_level(log_level)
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

    fn create_consumer(
        config: &KafkaConfig,
        partition_eof: bool,
    ) -> AppResult<BaseConsumer<LoggingContext>> {
        let group_id = config.consumer_group.as_deref().unwrap_or("kafka-tui-temp");
        Self::base_config(config)
            .set("group.id", group_id)
            .set("enable.auto.commit", "false")
            .set("auto.offset.reset", "error")
            .set("allow.auto.create.topics", "false")
            .set("enable.partition.eof", if partition_eof { "true" } else { "false" })
            .create_with_context(LoggingContext)
            .map_err(|e| AppError::Kafka(format!("Consumer: {e}")))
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
                .fetch_metadata(None, Duration::from_secs(5))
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
    ) -> AppResult<MessageBatch> {
        if limit == 0 {
            return Ok(MessageBatch::default());
        }
        let config = self.config.clone();
        let topic = topic.to_string();

        tokio::task::spawn_blocking(move || {
            let consumer = Self::create_consumer(&config, true)?;
            let partitions = topic_partitions(&consumer, &topic)?;
            let partitions: Vec<_> = partitions.into_iter()
                .filter(|p| partition.is_none_or(|id| id == p.id))
                .map(|p| p.id)
                .collect();
            if partitions.is_empty() {
                return Err(AppError::Kafka("No matching partitions".into()));
            }

            let latest = offset_mode == OffsetMode::Latest;
            let batch_offsets = |offset| {
                list_offsets(&consumer, partitions.iter().map(|&id| (topic.as_str(), id)), offset)
            };
            let mut ends = if latest {
                batch_offsets(Offset::End)?
            } else {
                HashMap::new()
            };
            let mut starts = match offset_mode {
                OffsetMode::Latest => batch_offsets(Offset::Beginning)?,
                OffsetMode::Timestamp(ts) => batch_offsets(Offset::Offset(ts.timestamp_millis().max(0)))?,
                _ => HashMap::new(),
            };
            let mut assignment = TopicPartitionList::new();
            let mut pending = HashMap::new();
            let mut batch = MessageBatch::default();
            for id in partitions {
                let offset = match offset_mode {
                    OffsetMode::Earliest => Offset::Beginning,
                    OffsetMode::Specific(offset) => Offset::Offset(offset),
                    OffsetMode::Timestamp(_) => match take_offset(&mut starts, &topic, id) {
                        Ok(offset) if offset >= 0 => Offset::Offset(offset),
                        Ok(_) => continue,
                        Err(error) => {
                            batch.warning.get_or_insert(error);
                            continue;
                        }
                    },
                    OffsetMode::Latest => {
                        match take_offset(&mut starts, &topic, id)
                            .and_then(|start| take_offset(&mut ends, &topic, id).map(|end| (start, end))) {
                            Ok((start, end)) if start >= 0 && end >= start => {
                                // shortcut: The last N offsets may include gaps. Page backward if the browser needs deeper compacted history.
                                let window = i64::try_from(limit).unwrap_or(i64::MAX);
                                let offset = (end.saturating_sub(window)).max(start);
                                if offset == end {
                                    continue;
                                }
                                pending.insert(id, end);
                                Offset::Offset(offset)
                            }
                            Ok(_) => {
                                batch.warning.get_or_insert_with(|| format!("{topic}[{id}]: invalid offset bounds"));
                                continue;
                            }
                            Err(error) => {
                                batch.warning.get_or_insert(error);
                                continue;
                            }
                        }
                    }
                };
                if !latest {
                    pending.insert(id, i64::MAX);
                }
                assignment.add_partition_offset(&topic, id, offset)?;
            }

            if assignment.count() == 0 {
                return Ok(batch);
            }
            consumer.assign(&assignment)?;
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut recent = BTreeMap::new();
            let mut transient_error = None;

            while !pending.is_empty() && batch.messages.len() < limit {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    batch.warning.get_or_insert_with(|| {
                        transient_error.unwrap_or_else(|| "Timed out reading some partitions".into())
                    });
                    break;
                }
                match consumer.poll(remaining.min(Duration::from_millis(100))) {
                    Some(Ok(record)) => {
                        let id = record.partition();
                        let Some(&end) = pending.get(&id) else { continue };
                        if record.offset() >= end {
                            pending.remove(&id);
                            continue;
                        }
                        let message = Self::parse_message(&record);
                        if latest {
                            keep_recent(&mut recent, message, limit);
                            if record.offset() + 1 == end {
                                pending.remove(&id);
                            }
                        } else {
                            batch.messages.push(message);
                        }
                    }
                    Some(Err(KafkaError::PartitionEOF(id))) => {
                        pending.remove(&id);
                    }
                    Some(Err(error @ KafkaError::Global(_))) => {
                        transient_error = Some(error.to_string());
                    }
                    Some(Err(error)) => {
                        batch.warning.get_or_insert_with(|| error.to_string());
                        break;
                    }
                    None => {}
                }
            }

            if latest {
                batch.messages = recent.into_values().rev().collect();
            }
            Ok(batch)
        })
        .await
        .map_err(|e| AppError::Kafka(format!("Fetch messages task failed: {e}")))?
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
                .fetch_group_list(None, Duration::from_secs(5))
                .map_err(|e| AppError::Kafka(format!("Fetch groups: {}", e)))?;

            Ok(groups.groups().iter()
                .filter(|g| g.name() != "kafka-tui-browser" && g.name() != "kafka-tui-temp")
                .map(|g| ConsumerGroupInfo {
                    group_id: g.name().into(),
                    state: g.state().into(),
                    members_count: g.members().len(),
                    topics: vec![],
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
                let mut partitions = topic_partitions(&consumer, &topic_name)?;
                let bounds = |offset| {
                    list_offsets(&consumer, partitions.iter().map(|p| (topic_name.as_str(), p.id)), offset)
                        .unwrap_or_default()
                };
                let mut starts = bounds(Offset::Beginning);
                let mut ends = bounds(Offset::End);
                for partition in &mut partitions {
                    partition.low_watermark = take_offset(&mut starts, &topic_name, partition.id).ok();
                    partition.high_watermark = take_offset(&mut ends, &topic_name, partition.id).ok();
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

        let opts = AdminOptions::new().request_timeout(Some(Duration::from_secs(5)));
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
                    .fetch_group_list(Some(&group_id), Duration::from_secs(5))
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

        let offsets = self.get_group_offsets(&group_id_owned).await.map_err(|e| e.to_string());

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
        let consumer = self.consumer.clone();
        let group_id = group_id.to_string();
        tokio::task::spawn_blocking(move || {
            let committed = admin_ffi::committed_offsets(consumer.client(), &group_id)?;
            let mut ends = list_offsets(
                &consumer, committed.iter().map(|(topic, id, _)| (topic.as_str(), *id)), Offset::End,
            ).unwrap_or_default();
            let mut offsets: Vec<_> = committed.into_iter().map(|(topic, partition, current_offset)| {
                let log_end_offset = take_offset(&mut ends, &topic, partition).ok();
                PartitionOffset { topic, partition, current_offset, log_end_offset }
            }).collect();
            offsets.sort_by(|a, b| (&a.topic, a.partition).cmp(&(&b.topic, b.partition)));
            Ok(offsets)
        })
        .await
        .map_err(|e| AppError::Kafka(format!("Get group offsets task failed: {e}")))?
    }

    pub async fn list_brokers(&self) -> AppResult<(Vec<BrokerInfo>, Option<String>)> {
        let consumer = self.consumer.clone();
        tokio::task::spawn_blocking(move || {
            let metadata = consumer
                .fetch_metadata(None, Duration::from_secs(10))
                .map_err(|e| AppError::Kafka(format!("Metadata fetch: {}", e)))?;

            // The metadata fetch above populated the client's controller cache.
            let controller_id = unsafe {
                rdkafka::bindings::rd_kafka_controllerid(consumer.client().native_ptr(), 0)
            };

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
        if configs.is_empty() {
            return Ok(());
        }
        let consumer = self.consumer.clone();
        let topic = topic.to_owned();
        let configs = configs.to_owned();
        tokio::task::spawn_blocking(move || admin_ffi::alter_topic_config(consumer.client(), &topic, &configs))
            .await
            .map_err(|e| AppError::Kafka(format!("Alter config task failed: {e}")))?
    }

    /// Delete records before the requested offset in each partition.
    pub async fn delete_records(&self, topic: &str, before_offset: i64) -> AppResult<()> {
        if before_offset < 0 {
            return Err(AppError::InvalidInput("Offset must be >= 0".into()));
        }
        let consumer = self.consumer.clone();
        let topic = topic.to_owned();

        let assignment = tokio::task::spawn_blocking(move || {
            let partitions = topic_partitions(&consumer, &topic)?;
            if partitions.is_empty() {
                return Err(AppError::Kafka("Topic has no partitions".into()));
            }

            let mut assignment = TopicPartitionList::new();
            let purge_all = before_offset == i64::MAX;
            let mut ends = if purge_all {
                HashMap::new()
            } else {
                list_offsets(&consumer, partitions.iter().map(|p| (topic.as_str(), p.id)), Offset::End)?
            };
            for partition in partitions {
                let offset = if purge_all {
                    Offset::End
                } else {
                    let end = take_offset(&mut ends, &topic, partition.id).map_err(AppError::Kafka)?;
                    Offset::Offset(before_offset.min(end))
                };
                assignment.add_partition_offset(&topic, partition.id, offset)?;
            }
            Ok::<_, AppError>(assignment)
        })
        .await
        .map_err(|e| AppError::Kafka(format!("DeleteRecords task failed: {e}")))??;

        let options = AdminOptions::new().request_timeout(Some(Duration::from_secs(10)));
        let result = self.admin.delete_records(&assignment, &options).await?;
        check_delete_results(&assignment, &result)
    }
}

fn topic_partitions(
    consumer: &BaseConsumer<LoggingContext>,
    topic: &str,
) -> AppResult<Vec<PartitionInfo>> {
    let metadata = consumer.fetch_metadata(Some(topic), Duration::from_secs(5))?;
    let topic = metadata
        .topics()
        .iter()
        .find(|entry| entry.name() == topic)
        .ok_or_else(|| AppError::Kafka(format!("Topic '{topic}' not found")))?;
    if let Some(error) = topic.error() {
        let error = rdkafka::types::RDKafkaErrorCode::from(error);
        return Err(AppError::Kafka(format!("{}: {error}", topic.name())));
    }
    Ok(topic.partitions().iter().map(|p| PartitionInfo {
        id: p.id(),
        leader: p.leader(),
        replicas: p.replicas().to_vec(),
        isr: p.isr().to_vec(),
        low_watermark: None,
        high_watermark: None,
    }).collect())
}

fn list_offsets<'a>(
    consumer: &BaseConsumer<LoggingContext>,
    partitions: impl IntoIterator<Item = (&'a str, i32)>,
    offset: Offset,
) -> AppResult<PartitionOffsets> {
    let mut list = TopicPartitionList::new();
    for (topic, partition) in partitions {
        list.add_partition_offset(topic, partition, offset)?;
    }
    admin_ffi::list_offsets(consumer.client(), &list)
}

fn take_offset(offsets: &mut PartitionOffsets, topic: &str, id: i32) -> Result<i64, String> {
    offsets.remove(&(topic.to_owned(), id))
        .unwrap_or_else(|| Err("missing partition offset".into()))
        .map_err(|error| format!("{topic}[{id}]: {error}"))
}

fn keep_recent(
    recent: &mut BTreeMap<(Option<chrono::DateTime<chrono::Utc>>, i32, i64), KafkaMessage>,
    message: KafkaMessage,
    limit: usize,
) {
    recent.insert((message.timestamp, message.partition, message.offset), message);
    if recent.len() > limit {
        recent.pop_first();
    }
}

fn check_delete_results(request: &TopicPartitionList, result: &TopicPartitionList) -> AppResult<()> {
    let failed: Vec<_> = request.elements().iter().filter_map(|partition| {
        let topic = partition.topic();
        let id = partition.partition();
        let error = match result.find_partition(topic, id) {
            Some(element) => element.error().err()?.to_string(),
            None => "missing result".into(),
        };
        Some(format!("{topic}[{id}]: {error}"))
    }).collect();
    if failed.is_empty() {
        return Ok(());
    }
    Err(AppError::Kafka(format!(
        "Purge failed for {} of {} partitions ({})",
        failed.len(), request.count(), failed.join("; "),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purge_reports_partial_partition_failure() {
        let mut request = TopicPartitionList::new();
        request.add_partition("sample", 0);
        request.add_partition("sample", 1);
        let result = request.clone();

        // The test list owns the initialized entry until both checks complete.
        unsafe {
            (*(*result.ptr()).elems.add(1)).err =
                rdkafka::bindings::rd_kafka_resp_err_t::RD_KAFKA_RESP_ERR_NOT_LEADER_FOR_PARTITION;
        }
        let error = check_delete_results(&request, &result).unwrap_err().to_string();
        assert!(error.contains("1 of 2 partitions"));
        assert!(error.contains("sample[1]"));
    }
}
