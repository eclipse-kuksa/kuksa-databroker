/********************************************************************************
 * Copyright (c) 2026 Contributors to the Eclipse Foundation
 *
 * See the NOTICE file(s) distributed with this work for additional
 * information regarding copyright ownership.
 *
 * This program and the accompanying materials are made available under the
 * terms of the Apache License Version 2.0 which is available at
 * https://www.apache.org/licenses/LICENSE-2.0
 *
 * SPDX-License-Identifier: Apache-2.0
 ********************************************************************************/
use super::conversions;
use crate::broker::{self, ReadError};

use std::collections::HashMap;
use std::pin::Pin;
use std::time::SystemTime;

use crate::grpc::check_path_length;
use crate::path_selection::{self, SelectionError};
use crate::permissions::Permissions;
use databroker_proto::yoriito::viss::v1::{
    self as proto,
    consumer::{
        subscribe_current_response::MessageType, SubscribeCurrentRequest, SubscribeCurrentResponse,
    },
    misc_filter::ParameterVariant::TimebasedParameter,
    subscribe_filter::ParameterVariant::{ComboFilter, MiscParameter, PathsParameter},
    ErrorCode, ErrorReason,
};

use std::collections::HashSet;
use tokio_stream::Stream;
use tracing::debug;

// Request failures are reported in-band through the `error` variant of each
// response, as the Yoriito VISS protocol defines. gRPC status codes are only
// used when the request never reached the API (missing permissions extension).

fn viss_error(
    number: ErrorCode,
    reason: ErrorReason,
    description: impl Into<String>,
) -> proto::Error {
    proto::Error {
        number: number.into(),
        reason: reason.into(),
        description: Some(description.into()),
    }
}

fn not_found(path: &str) -> proto::Error {
    viss_error(
        ErrorCode::ErrorNotFound,
        ErrorReason::ReasonUnavailableData,
        format!("Path not found: {path}"),
    )
}

fn permission_expired() -> proto::Error {
    viss_error(
        ErrorCode::ErrorUnauthorized,
        ErrorReason::ReasonInvalidToken,
        "Permission expired",
    )
}

fn invalid_data(description: impl Into<String>) -> proto::Error {
    viss_error(
        ErrorCode::ErrorBadRequest,
        ErrorReason::ReasonInvalidData,
        description,
    )
}

fn unsupported(description: impl Into<String>) -> proto::Error {
    viss_error(
        ErrorCode::ErrorBadRequest,
        ErrorReason::ReasonBadRequest,
        description,
    )
}

fn selection_error(error: SelectionError) -> proto::Error {
    match error {
        SelectionError::WildcardRoot => {
            invalid_data("Wildcards are not allowed in the request path of a paths filter")
        }
        SelectionError::EmptyFilter => invalid_data("Paths filter must contain at least one path"),
        SelectionError::InvalidPattern(_) => invalid_data("Invalid Pattern Argument"),
        SelectionError::NotFound(path) => not_found(&path),
    }
}

/// Entries matched by `root` and its optional paths filter (VISS 3.1 §7.1:
/// filter paths are relative to the root, which is then not selected itself).
async fn select_entries(
    broker: &broker::AuthorizedAccess<'_, '_>,
    root: String,
    filter: Option<Vec<String>>,
) -> Result<Vec<broker::Metadata>, proto::Error> {
    check_path_length(&root)?;
    let patterns = match filter {
        Some(filter) => {
            path_selection::relative_patterns(&root, filter).map_err(selection_error)?
        }
        None => vec![root],
    };
    for pattern in &patterns {
        check_path_length(pattern)?;
    }
    path_selection::resolve(broker, &patterns)
        .await
        .map_err(selection_error)
}

/// Signals selected by a data request. Without a paths filter the root must
/// name a single signal; with one, filter paths may be branches or wildcards.
async fn select_signals(
    broker: &broker::AuthorizedAccess<'_, '_>,
    root: String,
    filter: Option<Vec<String>>,
) -> Result<Vec<broker::Metadata>, proto::Error> {
    if filter.is_some() {
        return select_entries(broker, root, filter).await;
    }
    check_path_length(&root)?;
    let metadata = broker
        .get_metadata_by_path(&root)
        .await
        .ok_or_else(|| not_found(&root))?;
    Ok(vec![metadata])
}

async fn subscribe_entries(
    broker: &broker::AuthorizedAccess<'_, '_>,
    request: SubscribeCurrentRequest,
) -> Result<
    (
        uuid::Uuid,
        HashMap<i32, broker::DataType>,
        impl Stream<Item = Option<broker::EntryUpdates>>,
    ),
    proto::Error,
> {
    let mut filtered_paths = None;

    // NOTE: the broker's `interval_ms` is a throttle on change notifications
    // (minimum time between emissions), not a periodic sampling/emission
    // timer as the time-based filter's `period` is documented. A stationary
    // signal only emits its initial event, and a change inside the window
    // can be dropped without a later event. Reject until true periodic
    // sampling is implemented, rather than silently misbehave.
    let apply_misc_filter = |misc: proto::MiscFilter| match misc.parameter_variant {
        Some(TimebasedParameter(_)) => Err(unsupported(
            "Time based filter (periodic sampling) is not yet supported",
        )),
        Some(_) => Err(unsupported("Misc filters are not supported")),
        None => Ok(()),
    };

    if let Some(filter) = request.filter {
        match filter.parameter_variant {
            Some(PathsParameter(p)) => filtered_paths = Some(p.paths),
            Some(MiscParameter(m)) => apply_misc_filter(m)?,
            Some(ComboFilter(c)) => {
                if let Some(m) = c.misc_parameter {
                    apply_misc_filter(m)?;
                }
                filtered_paths = c.paths_parameter.map(|p| p.paths);
            }
            None => {}
        }
    }

    // Datatypes are fixed once an entry is registered, so they are captured
    // here instead of being looked up for every update.
    let data_types: HashMap<i32, broker::DataType> =
        select_signals(broker, request.path, filtered_paths)
            .await?
            .into_iter()
            .map(|metadata| (metadata.id, metadata.data_type))
            .collect();
    let valid_requests: HashMap<i32, HashSet<broker::Field>> = data_types
        .keys()
        .map(|id| (*id, HashSet::from([broker::Field::Datapoint])))
        .collect();

    let (subscription_id, stream) = broker
        .subscribe_with_id(valid_requests, None, None)
        .await
        .map_err(|error| proto::Error::from(&error))?;
    Ok((subscription_id, data_types, stream))
}

async fn get_current_data(
    broker: &broker::AuthorizedAccess<'_, '_>,
    request: proto::consumer::GetCurrentRequest,
) -> Result<proto::DataPackagesCurrent, proto::Error> {
    let filtered_paths = match request.filter.and_then(|filter| filter.parameter_variant) {
        Some(proto::get_filter::ParameterVariant::PathsParameter(filter)) => Some(filter.paths),
        Some(proto::get_filter::ParameterVariant::HistoryParameter(_)) => {
            return Err(unsupported("History filter is not supported"));
        }
        None => None,
    };
    let requested = select_signals(broker, request.path, filtered_paths).await?;

    let signal_ids = requested
        .iter()
        .map(|metadata| broker::SignalId::new(metadata.id))
        .collect();
    let values = broker
        .get_values_broker(signal_ids)
        .await
        .map_err(|(error, _): (ReadError, _)| proto::Error::from(&error))?;
    let mut data = Vec::with_capacity(requested.len());
    for metadata in requested {
        let signal_id = broker::SignalId::new(metadata.id);
        // get_values_broker may omit signals not covered by a provider; do not silently drop requested paths.
        let datapoint = values.entries.get(&signal_id).ok_or_else(|| {
            viss_error(
                ErrorCode::ErrorInternalServerError,
                ErrorReason::ReasonInternalServerError,
                format!(
                    "No value available for requested signal (id: {})",
                    signal_id.id()
                ),
            )
        })?;
        data.push(proto::DataPackageCurrent {
            dp: vec![conversions::datapoint_to_proto(
                datapoint.clone(),
                Some(&metadata.data_type),
            )],
            path: metadata.path,
        });
    }
    Ok(proto::DataPackagesCurrent { data })
}

