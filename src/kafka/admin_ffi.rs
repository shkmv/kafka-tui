//! librdkafka admin operations that rdkafka 0.38 does not expose.

use std::collections::HashMap;
use std::ffi::{c_char, CStr, CString};
use std::ptr::{self, NonNull};
use std::slice;

use rdkafka::bindings as sys;
use rdkafka::client::{Client, ClientContext};
use rdkafka::TopicPartitionList;
use sys::rd_kafka_admin_op_t::*;
use sys::rd_kafka_resp_err_t::*;

use crate::error::{AppError, AppResult};

pub(super) type PartitionOffsets = HashMap<(String, i32), Result<i64, String>>;

struct Owned<T>(NonNull<T>, unsafe extern "C" fn(*mut T));

impl<T> Owned<T> {
    fn new(ptr: *mut T, destroy: unsafe extern "C" fn(*mut T)) -> AppResult<Self> {
        NonNull::new(ptr)
            .map(|ptr| Self(ptr, destroy))
            .ok_or_else(|| AppError::Kafka("Kafka admin allocation or response failed".into()))
    }

    fn ptr(&self) -> *mut T {
        self.0.as_ptr()
    }
}

impl<T> Drop for Owned<T> {
    fn drop(&mut self) {
        // Only owned pointers from the matching librdkafka constructor are stored here.
        unsafe { (self.1)(self.ptr()) }
    }
}

