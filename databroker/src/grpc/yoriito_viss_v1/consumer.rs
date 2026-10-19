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

use std::pin::Pin;

use databroker_proto::yoriito::viss::v1 as proto;

use tokio_stream::Stream;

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
        _request: tonic::Request<proto::consumer::SubscribeCurrentRequest>,
    ) -> Result<tonic::Response<Self::SubscribeCurrentStream>, tonic::Status> {
        return Err(tonic::Status::unimplemented(
            "SubscribeCurrent is not implemented",
        ));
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

    async fn unsubscribe(
        &self,
        _request: tonic::Request<proto::UnsubscribeRequest>,
    ) -> Result<tonic::Response<proto::UnsubscribeResponse>, tonic::Status> {
        return Err(tonic::Status::unimplemented(
            "Unsubscribe is not implemented",
        ));
    }
}