async fn inspect_metadata(
    broker: &broker::AuthorizedAccess<'_, '_>,
    request: proto::InspectRequest,
) -> Result<proto::MetadataEntries, proto::Error> {
    let filtered_paths = match request.filter.and_then(|filter| filter.parameter_variant) {
        Some(proto::inspect_filter::ParameterVariant::PathsParameter(filter)) => Some(filter.paths),
        None => None,
    };
    let entries = select_entries(broker, request.path, filtered_paths)
        .await?
        .iter()
        .map(proto::MetadataEntry::from)
        .collect();
    Ok(proto::MetadataEntries { entries })
}

async fn set_target_values(
    broker: &broker::AuthorizedAccess<'_, '_>,
    request: proto::consumer::SetTargetRequest,
) -> Result<(), proto::Error> {
    let data_packages = request
        .data
        .ok_or_else(|| invalid_data("No target data provided"))?;
    if data_packages.data.is_empty() {
        return Err(invalid_data("No target data provided"));
    }
    let mut changes = Vec::new();
    for package in data_packages.data {
        let path = package.path;
        check_path_length(&path)?;
        if package.dp.is_empty() {
            return Err(invalid_data(format!(
                "No target datapoints provided for path: {path}"
            )));
        }
        let signal_id = broker
            .get_id_by_path(&path)
            .await
            .ok_or_else(|| not_found(&path))?;
        for target in &package.dp {
            if target
                .value
                .as_ref()
                .and_then(|value| value.value_type.as_ref())
                .is_none()
            {
                return Err(invalid_data(format!(
                    "No target value provided for path: {path}"
                )));
            }
            let data_value = broker::DataValue::try_from(target).map_err(|error| proto::Error {
                description: Some(format!(
                    "Invalid target value for path {path}: {}",
                    error.description.as_deref().unwrap_or_default()
                )),
                ..error
            })?;
            changes.push(broker::ActuationChange {
                id: signal_id,
                data_value,
            });
        }
    }
    broker
        .batch_actuate(changes)
        .await
        .map_err(|(error, message)| proto::Error {
            description: Some(message),
            ..proto::Error::from(&error)
        })
}

#[tonic::async_trait]
impl proto::consumer::viss_server::Viss for broker::DataBroker {
    type SubscribeCurrentStream = Pin<
        Box<
            dyn Stream<Item = Result<proto::consumer::SubscribeCurrentResponse, tonic::Status>>
                + Send
                + Sync
                + 'static,
        >,
    >;

    async fn subscribe_current(
        &self,
        request: tonic::Request<SubscribeCurrentRequest>,
    ) -> Result<tonic::Response<Self::SubscribeCurrentStream>, tonic::Status> {
        debug!(?request);
        let (_, extensions, message) = request.into_parts();
        let permissions = match extensions.get::<Permissions>() {
            Some(permissions) => permissions.clone(),
            None => return Err(tonic::Status::unauthenticated("Unauthenticated")),
        };
        let broker = self.authorized_access(&permissions);

        let (subscription_id, data_types, broker_stream) =
            match subscribe_entries(&broker, message).await {
                Ok(subscription) => subscription,
                Err(error) => {
                    // Single error frame, then the stream ends.
                    let frame = SubscribeCurrentResponse {
                        ts: super::conversions::system_time_to_i64(SystemTime::now()),
                        message_type: Some(MessageType::Error(proto::SubscribeError {
                            error: Some(error),
                        })),
                    };
                    return Ok(tonic::Response::new(Box::pin(tokio_stream::once(Ok(
                        frame,
                    )))));
                }
            };

        let sid = subscription_id.to_string();

        let out = async_stream::stream! {
            // First frame is the Success message with subscription ID
            yield Ok(SubscribeCurrentResponse {
                ts: super::conversions::system_time_to_i64(SystemTime::now()),
                message_type: Some(MessageType::Success(proto::SubscribeSuccess {
                    subscription_id: sid.clone(),
                })),
            });

            for await updates in broker_stream {
                let Some(updates) = updates else { continue };
                let mut entries = Vec::with_capacity(updates.updates.len());
                for notification in updates.updates {
                    let (Some(path), Some(datapoint)) =
                        (notification.update.path, notification.update.datapoint)
                    else {
                        continue;
                    };
                    let data_type = data_types.get(&notification.id);
                    entries.push(proto::DataPackageCurrent {
                        path,
                        dp: vec![conversions::datapoint_to_proto(datapoint, data_type)],
                    });
                }
                let data = proto::DataPackagesCurrent { data: entries };
                if !data.data.is_empty() {
                    yield Ok(SubscribeCurrentResponse {
                        ts: super::conversions::system_time_to_i64(SystemTime::now()),
                        message_type: Some(MessageType::Event(
                            proto::consumer::SubscriptionCurrentEvent {
                                subscription_id: sid.clone(),
                                data: Some(data),
                            }
                        )),
                    });
                }
            }

            // The broker closes the subscription once the subscriber's
            // permissions expire; tell the client why the stream ends.
            if permissions.is_expired() {
                yield Ok(SubscribeCurrentResponse {
                    ts: super::conversions::system_time_to_i64(SystemTime::now()),
                    message_type: Some(MessageType::Error(proto::SubscribeError {
                        error: Some(permission_expired()),
                    })),
                });
            }
        };

        Ok(tonic::Response::new(Box::pin(out)))
    }

    async fn unsubscribe(
        &self,
        request: tonic::Request<proto::UnsubscribeRequest>,
    ) -> Result<tonic::Response<proto::UnsubscribeResponse>, tonic::Status> {
        let permissions = match request.extensions().get::<Permissions>() {
            Some(permissions) => permissions.clone(),
            None => return Err(tonic::Status::unauthenticated("Unauthenticated")),
        };

        let id = request.into_inner().subscription_id;
        let error = match uuid::Uuid::parse_str(&id) {
            Err(_) => Some(viss_error(
                ErrorCode::ErrorBadRequest,
                ErrorReason::ReasonInvalidData,
                "Invalid subscription ID",
            )),
            Ok(uuid) => match self.authorized_access(&permissions).unsubscribe(uuid).await {
                Ok(true) => None,
                Ok(false) => Some(viss_error(
                    ErrorCode::ErrorNotFound,
                    ErrorReason::ReasonUnavailableData,
                    format!("Subscription not found: {uuid}"),
                )),
                Err(crate::permissions::PermissionError::Denied) => Some(viss_error(
                    ErrorCode::ErrorForbidden,
                    ErrorReason::ReasonForbiddenRequest,
                    "Not authorized to unsubscribe",
                )),
                Err(crate::permissions::PermissionError::Expired) => Some(permission_expired()),
            },
        };
        let result = match error {
            Some(error) => proto::unsubscribe_response::Result::Error(error),
            None => proto::unsubscribe_response::Result::Success(()),
        };
        Ok(tonic::Response::new(proto::UnsubscribeResponse {
            ts: super::conversions::system_time_to_i64(SystemTime::now()),
            result: Some(result),
        }))
    }

    async fn get_current(
        &self,
        request: tonic::Request<proto::consumer::GetCurrentRequest>,
    ) -> Result<tonic::Response<proto::consumer::GetCurrentResponse>, tonic::Status> {
        use proto::consumer::get_current_response::Result;

        debug!(?request);

        let (_, extensions, message) = request.into_parts();
        let broker = match extensions.get::<Permissions>() {
            Some(permissions) => self.authorized_access(permissions),
            None => return Err(tonic::Status::unauthenticated("Unauthenticated")),
        };
        let result = match get_current_data(&broker, message).await {
            Ok(data) => Result::Data(data),
            Err(error) => Result::Error(error),
        };
        Ok(tonic::Response::new(proto::consumer::GetCurrentResponse {
            ts: super::conversions::system_time_to_i64(SystemTime::now()),
            result: Some(result),
        }))
    }

