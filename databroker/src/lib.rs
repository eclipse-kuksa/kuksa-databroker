/********************************************************************************
 * Copyright (c) 2022 Contributors to the Eclipse Foundation
 *
 * See the NOTICE file(s) distributed with this work for additional
 * information regarding copyright ownership.
 *
 * This program and the accompanying materials are made available under the
 * terms of the Apache License 2.0 which is available at
 * http://www.apache.org/licenses/LICENSE-2.0
 *
 * SPDX-License-Identifier: Apache-2.0
 ********************************************************************************/

pub mod authorization;
pub mod broker;
pub mod filter;
pub mod glob;
pub mod grpc;
pub mod open_telemetry;
#[cfg(feature = "yoriito-viss")]
pub mod path_selection;
pub mod permissions;
pub mod types;
pub mod vss;

#[cfg(feature = "viss")]
pub mod viss;

#[cfg(feature = "otel")]
pub use open_telemetry::shutdown_telemetry;

use tracing::info;

#[cfg(feature = "otel")]
use {
    open_telemetry::{init_metrics, init_trace},
    opentelemetry::global,
    opentelemetry_sdk::propagation::TraceContextPropagator,
    tracing_subscriber::layer::SubscriberExt,
};

#[cfg(not(feature = "otel"))]
pub fn init_logging() {
    use std::fmt::Write;
    use tracing_subscriber::filter::EnvFilter;

    let mut output = String::from("Init logging from RUST_LOG");
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|err| {
        output.write_fmt(format_args!(" ({err})")).unwrap();
        // If no environment variable set, this is the default
        EnvFilter::new("info")
    });
    tracing_subscriber::fmt::Subscriber::builder()
        .with_env_filter(filter)
        .try_init()
        .expect("Unable to install global logging subscriber");

    info!("{}", output);
}

#[cfg(feature = "otel")]
pub fn init_logging() {
    let output = String::from("Init logging from RUST_LOG");

    // Set OpenTelemetry trace propagator
    global::set_text_map_propagator(TraceContextPropagator::new());

    // Initialize OpenTelemetry tracer
    let tracer = init_trace().expect("Failed to initialize tracer");

    // Initialize OpenTelemetry metrics pipeline (used for broadcast_drops_total
    // and any future counters). Held via the global meter provider; the
    // provider handle is dropped here and managed internally.
    let _controller = init_metrics().expect("Failed to initialize metrics provider");

    // telemetry layer
    let telemetry = tracing_opentelemetry::layer().with_tracer(tracer);

    let subscriber = tracing_subscriber::fmt::Subscriber::builder()
        .with_max_level(tracing::Level::INFO) // adjust this log level as needed
        .finish()
        .with(telemetry); // Add telemetry layer

    // Set the subscriber as the global default for tracing
    tracing::subscriber::set_global_default(subscriber)
        .expect("Unable to install global logging subscriber");

    info!("{}", output);
}
