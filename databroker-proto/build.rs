/********************************************************************************
 * Copyright (c) 2022, 2023 Contributors to the Eclipse Foundation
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

use std::{env, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    std::env::set_var("PROTOC", protobuf_src::protoc());
    tonic_prost_build::configure()
        .compile_well_known_types(false)
        .protoc_arg("--experimental_allow_proto3_optional")
        .compile_protos(
            &[
                "proto/kuksa/val/v1/val.proto",
                "proto/kuksa/val/v1/types.proto",
                "proto/kuksa/val/v2/val.proto",
                "proto/kuksa/val/v2/types.proto",
            ],
            &["proto"],
        )?;

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    tonic_prost_build::configure()
        .file_descriptor_set_path(out_dir.join("kuksa.val.v2_descriptor.bin"))
        .compile_protos(
            &[
                "proto/kuksa/val/v2/val.proto",
                "proto/kuksa/val/v2/types.proto",
            ],
            &["proto"],
        )
        .unwrap();
    tonic_prost_build::configure()
        .file_descriptor_set_path(out_dir.join("kuksa.val.v1_descriptor.bin"))
        .compile_protos(
            &[
                "proto/kuksa/val/v1/val.proto",
                "proto/kuksa/val/v1/types.proto",
            ],
            &["proto"],
        )
        .unwrap();

    #[cfg(feature = "yoriito-viss")]
    tonic_prost_build::configure()
        .compile_well_known_types(false)
        .protoc_arg("--experimental_allow_proto3_optional")
        .file_descriptor_set_path(out_dir.join("yoriito.viss.v1_descriptor.bin"))
        .compile_protos(
            &[
                // producer.proto is intentionally excluded: only the consumer
                // service is implemented, and including it would make gRPC
                // reflection advertise an unimplemented producer service.
                "yoriito-viss/proto/yoriito/viss/v1/types/error.proto",
                "yoriito-viss/proto/yoriito/viss/v1/types/filter.proto",
                "yoriito-viss/proto/yoriito/viss/v1/types/value.proto",
                "yoriito-viss/proto/yoriito/viss/v1/common.proto",
                "yoriito-viss/proto/yoriito/viss/v1/consumer.proto",
            ],
            &["yoriito-viss/proto"],
        )
        .unwrap();
    Ok(())
}