    async fn inspect(
        &self,
        request: tonic::Request<proto::InspectRequest>,
    ) -> Result<tonic::Response<proto::InspectResponse>, tonic::Status> {
        use proto::inspect_response::Result;

        debug!(?request);
        let (_, extensions, message) = request.into_parts();
        let broker = match extensions.get::<Permissions>() {
            Some(permissions) => self.authorized_access(permissions),
            None => return Err(tonic::Status::unauthenticated("Unauthenticated")),
        };
        let result = match inspect_metadata(&broker, message).await {
            Ok(metadata) => Result::Metadata(metadata),
            Err(error) => Result::Error(error),
        };
        Ok(tonic::Response::new(proto::InspectResponse {
            ts: super::conversions::system_time_to_i64(SystemTime::now()),
            result: Some(result),
        }))
    }

    async fn set_target(
        &self,
        request: tonic::Request<proto::consumer::SetTargetRequest>,
    ) -> Result<tonic::Response<proto::consumer::SetTargetResponse>, tonic::Status> {
        use proto::consumer::set_target_response::Result;

        let (_, extensions, message) = request.into_parts();
        let broker = match extensions.get::<Permissions>() {
            Some(permissions) => self.authorized_access(permissions),
            None => return Err(tonic::Status::unauthenticated("Unauthenticated")),
        };
        let result = match set_target_values(&broker, message).await {
            Ok(()) => Result::Success(()),
            Err(error) => Result::Error(error),
        };
        Ok(tonic::Response::new(proto::consumer::SetTargetResponse {
            ts: super::conversions::system_time_to_i64(SystemTime::now()),
            result: Some(result),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        broker::{self, DataBroker},
        grpc::MAX_REQUEST_PATH_LENGTH,
        permissions,
    };
    use databroker_proto::yoriito::viss::v1::consumer::viss_server::Viss;
    use databroker_proto::yoriito::viss::v1::{
        consumer::subscribe_current_response::MessageType, SubscribeSuccess,
    };
    use tokio_stream::StreamExt;

    fn make_subscribe_request(path: &str) -> tonic::Request<SubscribeCurrentRequest> {
        let mut request = tonic::Request::new(SubscribeCurrentRequest {
            path: path.to_string(),
            filter: None,
        });
        request
            .extensions_mut()
            .insert(permissions::ALLOW_ALL.clone());
        request
    }

    fn make_get_current_request(
        path: &str,
        filter: Option<proto::GetFilter>,
    ) -> tonic::Request<proto::consumer::GetCurrentRequest> {
        let mut request = tonic::Request::new(proto::consumer::GetCurrentRequest {
            path: path.to_owned(),
            filter,
        });
        request
            .extensions_mut()
            .insert(permissions::ALLOW_ALL.clone());
        request
    }

    fn make_inspect_request(
        path: &str,
        filter: Option<proto::InspectFilter>,
    ) -> tonic::Request<proto::InspectRequest> {
        let mut request = tonic::Request::new(proto::InspectRequest {
            path: path.to_owned(),
            filter,
        });
        request
            .extensions_mut()
            .insert(permissions::ALLOW_ALL.clone());
        request
    }

    fn make_set_target_request(
        data: Option<proto::DataPackagesTarget>,
    ) -> tonic::Request<proto::consumer::SetTargetRequest> {
        let mut request = tonic::Request::new(proto::consumer::SetTargetRequest { data });
        request
            .extensions_mut()
            .insert(permissions::ALLOW_ALL.clone());
        request
    }

    fn assert_error(error: &proto::Error, code: ErrorCode, description: &str) {
        assert_eq!(error.number(), code, "unexpected error: {error:?}");
        let actual = error.description.as_deref().unwrap_or_default();
        assert!(
            actual.contains(description),
            "expected description containing {description:?}, got {actual:?}"
        );
    }

    async fn get_current_error(
        broker: &DataBroker,
        request: tonic::Request<proto::consumer::GetCurrentRequest>,
    ) -> proto::Error {
        let response = broker
            .get_current(request)
            .await
            .expect("errors must be returned in-band")
            .into_inner();
        match response.result {
            Some(proto::consumer::get_current_response::Result::Error(error)) => error,
            other => panic!("expected error result, got {other:?}"),
        }
    }

    async fn inspect_error(
        broker: &DataBroker,
        request: tonic::Request<proto::InspectRequest>,
    ) -> proto::Error {
        let response = broker
            .inspect(request)
            .await
            .expect("errors must be returned in-band")
            .into_inner();
        match response.result {
            Some(proto::inspect_response::Result::Error(error)) => error,
            other => panic!("expected error result, got {other:?}"),
        }
    }

    async fn set_target_error(
        broker: &DataBroker,
        request: tonic::Request<proto::consumer::SetTargetRequest>,
    ) -> proto::Error {
        let response = broker
            .set_target(request)
            .await
            .expect("errors must be returned in-band")
            .into_inner();
        match response.result {
            Some(proto::consumer::set_target_response::Result::Error(error)) => error,
            other => panic!("expected error result, got {other:?}"),
        }
    }

    /// Expects a single error frame followed by the end of the stream.
    async fn subscribe_error(
        broker: &DataBroker,
        request: tonic::Request<SubscribeCurrentRequest>,
    ) -> proto::Error {
        let mut stream = broker
            .subscribe_current(request)
            .await
            .expect("errors must be returned in-band")
            .into_inner();
        let frame = stream
            .next()
            .await
            .expect("stream must contain an error frame")
            .expect("error frame must be Ok");
        assert!(stream.next().await.is_none(), "stream must end after error");
        match frame.message_type {
            Some(MessageType::Error(proto::SubscribeError { error: Some(error) })) => error,
            other => panic!("expected Error frame, got {other:?}"),
        }
    }

    fn make_subscribe_request_with_filter(
        path: &str,
        filter: proto::SubscribeFilter,
    ) -> tonic::Request<SubscribeCurrentRequest> {
        let mut request = make_subscribe_request(path);
        request.get_mut().filter = Some(filter);
        request
    }

    /// Actuation provider that forwards received changes to a channel, or fails.
    struct MockActuationProvider {
        sender: tokio::sync::mpsc::UnboundedSender<Vec<broker::ActuationChange>>,
        fail: bool,
    }

    #[async_trait::async_trait]
    impl broker::ActuationProvider for MockActuationProvider {
        async fn actuate(
            &self,
            actuation_changes: Vec<broker::ActuationChange>,
        ) -> Result<(), (broker::ActuationError, String)> {
            if self.fail {
                return Err((
                    broker::ActuationError::TransmissionFailure,
                    "Provider stream closed".to_owned(),
                ));
            }
            self.sender
                .send(actuation_changes)
                .expect("receiver must be alive");
            Ok(())
        }

        fn is_available(&self) -> bool {
            true
        }
    }

    async fn register_mock_provider(
        broker: &DataBroker,
        id: i32,
        fail: bool,
    ) -> tokio::sync::mpsc::UnboundedReceiver<Vec<broker::ActuationChange>> {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        broker
            .authorized_access(&permissions::ALLOW_ALL)
            .provide_actuation(vec![id], Box::new(MockActuationProvider { sender, fail }))
            .await
            .expect("registering the actuation provider should succeed");
        receiver
    }

    async fn setup_entry(
        broker: &DataBroker,
        path: &str,
        data_type: broker::DataType,
        entry_type: broker::EntryType,
    ) -> i32 {
        broker
            .authorized_access(&permissions::ALLOW_ALL)
            .add_entry(
                path.to_owned(),
                data_type,
                broker::ChangeType::OnChange,
                entry_type,
                "Test entry".to_owned(),
                None,
                None,
                None,
                None,
            )
            .await
            .expect("add_entry should succeed")
    }

    fn make_target_package(
        path: &str,
        value: proto::value_type::ValueType,
    ) -> proto::DataPackageTarget {
        proto::DataPackageTarget {
            path: path.to_owned(),
            dp: vec![proto::DataPointTarget {
                value: Some(proto::ValueType {
                    value_type: Some(value),
                }),
            }],
        }
    }

    async fn setup_int32_signal(broker: &DataBroker, path: &str, value: i32) {
        let access = broker.authorized_access(&permissions::ALLOW_ALL);
        let entry_id = access
            .add_entry(
                path.to_owned(),
                broker::DataType::Int32,
                broker::ChangeType::OnChange,
                broker::EntryType::Sensor,
                "Test signal".to_owned(),
                None, // min
                None, // max
                None,
                None,
            )
            .await
            .expect("add_entry should succeed");

        access
            .update_entries([(
                entry_id,
                broker::EntryUpdate {
                    path: None,
                    datapoint: Some(broker::Datapoint {
                        ts: std::time::SystemTime::now(),
                        source_ts: None,
                        value: broker::DataValue::Int32(value),
                    }),
                    actuator_target: None,
                    entry_type: None,
                    data_type: None,
                    description: None,
                    allowed: None,
                    min: None,
                    max: None,
                    unit: None,
                },
            )])
            .await
            .expect("update_entries should succeed");
    }

    async fn publish_int32(broker: &DataBroker, path: &str, value: i32) {
        let access = broker.authorized_access(&permissions::ALLOW_ALL);
        let id = access.get_id_by_path(path).await.expect("path must exist");
        access
            .update_entries([(
                id,
                broker::EntryUpdate {
                    path: None,
                    datapoint: Some(broker::Datapoint {
                        ts: std::time::SystemTime::now(),
                        source_ts: None,
                        value: broker::DataValue::Int32(value),
                    }),
                    actuator_target: None,
                    entry_type: None,
                    data_type: None,
                    description: None,
                    allowed: None,
                    min: None,
                    max: None,
                    unit: None,
                },
            )])
            .await
            .expect("update_entries should succeed");
    }

    fn extract_int32(data: &proto::DataPackagesCurrent) -> i32 {
        assert_eq!(
            data.data.len(),
            1,
            "expected exactly one DataPackageCurrent"
        );
        let dp = &data.data[0].dp;
        assert_eq!(dp.len(), 1, "expected exactly one DataPointCurrent");
        match &dp[0].value {
            Some(proto::ValueType {
                value_type: Some(proto::value_type::ValueType::Int32(v)),
            }) => *v,
            other => panic!("expected Int32 value, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn get_current_paths_filter_returns_all_requested_paths() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;
        setup_int32_signal(&broker, "Vehicle.Rpm", 1200).await;

        // Filter paths are relative to the request path (VISS 3.1 §7.1).
        let request = make_get_current_request(
            "Vehicle",
            Some(proto::GetFilter {
                parameter_variant: Some(proto::get_filter::ParameterVariant::PathsParameter(
                    proto::PathsFilter {
                        paths: vec!["Speed".to_owned(), "Rpm".to_owned()],
                    },
                )),
            }),
        );

        let response = broker
            .get_current(request)
            .await
            .expect("get_current should succeed")
            .into_inner();
        let Some(proto::consumer::get_current_response::Result::Data(data)) = response.result
        else {
            panic!("expected data response");
        };

        assert_eq!(
            data.data
                .iter()
                .map(|package| package.path.as_str())
                .collect::<Vec<_>>(),
            vec!["Vehicle.Speed", "Vehicle.Rpm"]
        );
        let values = data
            .data
            .iter()
            .map(
                |package| match package.dp[0].value.as_ref().unwrap().value_type.as_ref() {
                    Some(proto::value_type::ValueType::Int32(value)) => *value,
                    other => panic!("expected Int32 value, got {other:?}"),
                },
            )
            .collect::<Vec<_>>();
        assert_eq!(values, vec![42, 1200]);
    }

    #[tokio::test]
    async fn get_current_rejects_history_filter() {
        let broker = DataBroker::default();
        let request = make_get_current_request(
            "Vehicle.Speed",
            Some(proto::GetFilter {
                parameter_variant: Some(proto::get_filter::ParameterVariant::HistoryParameter(
                    proto::HistoryFilter {
                        time_period: "P1D".to_owned(),
                    },
                )),
            }),
        );

        let error = get_current_error(&broker, request).await;

        assert_error(
            &error,
            ErrorCode::ErrorBadRequest,
            "History filter is not supported",
        );
    }

    #[tokio::test]
    async fn get_current_without_permissions_is_unauthenticated() {
        let broker = DataBroker::default();
        let request = tonic::Request::new(proto::consumer::GetCurrentRequest {
            path: "Vehicle.Speed".to_owned(),
            filter: None,
        });

        let error = broker.get_current(request).await.unwrap_err();

        assert_eq!(error.code(), tonic::Code::Unauthenticated);
    }

    #[tokio::test]
    async fn get_current_single_path_returns_current_value() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;

        let response = broker
            .get_current(make_get_current_request("Vehicle.Speed", None))
            .await
            .expect("get_current should succeed")
            .into_inner();
        assert!(response.ts > 0);
        let Some(proto::consumer::get_current_response::Result::Data(data)) = response.result
        else {
            panic!("expected data response");
        };

        assert_eq!(data.data[0].path, "Vehicle.Speed");
        assert_eq!(extract_int32(&data), 42);
        assert!(data.data[0].dp[0].stored_timestamp > 0);
    }

    #[tokio::test]
    async fn get_current_unknown_path_returns_not_found() {
        let broker = DataBroker::default();

        let error =
            get_current_error(&broker, make_get_current_request("Vehicle.Unknown", None)).await;

        assert_error(
            &error,
            ErrorCode::ErrorNotFound,
            "Path not found: Vehicle.Unknown",
        );
    }

    #[tokio::test]
    async fn get_current_rejects_overlong_filtered_path() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;
        let long_path = "A".repeat(MAX_REQUEST_PATH_LENGTH + 1);
        let request = make_get_current_request(
            "Vehicle.Speed",
            Some(proto::GetFilter {
                parameter_variant: Some(proto::get_filter::ParameterVariant::PathsParameter(
                    proto::PathsFilter {
                        paths: vec![long_path],
                    },
                )),
            }),
        );

        let error = get_current_error(&broker, request).await;

        assert_error(&error, ErrorCode::ErrorBadRequest, "maximum length");
    }

    #[tokio::test]
    async fn inspect_paths_filter_returns_all_requested_metadata() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;
        setup_int32_signal(&broker, "Vehicle.Rpm", 1200).await;

        let request = make_inspect_request(
            "Vehicle",
            Some(proto::InspectFilter {
                parameter_variant: Some(proto::inspect_filter::ParameterVariant::PathsParameter(
                    proto::PathsFilter {
                        paths: vec!["Speed".to_owned(), "Rpm".to_owned()],
                    },
                )),
            }),
        );

        let response = broker
            .inspect(request)
            .await
            .expect("inspect should succeed")
            .into_inner();
        let Some(proto::inspect_response::Result::Metadata(metadata)) = response.result else {
            panic!("expected metadata response");
        };

        assert_eq!(
            metadata
                .entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<std::collections::HashSet<_>>(),
            std::collections::HashSet::from(["Vehicle.Speed", "Vehicle.Rpm"])
        );
    }

    #[tokio::test]
    async fn inspect_single_path_returns_metadata() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;
        setup_int32_signal(&broker, "Vehicle.Rpm", 1200).await;

        let response = broker
            .inspect(make_inspect_request("Vehicle.Speed", None))
            .await
            .expect("inspect should succeed")
            .into_inner();

        assert!(response.ts > 0);
        let Some(proto::inspect_response::Result::Metadata(metadata)) = response.result else {
            panic!("expected metadata response");
        };
        assert_eq!(metadata.entries.len(), 1);
        assert_eq!(metadata.entries[0].path, "Vehicle.Speed");
        assert_eq!(metadata.entries[0].description, "Test signal");
    }

    #[tokio::test]
    async fn inspect_branch_path_returns_matching_descendants() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;
        setup_int32_signal(&broker, "Vehicle.Rpm", 1200).await;
        setup_int32_signal(&broker, "Engine.Speed", 900).await;

        let response = broker
            .inspect(make_inspect_request("Vehicle", None))
            .await
            .expect("inspect should succeed")
            .into_inner();
        let Some(proto::inspect_response::Result::Metadata(metadata)) = response.result else {
            panic!("expected metadata response");
        };

        assert_eq!(
            metadata
                .entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<std::collections::HashSet<_>>(),
            std::collections::HashSet::from(["Vehicle.Speed", "Vehicle.Rpm"])
        );
    }

