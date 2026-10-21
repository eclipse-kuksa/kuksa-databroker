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
use crate::broker::{self};

use std::collections::HashMap;
use std::pin::Pin;
use std::time::SystemTime;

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

const MAX_REQUEST_PATH_LENGTH: usize = 1000;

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

async fn subscribe_entries(
    broker: &broker::AuthorizedAccess<'_, '_>,
    request: SubscribeCurrentRequest,
) -> Result<(uuid::Uuid, impl Stream<Item = Option<broker::EntryUpdates>>), proto::Error> {
    let mut paths = vec![request.path];
    let mut interval_ms: Option<u32> = None;

    let mut apply_misc_filter = |misc: proto::MiscFilter| match misc.parameter_variant {
        Some(TimebasedParameter(t)) => {
            interval_ms = Some(t.period);
            Ok(())
        }
        Some(_) => Err(viss_error(
            ErrorCode::ErrorBadRequest,
            ErrorReason::ReasonBadRequest,
            "Only time based filter is supported",
        )),
        None => Ok(()),
    };

    if let Some(filter) = request.filter {
        match filter.parameter_variant {
            Some(PathsParameter(p)) => paths.extend(p.paths),
            Some(MiscParameter(m)) => apply_misc_filter(m)?,
            Some(ComboFilter(c)) => {
                if let Some(p) = c.paths_parameter {
                    paths.extend(p.paths);
                }
                if let Some(m) = c.misc_parameter {
                    apply_misc_filter(m)?;
                }
            }
            None => {}
        }
    }

    let mut valid_requests: HashMap<i32, HashSet<broker::Field>> = HashMap::new();
    for path in &paths {
        if path.len() > MAX_REQUEST_PATH_LENGTH {
            return Err(viss_error(
                ErrorCode::ErrorBadRequest,
                ErrorReason::ReasonInvalidData,
                format!("Path exceeds maximum length of {MAX_REQUEST_PATH_LENGTH}"),
            ));
        }
        let id = broker.get_id_by_path(path).await.ok_or_else(|| {
            viss_error(
                ErrorCode::ErrorNotFound,
                ErrorReason::ReasonUnavailableData,
                format!("Path not found: {path}"),
            )
        })?;
        valid_requests.insert(id, HashSet::from([broker::Field::Datapoint]));
    }

    broker
        .subscribe_with_id(valid_requests, None, interval_ms)
        .await
        .map_err(|error| proto::Error::from(&error))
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
        let permissions = match request.extensions().get::<Permissions>() {
            Some(permissions) => permissions.clone(),
            None => return Err(tonic::Status::unauthenticated("Unauthenticated")),
        };

        let broker = self.authorized_access(&permissions);

        let (subscription_id, broker_stream) =
            match subscribe_entries(&broker, request.into_inner()).await {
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
                let data: proto::DataPackagesCurrent = updates.into();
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
                Err(crate::permissions::PermissionError::Expired) => Some(viss_error(
                    ErrorCode::ErrorUnauthorized,
                    ErrorReason::ReasonInvalidToken,
                    "Permission expired",
                )),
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
        _request: tonic::Request<proto::consumer::GetCurrentRequest>,
    ) -> Result<tonic::Response<proto::consumer::GetCurrentResponse>, tonic::Status> {
        return Err(tonic::Status::unimplemented(
            "GetCurrent is not implemented",
        ));
    }

    async fn inspect(
        &self,
        _request: tonic::Request<proto::InspectRequest>,
    ) -> Result<tonic::Response<proto::InspectResponse>, tonic::Status> {
        return Err(tonic::Status::unimplemented("Inspect is not implemented"));
    }

    async fn set_target(
        &self,
        _request: tonic::Request<proto::consumer::SetTargetRequest>,
    ) -> Result<tonic::Response<proto::consumer::SetTargetResponse>, tonic::Status> {
        return Err(tonic::Status::unimplemented("SetTarget is not implemented"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        broker::{self, DataBroker},
        permissions,
    };
    use databroker_proto::yoriito::viss::v1::consumer::viss_server::Viss;
    use databroker_proto::yoriito::viss::v1::SubscribeSuccess;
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

    fn make_subscribe_request_with_filter(
        path: &str,
        filter: proto::SubscribeFilter,
    ) -> tonic::Request<SubscribeCurrentRequest> {
        let mut request = make_subscribe_request(path);
        request.get_mut().filter = Some(filter);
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
                "Only time based filter is supported",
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

        let no_read = permissions::Permissions::builder().build().unwrap();
        let expired = permissions::Permissions::builder()
            .add_read_permission(permissions::Permission::All)
            .expires_at(SystemTime::now() - std::time::Duration::from_secs(1))
            .build()
            .unwrap();
        let cases = [
            (no_read, ErrorCode::ErrorForbidden, "Not authorized"),
            (expired, ErrorCode::ErrorUnauthorized, "Permission expired"),
        ];

        for (permissions, code, description) in cases {
            let subscription_id = subscribe_id(&broker, "Vehicle.Speed").await;
            let mut request = tonic::Request::new(proto::UnsubscribeRequest { subscription_id });
            request.extensions_mut().insert(permissions);

            let response = broker
                .unsubscribe(request)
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
}