unsafe fn error_text(ptr: *const c_char) -> String {
    if ptr.is_null() {
        "Unknown broker error".to_owned()
    } else {
        // librdkafka owns the null-terminated string until the result is destroyed.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

fn request<C: ClientContext>(
    client: &Client<C>,
    operation: sys::rd_kafka_admin_op_t,
    timeout_ms: i32,
    submit: impl FnOnce(
        *mut sys::rd_kafka_t,
        *mut sys::rd_kafka_AdminOptions_t,
        *mut sys::rd_kafka_queue_t,
    ),
) -> AppResult<Owned<sys::rd_kafka_event_t>> {
    // The borrowed client stays alive through queue polling and destruction.
    unsafe {
        let client = client.native_ptr();
        let queue = Owned::new(sys::rd_kafka_queue_new(client), sys::rd_kafka_queue_destroy)?;
        let options = Owned::new(
            sys::rd_kafka_AdminOptions_new(client, operation),
            sys::rd_kafka_AdminOptions_destroy,
        )?;
        let mut error = [0; 512];
        let code = sys::rd_kafka_AdminOptions_set_request_timeout(
            options.ptr(),
            timeout_ms,
            error.as_mut_ptr(),
            error.len(),
        );
        if code != RD_KAFKA_RESP_ERR_NO_ERROR {
            return Err(AppError::Kafka(error_text(error.as_ptr())));
        }
        submit(client, options.ptr(), queue.ptr());
        let event = sys::rd_kafka_queue_poll(queue.ptr(), timeout_ms);
        if event.is_null() {
            return Err(AppError::Timeout);
        }
        let event = Owned::new(event, sys::rd_kafka_event_destroy)?;
        if sys::rd_kafka_event_error(event.ptr()) != RD_KAFKA_RESP_ERR_NO_ERROR {
            return Err(AppError::Kafka(error_text(
                sys::rd_kafka_event_error_string(event.ptr()),
            )));
        }
        Ok(event)
    }
}

fn kafka_string(value: &str) -> AppResult<CString> {
    CString::new(value)
        .map_err(|_| AppError::InvalidInput("Kafka text cannot contain a NUL byte".into()))
}

pub(super) fn alter_topic_config<C: ClientContext>(
    client: &Client<C>,
    topic: &str,
    configs: &[(String, String)],
) -> AppResult<()> {
    let topic = kafka_string(topic)?;
    // ConfigResource copies its strings. librdkafka copies the request before returning.
    unsafe {
        let resource = Owned::new(
            sys::rd_kafka_ConfigResource_new(
                sys::rd_kafka_ResourceType_t::RD_KAFKA_RESOURCE_TOPIC,
                topic.as_ptr(),
            ),
            sys::rd_kafka_ConfigResource_destroy,
        )?;
        for (key, value) in configs {
            let key = kafka_string(key)?;
            let value = kafka_string(value)?;
            let error = sys::rd_kafka_ConfigResource_add_incremental_config(
                resource.ptr(),
                key.as_ptr(),
                sys::rd_kafka_AlterConfigOpType_t::RD_KAFKA_ALTER_CONFIG_OP_TYPE_SET,
                value.as_ptr(),
            );
            if !error.is_null() {
                let error = Owned::new(error, sys::rd_kafka_error_destroy)?;
                return Err(AppError::Kafka(error_text(sys::rd_kafka_error_string(
                    error.ptr(),
                ))));
            }
        }
        let event = request(
            client,
            RD_KAFKA_ADMIN_OP_INCREMENTALALTERCONFIGS,
            10_000,
            |client, options, queue| {
                sys::rd_kafka_IncrementalAlterConfigs(
                    client,
                    &mut resource.ptr(),
                    1,
                    options,
                    queue,
                );
            },
        )?;
        let result = sys::rd_kafka_event_IncrementalAlterConfigs_result(event.ptr());
        if result.is_null() {
            return Err(AppError::Kafka(
                "Missing incremental alter-config event".into(),
            ));
        }
        let mut count = 0;
        let resources = sys::rd_kafka_IncrementalAlterConfigs_result_resources(result, &mut count);
        if resources.is_null() || count != 1 || (*resources).is_null() {
            return Err(AppError::Kafka("Missing topic config result".into()));
        }
        if sys::rd_kafka_ConfigResource_error(*resources) != RD_KAFKA_RESP_ERR_NO_ERROR {
            return Err(AppError::Kafka(error_text(
                sys::rd_kafka_ConfigResource_error_string(*resources),
            )));
        }
        Ok(())
    }
}

pub(super) fn committed_offsets<C: ClientContext>(
    client: &Client<C>,
    group: &str,
) -> AppResult<Vec<(String, i32, i64)>> {
    let group = kafka_string(group)?;
    // A null partition list requests every committed offset, including inactive groups.
    unsafe {
        let group = Owned::new(
            sys::rd_kafka_ListConsumerGroupOffsets_new(group.as_ptr(), ptr::null()),
            sys::rd_kafka_ListConsumerGroupOffsets_destroy,
        )?;
        let event = request(
            client,
            RD_KAFKA_ADMIN_OP_LISTCONSUMERGROUPOFFSETS,
            5_000,
            |client, options, queue| {
                sys::rd_kafka_ListConsumerGroupOffsets(client, &mut group.ptr(), 1, options, queue);
            },
        )?;
        let result = sys::rd_kafka_event_ListConsumerGroupOffsets_result(event.ptr());
        if result.is_null() {
            return Err(AppError::Kafka(
                "Missing consumer group offsets event".into(),
            ));
        }
        let mut count = 0;
        let groups = sys::rd_kafka_ListConsumerGroupOffsets_result_groups(result, &mut count);
        if groups.is_null() || count != 1 || (*groups).is_null() {
            return Err(AppError::Kafka(
                "Missing consumer group offset result".into(),
            ));
        }
        let error = sys::rd_kafka_group_result_error(*groups);
        if !error.is_null() {
            return Err(AppError::Kafka(error_text(sys::rd_kafka_error_string(
                error,
            ))));
        }
        let partitions = sys::rd_kafka_group_result_partitions(*groups);
        if partitions.is_null() || (*partitions).cnt == 0 {
            return Ok(Vec::new());
        }
        let partitions = &*partitions;
        let mut offsets = Vec::new();
        for entry in slice::from_raw_parts(partitions.elems, partitions.cnt as usize) {
            let (topic, partition, offset) = partition_offset(entry);
            let offset = offset.map_err(|error| {
                AppError::Kafka(format!(
                    "Committed offset for {topic}[{partition}]: {error}"
                ))
            })?;
            if offset >= 0 {
                offsets.push((topic, partition, offset));
            }
        }
        Ok(offsets)
    }
}

pub(super) fn list_offsets<C: ClientContext>(
    client: &Client<C>,
    request_partitions: &TopicPartitionList,
) -> AppResult<PartitionOffsets> {
    if request_partitions.count() == 0 {
        return Ok(HashMap::new());
    }
    // librdkafka copies the input and owns the result through the event.
    unsafe {
        let event = request(
            client,
            RD_KAFKA_ADMIN_OP_LISTOFFSETS,
            5_000,
            |client, options, queue| {
                sys::rd_kafka_ListOffsets(client, request_partitions.ptr(), options, queue);
            },
        )?;
        let result = sys::rd_kafka_event_ListOffsets_result(event.ptr());
        if result.is_null() {
            return Err(AppError::Kafka("Missing partition offsets event".into()));
        }
        let mut count = 0;
        let entries = sys::rd_kafka_ListOffsets_result_infos(result, &mut count);
        if entries.is_null() || count != request_partitions.count() {
            return Err(AppError::Kafka(
                "Incomplete partition offset response".into(),
            ));
        }
        let mut offsets = HashMap::with_capacity(count);
        for &entry in slice::from_raw_parts(entries, count) {
            let partition = sys::rd_kafka_ListOffsetsResultInfo_topic_partition(entry);
            let Some(partition) = partition.as_ref() else {
                return Err(AppError::Kafka("Missing partition in offset result".into()));
            };
            let (name, id, offset) = partition_offset(partition);
            offsets.insert((name, id), offset);
        }
        Ok(offsets)
    }
}

unsafe fn partition_offset(
    entry: &sys::rd_kafka_topic_partition_t,
) -> (String, i32, Result<i64, String>) {
    let topic = error_text(entry.topic);
    let offset = if entry.err == RD_KAFKA_RESP_ERR_NO_ERROR {
        Ok(entry.offset)
    } else {
        Err(error_text(sys::rd_kafka_err2str(entry.err)))
    };
    (topic, entry.partition, offset)
}