    #[tokio::test]
    async fn inspect_invalid_pattern_returns_invalid_argument() {
        let broker = DataBroker::default();

        let error = inspect_error(&broker, make_inspect_request("Vehicle. **", None)).await;

        assert_error(
            &error,
            ErrorCode::ErrorBadRequest,
            "Invalid Pattern Argument",
        );
    }

    #[tokio::test]
    async fn inspect_unknown_path_returns_not_found() {
        let broker = DataBroker::default();

        let error = inspect_error(&broker, make_inspect_request("Vehicle.Unknown", None)).await;

        assert_error(
            &error,
            ErrorCode::ErrorNotFound,
            "Path not found: Vehicle.Unknown",
        );
    }

    #[tokio::test]
    async fn inspect_unknown_path_in_filter_returns_not_found() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;

        let request = make_inspect_request(
            "Vehicle",
            Some(proto::InspectFilter {
                parameter_variant: Some(proto::inspect_filter::ParameterVariant::PathsParameter(
                    proto::PathsFilter {
                        paths: vec!["Unknown".to_owned()],
                    },
                )),
            }),
        );

        let error = inspect_error(&broker, request).await;

        assert_error(
            &error,
            ErrorCode::ErrorNotFound,
            "Path not found: Vehicle.Unknown",
        );
    }

    #[tokio::test]
    async fn inspect_overlapping_paths_returns_each_entry_once() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;
        setup_int32_signal(&broker, "Vehicle.Rpm", 1200).await;

        let request = make_inspect_request(
            "Vehicle",
            Some(proto::InspectFilter {
                parameter_variant: Some(proto::inspect_filter::ParameterVariant::PathsParameter(
                    proto::PathsFilter {
                        paths: vec!["*".to_owned(), "Speed".to_owned()],
                    },
                )),
            }),
        );

        let response = broker
            .inspect(request)
            .await
            .expect("inspect should succeed")
            .into_inner();
        let Some(proto::inspect_response::Result::Metadata(metadata)) = response.result else {
            panic!("expected metadata response");
        };

        assert_eq!(metadata.entries.len(), 2);
    }

    fn paths_get_filter(paths: &[&str]) -> Option<proto::GetFilter> {
        Some(proto::GetFilter {
            parameter_variant: Some(proto::get_filter::ParameterVariant::PathsParameter(
                proto::PathsFilter {
                    paths: paths.iter().map(|path| (*path).to_owned()).collect(),
                },
            )),
        })
    }

    async fn get_current_paths(
        broker: &DataBroker,
        request_path: &str,
        filter: &[&str],
    ) -> Vec<String> {
        let response = broker
            .get_current(make_get_current_request(
                request_path,
                paths_get_filter(filter),
            ))
            .await
            .unwrap()
            .into_inner();
        let Some(proto::consumer::get_current_response::Result::Data(data)) = response.result
        else {
            panic!("expected data response, got {:?}", response.result);
        };
        data.data.into_iter().map(|package| package.path).collect()
    }

    /// The request path is a root for the filter paths, not a selection itself.
    #[tokio::test]
    async fn get_current_filter_does_not_select_the_root() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;
        setup_int32_signal(&broker, "Vehicle.Rpm", 1200).await;

        assert_eq!(
            get_current_paths(&broker, "Vehicle", &["Speed"]).await,
            vec!["Vehicle.Speed"]
        );
    }

    #[tokio::test]
    async fn get_current_filter_expands_branches_and_wildcards() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Cabin.Door.Row1.IsOpen", 1).await;
        setup_int32_signal(&broker, "Vehicle.Cabin.Door.Row2.IsOpen", 2).await;
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;

        assert_eq!(
            get_current_paths(&broker, "Vehicle", &["Cabin.Door"]).await,
            vec![
                "Vehicle.Cabin.Door.Row1.IsOpen",
                "Vehicle.Cabin.Door.Row2.IsOpen"
            ]
        );
        assert_eq!(
            get_current_paths(&broker, "Vehicle.Cabin", &["Door.*.IsOpen"]).await,
            vec![
                "Vehicle.Cabin.Door.Row1.IsOpen",
                "Vehicle.Cabin.Door.Row2.IsOpen"
            ]
        );
    }

    #[tokio::test]
    async fn get_current_filter_rejects_wildcard_root() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;

        let error = get_current_error(
            &broker,
            make_get_current_request("Vehicle.*", paths_get_filter(&["Speed"])),
        )
        .await;

        assert_error(
            &error,
            ErrorCode::ErrorBadRequest,
            "Wildcards are not allowed",
        );
    }

    #[tokio::test]
    async fn get_current_unmatched_filter_path_returns_not_found() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;

        let error = get_current_error(
            &broker,
            make_get_current_request("Vehicle", paths_get_filter(&["Speed", "Unknown"])),
        )
        .await;

        assert_error(
            &error,
            ErrorCode::ErrorNotFound,
            "Path not found: Vehicle.Unknown",
        );
    }

    /// Combo filter paths are relative to the request path as well.
    #[tokio::test]
    async fn subscribe_combo_filter_paths_are_relative() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 7).await;

        let request = make_subscribe_request_with_filter(
            "Vehicle",
            proto::SubscribeFilter {
                parameter_variant: Some(ComboFilter(proto::ComboFilter {
                    paths_parameter: Some(proto::PathsFilter {
                        paths: vec!["Speed".to_owned()],
                    }),
                    misc_parameter: None,
                })),
            },
        );
        let mut stream = broker
            .subscribe_current(request)
            .await
            .expect("subscribe_current should succeed")
            .into_inner();

        let first = stream.next().await.expect("success frame").expect("ok");
        assert!(matches!(first.message_type, Some(MessageType::Success(_))));
        let second = stream.next().await.expect("event frame").expect("ok");
        match second.message_type {
            Some(MessageType::Event(event)) => {
                let data = event.data.expect("Event must carry data");
                assert_eq!(data.data[0].path, "Vehicle.Speed");
                assert_eq!(extract_int32(&data), 7);
            }
            other => panic!("expected Event frame, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn inspect_path_too_long_returns_invalid_argument() {
        let broker = DataBroker::default();
        let long_path = "A".repeat(MAX_REQUEST_PATH_LENGTH + 1);

        let error = inspect_error(&broker, make_inspect_request(&long_path, None)).await;

        assert_error(&error, ErrorCode::ErrorBadRequest, "maximum length");
    }

    #[tokio::test]
    async fn inspect_without_permissions_is_unauthenticated() {
        let broker = DataBroker::default();
        let request = tonic::Request::new(proto::InspectRequest {
            path: "Vehicle.Speed".to_owned(),
            filter: None,
        });

        let error = broker.inspect(request).await.unwrap_err();

        assert_eq!(error.code(), tonic::Code::Unauthenticated);
    }

    /// First frame on stream is a success frame with the subscription ID.
    #[tokio::test]
    async fn subscribe_first_frame_is_success() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;

        let request = make_subscribe_request("Vehicle.Speed");

        let mut stream = broker
            .subscribe_current(request)
            .await
            .expect("subscribe_current should succeed")
            .into_inner();

        let first = stream
            .next()
            .await
            .expect("stream must not be empty")
            .expect("first frame must be Ok");

        match first.message_type {
            Some(MessageType::Success(SubscribeSuccess { subscription_id })) => {
                assert!(
                    !subscription_id.is_empty(),
                    "subscription_id must not be empty"
                );
            }
            other => panic!("expected Success frame, got {other:?}"),
        }
    }

    /// Second frame on stream is the initial value event.
    #[tokio::test]
    async fn subscribe_second_frame_is_initial_value() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 99).await;

        let request = make_subscribe_request("Vehicle.Speed");

        let mut stream = broker
            .subscribe_current(request)
            .await
            .expect("subscribe_current should succeed")
            .into_inner();

        // Skip the Success frame.
        let _ = stream.next().await;

        let second = stream
            .next()
            .await
            .expect("stream must have a second frame")
            .expect("second frame must be Ok");

        match second.message_type {
            Some(MessageType::Event(event)) => {
                let data = event.data.expect("Event must carry data");
                assert_eq!(extract_int32(&data), 99);
                assert!(!event.subscription_id.is_empty());
            }
            other => panic!("expected Event frame, got {other:?}"),
        }
    }

    /// Event frame's subscription ID matches the one from the initial success frame.
    #[tokio::test]
    async fn subscribe_event_subscription_id_matches_success() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 0).await;

        let request = make_subscribe_request("Vehicle.Speed");

        let mut stream = broker
            .subscribe_current(request)
            .await
            .expect("subscribe_current should succeed")
            .into_inner();

        let success_id = match stream.next().await.unwrap().unwrap().message_type {
            Some(MessageType::Success(SubscribeSuccess { subscription_id })) => subscription_id,
            other => panic!("expected Success, got {other:?}"),
        };

        let event_id = match stream.next().await.unwrap().unwrap().message_type {
            Some(MessageType::Event(event)) => event.subscription_id,
            other => panic!("expected Event, got {other:?}"),
        };

        assert_eq!(success_id, event_id);
    }

    /// Subsequent updates are received as Event frames.
    #[tokio::test]
    async fn subscribe_receives_subsequent_update() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 10).await;

        let request = make_subscribe_request("Vehicle.Speed");

        let mut stream = broker
            .subscribe_current(request)
            .await
            .expect("subscribe_current should succeed")
            .into_inner();

        let _ = stream.next().await;
        let _ = stream.next().await;

        publish_int32(&broker, "Vehicle.Speed", 120).await;

        let frame = stream
            .next()
            .await
            .expect("must receive update")
            .expect("frame must be Ok");

        match frame.message_type {
            Some(MessageType::Event(event)) => {
                assert_eq!(extract_int32(event.data.as_ref().unwrap()), 120);
            }
            other => panic!("expected Event, got {other:?}"),
        }
    }

    /// Subscribing to an unknown path returns a NotFound error frame.
    #[tokio::test]
    async fn subscribe_unknown_path_returns_not_found() {
        let broker = DataBroker::default();

        let error = subscribe_error(&broker, make_subscribe_request("Vehicle.DoesNotExist")).await;

        assert_error(
            &error,
            ErrorCode::ErrorNotFound,
            "Path not found: Vehicle.DoesNotExist",
        );
    }

    /// Subscribing with a path that exceeds the maximum length returns a BadRequest error frame.
    #[tokio::test]
    async fn subscribe_path_too_long_returns_bad_request() {
        let broker = DataBroker::default();

        let long_path = "A".repeat(MAX_REQUEST_PATH_LENGTH + 1);
        let error = subscribe_error(&broker, make_subscribe_request(&long_path)).await;

        assert_error(&error, ErrorCode::ErrorBadRequest, "maximum length");
    }

    /// Filters without a parameter set leave the subscription unfiltered.
    #[tokio::test]
    async fn subscribe_accepts_filters_without_parameters() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;

        let filters = [
            proto::SubscribeFilter {
                parameter_variant: None,
            },
            proto::SubscribeFilter {
                parameter_variant: Some(MiscParameter(proto::MiscFilter {
                    parameter_variant: None,
                })),
            },
        ];
        for filter in filters {
            let mut stream = broker
                .subscribe_current(make_subscribe_request_with_filter("Vehicle.Speed", filter))
                .await
                .expect("subscribe_current should succeed")
                .into_inner();
            let first = stream.next().await.expect("success frame").expect("ok");
            assert!(matches!(first.message_type, Some(MessageType::Success(_))));
        }
    }

    #[tokio::test]
    async fn subscribe_rejects_time_based_filter() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;

        let request = make_subscribe_request_with_filter(
            "Vehicle.Speed",
            proto::SubscribeFilter {
                parameter_variant: Some(MiscParameter(proto::MiscFilter {
                    parameter_variant: Some(TimebasedParameter(proto::TimebasedFilter {
                        period: 100,
                    })),
                })),
            },
        );
        let error = subscribe_error(&broker, request).await;

        assert_error(&error, ErrorCode::ErrorBadRequest, "not yet supported");
    }

    #[tokio::test]
    async fn subscribe_paths_filter_is_relative() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 7).await;

        let request = make_subscribe_request_with_filter(
            "Vehicle",
            proto::SubscribeFilter {
                parameter_variant: Some(PathsParameter(proto::PathsFilter {
                    paths: vec!["Speed".to_owned()],
                })),
            },
        );
        let mut stream = broker
            .subscribe_current(request)
            .await
            .expect("subscribe_current should succeed")
            .into_inner();

        let first = stream.next().await.expect("success frame").expect("ok");
        assert!(matches!(first.message_type, Some(MessageType::Success(_))));
        let second = stream.next().await.expect("event frame").expect("ok");
        let Some(MessageType::Event(event)) = second.message_type else {
            panic!("expected Event frame");
        };
        assert_eq!(
            event.data.expect("event data").data[0].path,
            "Vehicle.Speed"
        );
    }

    #[tokio::test]
    async fn get_current_rejects_empty_paths_filter() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;

        let error = get_current_error(
            &broker,
            make_get_current_request("Vehicle", paths_get_filter(&[])),
        )
        .await;

        assert_error(&error, ErrorCode::ErrorBadRequest, "at least one path");
    }

    /// Read permission errors from the broker are reported in-band for both
    /// GetCurrent and SubscribeCurrent.
    #[tokio::test]
    async fn data_requests_report_permission_errors_in_band() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;

        let no_read = permissions::Permissions::builder().build().unwrap();
        let expired = permissions::Permissions::builder()
            .add_read_permission(permissions::Permission::All)
            .expires_at(SystemTime::now() - std::time::Duration::from_secs(1))
            .build()
            .unwrap();
        let cases = [
            (no_read, ErrorCode::ErrorForbidden),
            (expired, ErrorCode::ErrorUnauthorized),
        ];
        for (permissions, code) in cases {
            let mut get_request = make_get_current_request("Vehicle.Speed", None);
            get_request.extensions_mut().insert(permissions.clone());
            let error = get_current_error(&broker, get_request).await;
            assert_eq!(error.number(), code, "GetCurrent: {error:?}");

            let mut subscribe_request = make_subscribe_request("Vehicle.Speed");
            subscribe_request.extensions_mut().insert(permissions);
            let error = subscribe_error(&broker, subscribe_request).await;
            assert_eq!(error.number(), code, "SubscribeCurrent: {error:?}");
        }
    }

    /// A subscription closed by the broker because the subscriber's
    /// permissions expired ends with a "Permission expired" error frame.
    #[tokio::test]
    async fn subscribe_reports_expired_permissions_before_closing() {
        let broker = DataBroker::default();
        // Expired subscriptions are removed by the housekeeping task.
        broker.start_housekeeping_task();
        setup_int32_signal(&broker, "Vehicle.Speed", 10).await;

        let expires_in = std::time::Duration::from_millis(200);
        let short_lived = permissions::Permissions::builder()
            .add_read_permission(permissions::Permission::All)
            .expires_at(SystemTime::now() + expires_in)
            .build()
            .unwrap();
        let mut request = make_subscribe_request("Vehicle.Speed");
        request.extensions_mut().insert(short_lived);

        let mut stream = broker
            .subscribe_current(request)
            .await
            .expect("subscribe_current should succeed")
            .into_inner();
        let _ = stream.next().await; // Success
        let _ = stream.next().await; // Initial value

        let frame = tokio::time::timeout(std::time::Duration::from_secs(3), stream.next())
            .await
            .expect("stream should end promptly after expiry")
            .expect("must receive error frame")
            .expect("frame must be Ok");
        match frame.message_type {
            Some(MessageType::Error(proto::SubscribeError { error: Some(error) })) => {
                assert_eq!(error.number(), ErrorCode::ErrorUnauthorized);
                assert_eq!(error.reason(), ErrorReason::ReasonInvalidToken);
            }
            other => panic!("expected Error frame, got {other:?}"),
        }
        assert!(stream.next().await.is_none(), "stream must end after error");
    }

    /// Only the time based misc filter is supported, also inside a combo filter.
    #[tokio::test]
    async fn subscribe_rejects_unsupported_misc_filter() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 42).await;
        let change_filter = || proto::MiscFilter {
            parameter_variant: Some(proto::misc_filter::ParameterVariant::ChangeParameter(
                proto::ChangeFilter {
                    logic_op: proto::Operator::Gt.into(),
                    diff: 1,
                },
            )),
        };
        let filters = [
            proto::SubscribeFilter {
                parameter_variant: Some(MiscParameter(change_filter())),
            },
            proto::SubscribeFilter {
                parameter_variant: Some(ComboFilter(proto::ComboFilter {
                    paths_parameter: None,
                    misc_parameter: Some(change_filter()),
                })),
            },
        ];

        for filter in filters {
            let error = subscribe_error(
                &broker,
                make_subscribe_request_with_filter("Vehicle.Speed", filter),
            )
            .await;

            assert_error(
                &error,
                ErrorCode::ErrorBadRequest,
                "Misc filters are not supported",
            );
        }
    }

    /// Subscribing without the necessary permissions returns an Unauthenticated error.
    #[tokio::test]
    async fn subscribe_without_permissions_is_unauthenticated() {
        let broker = DataBroker::default();

        let request = tonic::Request::new(SubscribeCurrentRequest {
            path: "Vehicle.Speed".to_string(),
            filter: None,
        });

        match broker.subscribe_current(request).await {
            Err(status) => assert_eq!(status.code(), tonic::Code::Unauthenticated),
            Ok(_) => panic!("expected Unauthenticated, got Ok"),
        }
    }

    fn make_unsubscribe_request(
        subscription_id: &str,
    ) -> tonic::Request<proto::UnsubscribeRequest> {
        let mut req = tonic::Request::new(proto::UnsubscribeRequest {
            subscription_id: subscription_id.to_string(),
        });
        req.extensions_mut().insert(permissions::ALLOW_ALL.clone());
        req
    }

    /// Subscribes to `path` with full permissions and returns the subscription ID.
    async fn subscribe_id(broker: &DataBroker, path: &str) -> String {
        let mut stream = broker
            .subscribe_current(make_subscribe_request(path))
            .await
            .expect("subscribe must succeed")
            .into_inner();
        match stream.next().await.unwrap().unwrap().message_type {
            Some(MessageType::Success(SubscribeSuccess { subscription_id })) => subscription_id,
            other => panic!("expected Success frame, got {other:?}"),
        }
    }

    /// Unsubscribe errors are returned in-band, not as gRPC errors.
    #[tokio::test]
    async fn unsubscribe_permission_errors_are_in_band() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 0).await;

        let expired = permissions::Permissions::builder()
            .add_read_permission(permissions::Permission::All)
            .expires_at(SystemTime::now() - std::time::Duration::from_secs(1))
            .build()
            .unwrap();

        let subscription_id = subscribe_id(&broker, "Vehicle.Speed").await;
        let mut request = tonic::Request::new(proto::UnsubscribeRequest { subscription_id });
        request.extensions_mut().insert(expired);

        let response = broker
            .unsubscribe(request)
            .await
            .expect("unsubscribe must not return a gRPC error")
            .into_inner();

        match response.result {
            Some(proto::unsubscribe_response::Result::Error(error)) => {
                assert_error(&error, ErrorCode::ErrorUnauthorized, "Permission expired")
            }
            other => panic!("expected Error result, got {other:?}"),
        }
    }

    /// A caller other than the subscription's owner is told the subscription
    /// does not exist, even if it can read every subscribed path, and the
    /// subscription stays in place.
    #[tokio::test]
    async fn unsubscribe_by_other_subject_returns_not_found() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 0).await;

        let intruder = permissions::Permissions::builder()
            .subject("intruder")
            .add_read_permission(permissions::Permission::All)
            .build()
            .unwrap();

        let subscription_id = subscribe_id(&broker, "Vehicle.Speed").await;
        let mut request = tonic::Request::new(proto::UnsubscribeRequest {
            subscription_id: subscription_id.clone(),
        });
        request.extensions_mut().insert(intruder);

        let response = broker
            .unsubscribe(request)
            .await
            .expect("unsubscribe must not return a gRPC error")
            .into_inner();

        match response.result {
            Some(proto::unsubscribe_response::Result::Error(error)) => {
                assert_error(&error, ErrorCode::ErrorNotFound, "Subscription not found")
            }
            other => panic!("expected Error result, got {other:?}"),
        }

        // The owner can still unsubscribe.
        let response = broker
            .unsubscribe(make_unsubscribe_request(&subscription_id))
            .await
            .expect("unsubscribe must not return a gRPC error")
            .into_inner();
        assert!(
            matches!(
                response.result,
                Some(proto::unsubscribe_response::Result::Success(()))
            ),
            "expected Success result, got {:?}",
            response.result
        );
    }

    /// Unsubscribing with a malformed or unknown subscription ID returns an error.
    #[tokio::test]
    async fn unsubscribe_invalid_or_unknown_id_returns_error() {
        let broker = DataBroker::default();
        let unknown = uuid::Uuid::new_v4().to_string();
        let cases = [
            (
                "no-such-id",
                ErrorCode::ErrorBadRequest,
                "Invalid subscription ID",
            ),
            (
                unknown.as_str(),
                ErrorCode::ErrorNotFound,
                "Subscription not found",
            ),
        ];

        for (subscription_id, code, description) in cases {
            let response = broker
                .unsubscribe(make_unsubscribe_request(subscription_id))
                .await
                .expect("unsubscribe must not return a gRPC error")
                .into_inner();

            match response.result {
                Some(proto::unsubscribe_response::Result::Error(error)) => {
                    assert_error(&error, code, description)
                }
                other => panic!("expected Error result, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn unsubscribe_known_id_returns_success() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 0).await;

        let request = make_subscribe_request("Vehicle.Speed");

        let mut stream = broker
            .subscribe_current(request)
            .await
            .expect("subscribe must succeed")
            .into_inner();

        let subscription_id = match stream.next().await.unwrap().unwrap().message_type {
            Some(MessageType::Success(SubscribeSuccess { subscription_id })) => subscription_id,
            other => panic!("expected Success frame, got {other:?}"),
        };

        let response = broker
            .unsubscribe(make_unsubscribe_request(&subscription_id))
            .await
            .expect("unsubscribe must not return a gRPC error")
            .into_inner();

        assert!(
            matches!(
                response.result,
                Some(proto::unsubscribe_response::Result::Success(()))
            ),
            "expected Success result, got {:?}",
            response.result
        );
    }

    /// Unsubscribe closes a stream
    #[tokio::test]
    async fn unsubscribe_closes_stream() {
        let broker = DataBroker::default();
        setup_int32_signal(&broker, "Vehicle.Speed", 10).await;

        let request = make_subscribe_request("Vehicle.Speed");

        let mut stream = broker
            .subscribe_current(request)
            .await
            .expect("subscribe must succeed")
            .into_inner();

        let subscription_id = match stream.next().await.unwrap().unwrap().message_type {
            Some(MessageType::Success(SubscribeSuccess { subscription_id })) => subscription_id,
            other => panic!("expected Success frame, got {other:?}"),
        };

        let _ = stream.next().await;

        broker
            .unsubscribe(make_unsubscribe_request(&subscription_id))
            .await
            .expect("unsubscribe must succeed");

        let next = tokio::time::timeout(std::time::Duration::from_millis(200), stream.next())
            .await
            .expect("stream should close promptly after Unsubscribe");

        assert!(
            next.is_none(),
            "stream must be closed after Unsubscribe, got {next:?}"
        );
    }

    #[tokio::test]
    async fn set_target_rejects_invalid_batches() {
        let broker = DataBroker::default();
        setup_entry(
            &broker,
            "Vehicle.TestActuator",
            broker::DataType::Bool,
            broker::EntryType::Actuator,
        )
        .await;
        setup_entry(
            &broker,
            "Vehicle.OtherActuator",
            broker::DataType::Bool,
            broker::EntryType::Actuator,
        )
        .await;
        setup_entry(
            &broker,
            "Vehicle.IntActuator",
            broker::DataType::Int32,
            broker::EntryType::Actuator,
        )
        .await;
        setup_entry(
            &broker,
            "Vehicle.TestSensor",
            broker::DataType::Bool,
            broker::EntryType::Sensor,
        )
        .await;

        let service_package = make_target_package(
            "Vehicle.TestActuator",
            proto::value_type::ValueType::Bool(true),
        );
        let too_long_package = make_target_package(
            &"a".repeat(MAX_REQUEST_PATH_LENGTH + 1),
            proto::value_type::ValueType::Bool(true),
        );
        let empty_package = proto::DataPackageTarget {
            path: service_package.path.clone(),
            dp: Vec::new(),
        };
        let missing_value_package = proto::DataPackageTarget {
            path: service_package.path.clone(),
            dp: vec![proto::DataPointTarget { value: None }],
        };
        let struct_package = proto::DataPackageTarget {
            path: "Vehicle.OtherActuator".to_owned(),
            dp: vec![proto::DataPointTarget {
                value: Some(proto::ValueType {
                    value_type: Some(proto::value_type::ValueType::ValueObject(
                        proto::ValueObject::default(),
                    )),
                }),
            }],
        };
        let wrong_type_package = make_target_package(
            "Vehicle.IntActuator",
            proto::value_type::ValueType::Bool(true),
        );
        let sensor_package = make_target_package(
            "Vehicle.TestSensor",
            proto::value_type::ValueType::Bool(true),
        );

        let cases = [
            (None, "No target data provided"),
            (Some(Vec::new()), "No target data provided"),
            (
                Some(vec![empty_package.clone()]),
                "No target datapoints provided",
            ),
            (
                Some(vec![service_package.clone(), empty_package]),
                "No target datapoints provided",
            ),
            (
                Some(vec![missing_value_package]),
                "No target value provided",
            ),
            (
                Some(vec![struct_package.clone()]),
                "Struct values are not supported",
            ),
            (
                Some(vec![service_package.clone(), struct_package]),
                "Struct values are not supported",
            ),
            (Some(vec![too_long_package]), "Path exceeds maximum length"),
            (
                Some(vec![service_package.clone(), wrong_type_package]),
                "Vehicle.IntActuator",
            ),
            (Some(vec![service_package, sensor_package]), "non-actuator"),
        ];

        for (data, expected_message) in cases {
            let error = set_target_error(
                &broker,
                make_set_target_request(data.map(|data| proto::DataPackagesTarget { data })),
            )
            .await;
            assert_error(&error, ErrorCode::ErrorBadRequest, expected_message);
        }
    }

    #[tokio::test]
    async fn set_target_without_actuate_permission_is_denied() {
        let broker = DataBroker::default();
        setup_entry(
            &broker,
            "Vehicle.TestActuator",
            broker::DataType::Bool,
            broker::EntryType::Actuator,
        )
        .await;
        let read_only = permissions::Permissions::builder()
            .add_read_permission(permissions::Permission::All)
            .build()
            .expect("permissions should build");
        let mut request = tonic::Request::new(proto::consumer::SetTargetRequest {
            data: Some(proto::DataPackagesTarget {
                data: vec![make_target_package(
                    "Vehicle.TestActuator",
                    proto::value_type::ValueType::Bool(true),
                )],
            }),
        });
        request.extensions_mut().insert(read_only);

        let error = set_target_error(&broker, request).await;

        assert_eq!(error.number(), ErrorCode::ErrorForbidden);
    }

    #[tokio::test]
    async fn set_target_requires_permissions() {
        let broker = DataBroker::default();
        let request = tonic::Request::new(proto::consumer::SetTargetRequest { data: None });

        let error = broker.set_target(request).await.unwrap_err();

        assert_eq!(error.code(), tonic::Code::Unauthenticated);
    }

    #[tokio::test]
    async fn set_target_unknown_path_returns_not_found() {
        let broker = DataBroker::default();
        let request = make_set_target_request(Some(proto::DataPackagesTarget {
            data: vec![proto::DataPackageTarget {
                path: "Vehicle.Unknown".to_owned(),
                dp: vec![proto::DataPointTarget {
                    value: Some(proto::ValueType {
                        value_type: Some(proto::value_type::ValueType::Bool(true)),
                    }),
                }],
            }],
        }));

        let error = set_target_error(&broker, request).await;

        assert_error(
            &error,
            ErrorCode::ErrorNotFound,
            "Path not found: Vehicle.Unknown",
        );
    }

    #[tokio::test]
    async fn set_target_without_actuation_provider_returns_error() {
        let broker = DataBroker::default();
        broker
            .authorized_access(&permissions::ALLOW_ALL)
            .add_entry(
                "Vehicle.TestActuator".to_owned(),
                broker::DataType::Bool,
                broker::ChangeType::OnChange,
                broker::EntryType::Actuator,
                "Test actuator".to_owned(),
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let request = make_set_target_request(Some(proto::DataPackagesTarget {
            data: vec![proto::DataPackageTarget {
                path: "Vehicle.TestActuator".to_owned(),
                dp: vec![proto::DataPointTarget {
                    value: Some(proto::ValueType {
                        value_type: Some(proto::value_type::ValueType::Bool(true)),
                    }),
                }],
            }],
        }));

        let error = set_target_error(&broker, request).await;

        assert_eq!(error.number(), ErrorCode::ErrorServiceUnavailable);
        assert_eq!(error.reason(), ErrorReason::ReasonServiceUnavailable);
    }

    #[tokio::test]
    async fn set_target_forwards_values_to_actuation_provider() {
        let broker = DataBroker::default();
        let id = setup_entry(
            &broker,
            "Vehicle.TestActuator",
            broker::DataType::Bool,
            broker::EntryType::Actuator,
        )
        .await;
        let mut receiver = register_mock_provider(&broker, id, false).await;

        let response = broker
            .set_target(make_set_target_request(Some(proto::DataPackagesTarget {
                data: vec![make_target_package(
                    "Vehicle.TestActuator",
                    proto::value_type::ValueType::Bool(true),
                )],
            })))
            .await
            .expect("set_target should succeed")
            .into_inner();

        assert!(response.ts > 0);
        assert!(
            matches!(
                response.result,
                Some(proto::consumer::set_target_response::Result::Success(()))
            ),
            "expected Success result, got {:?}",
            response.result
        );
        let changes = receiver.try_recv().expect("provider must receive changes");
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].id, id);
        assert_eq!(changes[0].data_value, broker::DataValue::Bool(true));
    }

    #[tokio::test]
    async fn set_target_provider_failure_returns_bad_gateway() {
        let broker = DataBroker::default();
        let id = setup_entry(
            &broker,
            "Vehicle.TestActuator",
            broker::DataType::Bool,
            broker::EntryType::Actuator,
        )
        .await;
        let _receiver = register_mock_provider(&broker, id, true).await;

        let error = set_target_error(
            &broker,
            make_set_target_request(Some(proto::DataPackagesTarget {
                data: vec![make_target_package(
                    "Vehicle.TestActuator",
                    proto::value_type::ValueType::Bool(true),
                )],
            })),
        )
        .await;

        assert_error(&error, ErrorCode::ErrorBadGateway, "Provider stream closed");
        assert_eq!(error.reason(), ErrorReason::ReasonBadGateway);
    }
}
