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

pub mod server;

mod kuksa_val_v1;
mod kuksa_val_v2;
#[cfg(feature = "yoriito-viss")]
mod yoriito_viss_v1;

/// Maximum length of a signal path accepted in a request.
pub(crate) const MAX_REQUEST_PATH_LENGTH: usize = 1000;

/// Returned by [`check_path_length`] when a path exceeds [`MAX_REQUEST_PATH_LENGTH`].
#[derive(Debug)]
pub(crate) struct PathTooLong;

impl std::fmt::Display for PathTooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Path exceeds maximum length of {MAX_REQUEST_PATH_LENGTH}"
        )
    }
}

pub(crate) fn check_path_length(path: &str) -> Result<(), PathTooLong> {
    if path.len() > MAX_REQUEST_PATH_LENGTH {
        return Err(PathTooLong);
    }
    Ok(())
}
