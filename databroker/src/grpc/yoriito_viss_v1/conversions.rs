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
use crate::broker;
use crate::grpc::PathTooLong;
use crate::types::DataValue;
use databroker_proto::yoriito::viss::v1 as proto;
use databroker_proto::yoriito::viss::v1::{
    value_type::ValueType as ProtoValueType, BoolArray, DoubleArray, FloatArray, Int32Array,
    Int64Array, StringArray, Uint32Array, Uint64Array,
};

use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::debug;

/// Convert a [`SystemTime`] to epoch milliseconds.
pub(crate) fn system_time_to_i64(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_else(|error| -(error.duration().as_millis() as i64))
}

/// Convert a milliseconds timestamp to a [`SystemTime`].
fn i64_to_system_time(timestamp: i64) -> SystemTime {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(timestamp)
        .unwrap_or_default()
        .into()
}

impl TryFrom<&proto::DataPointCurrent> for broker::Datapoint {
    type Error = proto::Error;

    /// `stored_timestamp` is the server's receive time, so the client-sent value
    /// is ignored and `ts` is set to now. Only `produced_timestamp` is kept.
    fn try_from(datapoint: &proto::DataPointCurrent) -> Result<Self, proto::Error> {
        Ok(broker::Datapoint {
            ts: SystemTime::now(),
            source_ts: datapoint.produced_timestamp.map(i64_to_system_time),
            value: broker::DataValue::try_from(datapoint)?,
        })
    }
}

/// Converts a datapoint to its wire representation using the registered VSS
/// datatype to pick the matching scalar/array variant.
///
/// The broker stores int8/int16 values as `Int32` and uint8/uint16 values as
/// `Uint32` (and likewise for their array forms), so the datatype can't be
/// inferred from the datapoint's [`broker::DataValue`] alone: a bare
/// `DataValue::Int32` must become `ProtoValueType::Int8` on the wire if the
/// signal is registered as `Int8`, otherwise a client reading the narrower
/// field gets its default instead of the published value.
pub(crate) fn datapoint_to_proto(
    datapoint: broker::Datapoint,
    data_type: Option<&broker::DataType>,
) -> proto::DataPointCurrent {
    proto::DataPointCurrent {
        stored_timestamp: system_time_to_i64(datapoint.ts),
        produced_timestamp: datapoint.source_ts.map(system_time_to_i64),
        // TODO: These should be derived from registered actuation/signal providers in broker.rs
        is_available_sensor: None,
        is_available_actuator: None,
        value: match datapoint.value {
            broker::DataValue::NotAvailable => None,
            value => Some(narrow_value_type(value, data_type)),
        },
    }
}

fn narrow_value_type(
    value: broker::DataValue,
    data_type: Option<&broker::DataType>,
) -> proto::ValueType {
    use broker::DataType as Type;

    let value_type = match (data_type, value) {
        (Some(Type::Int8), broker::DataValue::Int32(v)) => Some(ProtoValueType::Int8(v)),
        (Some(Type::Int16), broker::DataValue::Int32(v)) => Some(ProtoValueType::Int16(v)),
        (Some(Type::Uint8), broker::DataValue::Uint32(v)) => Some(ProtoValueType::Uint8(v)),
        (Some(Type::Uint16), broker::DataValue::Uint32(v)) => Some(ProtoValueType::Uint16(v)),
        (Some(Type::Int8Array), broker::DataValue::Int32Array(v)) => {
            Some(ProtoValueType::Int8Array(proto::Int8Array { values: v }))
        }
        (Some(Type::Int16Array), broker::DataValue::Int32Array(v)) => {
            Some(ProtoValueType::Int16Array(proto::Int16Array { values: v }))
        }
        (Some(Type::Uint8Array), broker::DataValue::Uint32Array(v)) => {
            Some(ProtoValueType::Uint8Array(proto::Uint8Array { values: v }))
        }
        (Some(Type::Uint16Array), broker::DataValue::Uint32Array(v)) => {
            Some(ProtoValueType::Uint16Array(proto::Uint16Array {
                values: v,
            }))
        }
        (_, value) => return proto::ValueType::from(value),
    };
    proto::ValueType { value_type }
}

impl TryFrom<&proto::DataPointCurrent> for broker::DataValue {
    type Error = proto::Error;

    fn try_from(datapoint: &proto::DataPointCurrent) -> Result<Self, Self::Error> {
        match &datapoint.value {
            Some(value) => broker::DataValue::try_from(value.clone()),
            None => Ok(broker::DataValue::NotAvailable),
        }
    }
}

impl From<broker::DataValue> for proto::DataPointTarget {
    fn from(value: broker::DataValue) -> Self {
        proto::DataPointTarget {
            value: match value {
                broker::DataValue::NotAvailable => None,
                value => Some(proto::ValueType::from(value)),
            },
        }
    }
}

impl TryFrom<&proto::DataPointTarget> for broker::DataValue {
    type Error = proto::Error;

    fn try_from(target: &proto::DataPointTarget) -> Result<Self, Self::Error> {
        match target.value.clone() {
            Some(v) => broker::DataValue::try_from(v),
            None => Ok(broker::DataValue::NotAvailable),
        }
    }
}

impl From<broker::EntryUpdates> for proto::DataPackagesCurrent {
    /// Converts without narrowing scalar/array types to their registered VSS
    /// datatype (see [`datapoint_to_proto`]); callers with access to the
    /// broker's metadata should build `DataPackageCurrent`s directly instead.
    fn from(updates: broker::EntryUpdates) -> Self {
        proto::DataPackagesCurrent {
            data: updates
                .updates
                .into_iter()
                .filter_map(|notification| {
                    let path = notification.update.path?;
                    let datapoint = notification.update.datapoint?;
                    Some(proto::DataPackageCurrent {
                        path,
                        dp: vec![datapoint_to_proto(datapoint, None)],
                    })
                })
                .collect(),
        }
    }
}

impl From<&broker::Metadata> for proto::MetadataEntry {
    fn from(metadata: &broker::Metadata) -> Self {
        proto::MetadataEntry {
            path: metadata.path.clone(),
            datatype: proto::DataType::from(metadata.data_type.clone()) as i32,
            r#type: proto::NodeType::from(metadata.entry_type.clone()) as i32,
            description: metadata.description.clone(),
            comment: None,
            deprecated: None,
            pattern: None,
            arraysize: None,
            default: None,
            custom_metadata: None,
            unit: metadata.unit.clone(),
            allowed: transform_allowed(&metadata.allowed),
            min: transform_min(&metadata.min),
            max: transform_max(&metadata.max),
        }
    }
}

/// Convert a metadata entry to broker metadata.
///
/// Returns `Ok(None)` for `NODE_BRANCH` entries: the broker only stores leaf
/// entries, and branches exist implicitly as path prefixes of their leaves.
#[allow(dead_code)]
pub(crate) fn broker_metadata_if_leaf(
    entry: proto::MetadataEntry,
) -> Result<Option<broker::Metadata>, proto::Error> {
    if entry.r#type == proto::NodeType::NodeBranch as i32 {
        return Ok(None);
    }
    broker::Metadata::try_from(entry).map(Some)
}

impl TryFrom<proto::MetadataEntry> for broker::Metadata {
    type Error = proto::Error;

    fn try_from(entry: proto::MetadataEntry) -> Result<Self, Self::Error> {
        let data_type = broker::DataType::try_from(
            proto::DataType::try_from(entry.datatype).map_err(|_| proto::Error {
                number: proto::ErrorCode::ErrorBadRequest.into(),
                reason: proto::ErrorReason::ReasonInvalidData.into(),
                description: Some(format!("Unknown datatype value: {}", entry.datatype)),
            })?,
        )?;

        let entry_type = broker::EntryType::try_from(
            proto::NodeType::try_from(entry.r#type).map_err(|_| proto::Error {
                number: proto::ErrorCode::ErrorBadRequest.into(),
                reason: proto::ErrorReason::ReasonInvalidData.into(),
                description: Some(format!("Unknown node type value: {}", entry.r#type)),
            })?,
        )?;

        let allowed = entry
            .allowed
            .map(|allowed| parse_allowed(allowed.values, &data_type))
            .transpose()?;

        Ok(broker::Metadata {
            id: 0,
            glob_path: entry.path.replace('.', "/"),
            path: entry.path,
            data_type,
            entry_type,
            change_type: broker::ChangeType::OnChange,
            description: entry.description,
            unit: entry.unit,
            min: entry.min.map(broker::DataValue::Int32),
            max: entry.max.map(broker::DataValue::Int32),
            allowed,
        })
    }
}

/// Parse VISS allowed values (always strings on the wire) into the array type
/// the broker expects for `data_type`, as checked by `validate_allowed_type`.
/// Mirrors the mapping used when loading allowed values from VSS JSON.
fn parse_allowed(
    values: Vec<String>,
    data_type: &broker::DataType,
) -> Result<broker::DataValue, proto::Error> {
    use broker::DataType as Type;

    Ok(match data_type {
        Type::String | Type::StringArray => broker::DataValue::StringArray(values),
        Type::Bool | Type::BoolArray => {
            broker::DataValue::BoolArray(parse_all::<bool>(&values, data_type)?)
        }
        Type::Int8 | Type::Int8Array => broker::DataValue::Int32Array(
            parse_all::<i8>(&values, data_type)?
                .into_iter()
                .map(i32::from)
                .collect(),
        ),
        Type::Int16 | Type::Int16Array => broker::DataValue::Int32Array(
            parse_all::<i16>(&values, data_type)?
                .into_iter()
                .map(i32::from)
                .collect(),
        ),
        Type::Int32 | Type::Int32Array => {
            broker::DataValue::Int32Array(parse_all::<i32>(&values, data_type)?)
        }
        Type::Int64 | Type::Int64Array => {
            broker::DataValue::Int64Array(parse_all::<i64>(&values, data_type)?)
        }
        Type::Uint8 | Type::Uint8Array => broker::DataValue::Uint32Array(
            parse_all::<u8>(&values, data_type)?
                .into_iter()
                .map(u32::from)
                .collect(),
        ),
        Type::Uint16 | Type::Uint16Array => broker::DataValue::Uint32Array(
            parse_all::<u16>(&values, data_type)?
                .into_iter()
                .map(u32::from)
                .collect(),
        ),
        Type::Uint32 | Type::Uint32Array => {
            broker::DataValue::Uint32Array(parse_all::<u32>(&values, data_type)?)
        }
        Type::Uint64 | Type::Uint64Array => {
            broker::DataValue::Uint64Array(parse_all::<u64>(&values, data_type)?)
        }
        Type::Float | Type::FloatArray => {
            broker::DataValue::FloatArray(parse_all::<f32>(&values, data_type)?)
        }
        Type::Double | Type::DoubleArray => {
            broker::DataValue::DoubleArray(parse_all::<f64>(&values, data_type)?)
        }
    })
}

fn parse_all<T: FromStr>(
    values: &[String],
    data_type: &broker::DataType,
) -> Result<Vec<T>, proto::Error> {
    values
        .iter()
        .map(|value| {
            value.parse::<T>().map_err(|_| proto::Error {
                number: proto::ErrorCode::ErrorBadRequest.into(),
                reason: proto::ErrorReason::ReasonInvalidData.into(),
                description: Some(format!("Invalid allowed value for {data_type:?}: {value}")),
            })
        })
        .collect()
}

fn transform_allowed(value: &Option<broker::DataValue>) -> Option<StringArray> {
    match value {
        Some(DataValue::StringArray(v)) => Some(StringArray { values: v.clone() }),
        Some(DataValue::Int32Array(v)) => Some(StringArray {
            values: v.iter().map(|x| x.to_string()).collect(),
        }),
        Some(DataValue::Int64Array(v)) => Some(StringArray {
            values: v.iter().map(|x| x.to_string()).collect(),
        }),
        Some(DataValue::Uint32Array(v)) => Some(StringArray {
            values: v.iter().map(|x| x.to_string()).collect(),
        }),
        Some(DataValue::Uint64Array(v)) => Some(StringArray {
            values: v.iter().map(|x| x.to_string()).collect(),
        }),
        Some(DataValue::FloatArray(v)) => Some(StringArray {
            values: v.iter().map(|x| x.to_string()).collect(),
        }),
        Some(DataValue::DoubleArray(v)) => Some(StringArray {
            values: v.iter().map(|x| x.to_string()).collect(),
        }),
        Some(DataValue::BoolArray(v)) => Some(StringArray {
            values: v.iter().map(|x| x.to_string()).collect(),
        }),
        Some(_) => {
            debug!("Wrong datatype for allowed");
            None
        }
        None => None,
    }
}

fn transform_min(value: &Option<broker::DataValue>) -> Option<i32> {
    transform_bound(value)
}

fn transform_max(value: &Option<broker::DataValue>) -> Option<i32> {
    transform_bound(value)
}

// The wire field is an optional int32: a bound that can't be represented
// exactly is omitted rather than rounded or saturated, since a rounded or
// saturated bound can advertise limits that reject values the broker
// actually accepts (e.g. ceil/floor on a float range can invert min/max).
fn transform_bound(value: &Option<broker::DataValue>) -> Option<i32> {
    let exact_float = |v: f64| -> Option<i32> {
        if v.is_nan() || v.fract() != 0.0 || v < i32::MIN as f64 || v > i32::MAX as f64 {
            debug!("Min/max value cannot be represented exactly as i32, omitting bound");
            return None;
        }
        Some(v as i32)
    };

    match value {
        Some(DataValue::Int32(v)) => Some(*v),
        Some(DataValue::Int64(v)) => i32::try_from(*v).ok(),
        Some(DataValue::Uint32(v)) => i32::try_from(*v).ok(),
        Some(DataValue::Uint64(v)) => i32::try_from(*v).ok(),
        Some(DataValue::Float(v)) => exact_float(*v as f64),
        Some(DataValue::Double(v)) => exact_float(*v),
        Some(_) => {
            debug!("Wrong datatype used for min/max values");
            None
        }
        None => None,
    }
}

impl From<&broker::UpdateError> for proto::Error {
    fn from(update_error: &broker::UpdateError) -> Self {
        use proto::ErrorCode as Code;
        use proto::ErrorReason as Reason;

        match update_error {
            broker::UpdateError::NotFound => proto::Error {
                number: Code::ErrorNotFound.into(),
                reason: Reason::ReasonUnavailableData.into(),
                description: Some("Not Found".into()),
            },
            broker::UpdateError::WrongType => proto::Error {
                number: Code::ErrorBadRequest.into(),
                reason: Reason::ReasonInvalidData.into(),
                description: Some("Wrong Type".to_string()),
            },
            broker::UpdateError::OutOfBoundsAllowed => proto::Error {
                number: Code::ErrorBadRequest.into(),
                reason: Reason::ReasonInvalidData.into(),
                description: Some("Out of Bounds Allowed".to_string()),
            },
            broker::UpdateError::OutOfBoundsMinMax => proto::Error {
                number: Code::ErrorBadRequest.into(),
                reason: Reason::ReasonInvalidData.into(),
                description: Some("Out of Bounds MinMax".to_string()),
            },
            broker::UpdateError::OutOfBoundsType => proto::Error {
                number: Code::ErrorBadRequest.into(),
                reason: Reason::ReasonInvalidData.into(),
                description: Some("Out of Bounds Type".to_string()),
            },
            broker::UpdateError::UnsupportedType => proto::Error {
                number: Code::ErrorBadRequest.into(),
                reason: Reason::ReasonInvalidData.into(),
                description: Some("Unsupported Type".to_string()),
            },
            broker::UpdateError::PermissionDenied => proto::Error {
                number: Code::ErrorForbidden.into(),
                reason: Reason::ReasonForbiddenRequest.into(),
                description: Some("Permission Denied".to_string()),
            },
            broker::UpdateError::PermissionExpired => proto::Error {
                number: Code::ErrorUnauthorized.into(),
                reason: Reason::ReasonInvalidToken.into(),
                description: Some("Permission Expired".to_string()),
            },
        }
    }
}

impl From<&broker::ReadError> for proto::Error {
    fn from(read_error: &broker::ReadError) -> Self {
        use proto::ErrorCode as Code;
        use proto::ErrorReason as Reason;

        match read_error {
            broker::ReadError::NotFound => proto::Error {
                number: Code::ErrorNotFound.into(),
                reason: Reason::ReasonUnavailableData.into(),
                description: Some("Not Found".to_string()),
            },
            broker::ReadError::PermissionDenied => proto::Error {
                number: Code::ErrorForbidden.into(),
                reason: Reason::ReasonForbiddenRequest.into(),
                description: Some("Permission Denied".to_string()),
            },
            broker::ReadError::PermissionExpired => proto::Error {
                number: Code::ErrorUnauthorized.into(),
                reason: Reason::ReasonInvalidToken.into(),
                description: Some("Permission Expired".to_string()),
            },
        }
    }
}

impl From<&broker::SubscriptionError> for proto::Error {
    fn from(subscription_error: &broker::SubscriptionError) -> Self {
        use proto::ErrorCode as Code;
        use proto::ErrorReason as Reason;

        match subscription_error {
            broker::SubscriptionError::NotFound => proto::Error {
                number: Code::ErrorNotFound.into(),
                reason: Reason::ReasonUnavailableData.into(),
                description: Some("Not Found".into()),
            },
            broker::SubscriptionError::InvalidInput => proto::Error {
                number: Code::ErrorBadRequest.into(),
                reason: Reason::ReasonInvalidData.into(),
                description: Some("Invalid Input".into()),
            },
            broker::SubscriptionError::InvalidBufferSize => proto::Error {
                number: Code::ErrorBadRequest.into(),
                reason: Reason::ReasonInvalidData.into(),
                description: Some("Invalid Buffer Size".into()),
            },
            broker::SubscriptionError::InternalError => proto::Error {
                number: Code::ErrorInternalServerError.into(),
                reason: Reason::ReasonInternalServerError.into(),
                description: Some("Internal Error".into()),
            },
            broker::SubscriptionError::PermissionDenied => proto::Error {
                number: Code::ErrorForbidden.into(),
                reason: Reason::ReasonForbiddenRequest.into(),
                description: Some("Permission denied for some entries".into()),
            },
            broker::SubscriptionError::PermissionExpired => proto::Error {
                number: Code::ErrorUnauthorized.into(),
                reason: Reason::ReasonInvalidToken.into(),
                description: Some("Permission expired".into()),
            },
        }
    }
}

impl From<PathTooLong> for proto::Error {
    fn from(error: PathTooLong) -> Self {
        proto::Error {
            number: proto::ErrorCode::ErrorBadRequest.into(),
            reason: proto::ErrorReason::ReasonInvalidData.into(),
            description: Some(error.to_string()),
        }
    }
}

impl From<&broker::ActuationError> for proto::Error {
    fn from(actuation_error: &broker::ActuationError) -> Self {
        use proto::ErrorCode as Code;
        use proto::ErrorReason as Reason;

        match actuation_error {
            broker::ActuationError::NotFound => proto::Error {
                number: Code::ErrorNotFound.into(),
                reason: Reason::ReasonUnavailableData.into(),
                description: Some("Not Found".into()),
            },
            broker::ActuationError::WrongType => proto::Error {
                number: Code::ErrorBadRequest.into(),
                reason: Reason::ReasonInvalidData.into(),
                description: Some("Wrong Type".into()),
            },
            broker::ActuationError::OutOfBounds => proto::Error {
                number: Code::ErrorBadRequest.into(),
                reason: Reason::ReasonInvalidData.into(),
                description: Some("Out of Bounds".into()),
            },
            broker::ActuationError::UnsupportedType => proto::Error {
                number: Code::ErrorBadRequest.into(),
                reason: Reason::ReasonInvalidData.into(),
                description: Some("Unsupported Type".into()),
            },
            broker::ActuationError::PermissionDenied => proto::Error {
                number: Code::ErrorForbidden.into(),
                reason: Reason::ReasonForbiddenRequest.into(),
                description: Some("Permission Denied".into()),
            },
            broker::ActuationError::PermissionExpired => proto::Error {
                number: Code::ErrorUnauthorized.into(),
                reason: Reason::ReasonInvalidToken.into(),
                description: Some("Permission Expired".into()),
            },
            broker::ActuationError::ProviderNotAvailable => proto::Error {
                number: Code::ErrorServiceUnavailable.into(),
                reason: Reason::ReasonServiceUnavailable.into(),
                description: Some("Provider Not Available".into()),
            },
            broker::ActuationError::ProviderAlreadyExists => proto::Error {
                number: Code::ErrorInternalServerError.into(),
                reason: Reason::ReasonInternalServerError.into(),
                description: Some("Provider Already Exists".into()),
            },
            broker::ActuationError::TransmissionFailure => proto::Error {
                number: Code::ErrorBadGateway.into(),
                reason: Reason::ReasonBadGateway.into(),
                description: Some("Transmission Failure".into()),
            },
        }
    }
}

impl From<broker::DataType> for proto::DataType {
    fn from(from: broker::DataType) -> Self {
        match from {
            broker::DataType::String => proto::DataType::DatatypeString,
            broker::DataType::Bool => proto::DataType::DatatypeBool,
            broker::DataType::Int8 => proto::DataType::DatatypeInt8,
            broker::DataType::Int16 => proto::DataType::DatatypeInt16,
            broker::DataType::Int32 => proto::DataType::DatatypeInt32,
            broker::DataType::Int64 => proto::DataType::DatatypeInt64,
            broker::DataType::Uint8 => proto::DataType::DatatypeUint8,
            broker::DataType::Uint16 => proto::DataType::DatatypeUint16,
            broker::DataType::Uint32 => proto::DataType::DatatypeUint32,
            broker::DataType::Uint64 => proto::DataType::DatatypeUint64,
            broker::DataType::Float => proto::DataType::DatatypeFloat,
            broker::DataType::Double => proto::DataType::DatatypeDouble,
            broker::DataType::StringArray => proto::DataType::DatatypeArrayString,
            broker::DataType::BoolArray => proto::DataType::DatatypeArrayBool,
            broker::DataType::Int8Array => proto::DataType::DatatypeArrayInt8,
            broker::DataType::Int16Array => proto::DataType::DatatypeArrayInt16,
            broker::DataType::Int32Array => proto::DataType::DatatypeArrayInt32,
            broker::DataType::Int64Array => proto::DataType::DatatypeArrayInt64,
            broker::DataType::Uint8Array => proto::DataType::DatatypeArrayUint8,
            broker::DataType::Uint16Array => proto::DataType::DatatypeArrayUint16,
            broker::DataType::Uint32Array => proto::DataType::DatatypeArrayUint32,
            broker::DataType::Uint64Array => proto::DataType::DatatypeArrayUint64,
            broker::DataType::FloatArray => proto::DataType::DatatypeArrayFloat,
            broker::DataType::DoubleArray => proto::DataType::DatatypeArrayDouble,
        }
    }
}

impl TryFrom<proto::DataType> for broker::DataType {
    type Error = proto::Error;

    /// `DATATYPE_STRUCT` and `DATATYPE_NONE` have no broker equivalent. They are
    /// rejected rather than substituted: silently coercing them to `String`
    /// would register a signal with the wrong type on the `Define` path.
    fn try_from(dt: proto::DataType) -> Result<Self, Self::Error> {
        Ok(match dt {
            proto::DataType::DatatypeString => broker::DataType::String,
            proto::DataType::DatatypeBool => broker::DataType::Bool,
            proto::DataType::DatatypeInt8 => broker::DataType::Int8,
            proto::DataType::DatatypeInt16 => broker::DataType::Int16,
            proto::DataType::DatatypeInt32 => broker::DataType::Int32,
            proto::DataType::DatatypeInt64 => broker::DataType::Int64,
            proto::DataType::DatatypeUint8 => broker::DataType::Uint8,
            proto::DataType::DatatypeUint16 => broker::DataType::Uint16,
            proto::DataType::DatatypeUint32 => broker::DataType::Uint32,
            proto::DataType::DatatypeUint64 => broker::DataType::Uint64,
            proto::DataType::DatatypeFloat => broker::DataType::Float,
            proto::DataType::DatatypeDouble => broker::DataType::Double,
            proto::DataType::DatatypeArrayString => broker::DataType::StringArray,
            proto::DataType::DatatypeArrayBool => broker::DataType::BoolArray,
            proto::DataType::DatatypeArrayInt8 => broker::DataType::Int8Array,
            proto::DataType::DatatypeArrayInt16 => broker::DataType::Int16Array,
            proto::DataType::DatatypeArrayInt32 => broker::DataType::Int32Array,
            proto::DataType::DatatypeArrayInt64 => broker::DataType::Int64Array,
            proto::DataType::DatatypeArrayUint8 => broker::DataType::Uint8Array,
            proto::DataType::DatatypeArrayUint16 => broker::DataType::Uint16Array,
            proto::DataType::DatatypeArrayUint32 => broker::DataType::Uint32Array,
            proto::DataType::DatatypeArrayUint64 => broker::DataType::Uint64Array,
            proto::DataType::DatatypeArrayFloat => broker::DataType::FloatArray,
            proto::DataType::DatatypeArrayDouble => broker::DataType::DoubleArray,
            proto::DataType::DatatypeStruct | proto::DataType::DatatypeNone => {
                return Err(proto::Error {
                    number: proto::ErrorCode::ErrorBadRequest.into(),
                    reason: proto::ErrorReason::ReasonInvalidData.into(),
                    description: Some(format!("Unsupported datatype: {}", dt.as_str_name())),
                })
            }
        })
    }
}

impl From<broker::EntryType> for proto::NodeType {
    fn from(from: broker::EntryType) -> Self {
        match from {
            broker::EntryType::Sensor => proto::NodeType::NodeSensor,
            broker::EntryType::Attribute => proto::NodeType::NodeAttribute,
            broker::EntryType::Actuator => proto::NodeType::NodeActuator,
        }
    }
}

impl TryFrom<proto::NodeType> for broker::EntryType {
    type Error = proto::Error;

    /// `NODE_BRANCH` and `NODE_UNKNOWN` have no broker equivalent: mapping a
    /// branch to `Attribute` would create a bogus leaf at a branch path.
    /// Branches are skipped earlier by [`broker_metadata_if_leaf`].
    fn try_from(nt: proto::NodeType) -> Result<Self, Self::Error> {
        Ok(match nt {
            proto::NodeType::NodeSensor => broker::EntryType::Sensor,
            proto::NodeType::NodeActuator => broker::EntryType::Actuator,
            proto::NodeType::NodeAttribute => broker::EntryType::Attribute,
            proto::NodeType::NodeBranch | proto::NodeType::NodeUnknown => {
                return Err(proto::Error {
                    number: proto::ErrorCode::ErrorBadRequest.into(),
                    reason: proto::ErrorReason::ReasonInvalidData.into(),
                    description: Some(format!("Unsupported node type: {}", nt.as_str_name())),
                })
            }
        })
    }
}

impl TryFrom<proto::ValueType> for broker::DataValue {
    type Error = proto::Error;

    fn try_from(value: proto::ValueType) -> Result<Self, Self::Error> {
        Ok(match &value.value_type {
            Some(ProtoValueType::String(value)) => broker::DataValue::String(value.to_owned()),
            Some(ProtoValueType::Bool(value)) => broker::DataValue::Bool(*value),
            Some(ProtoValueType::Int8(value)) => broker::DataValue::Int32(*value),
            Some(ProtoValueType::Int16(value)) => broker::DataValue::Int32(*value),
            Some(ProtoValueType::Int32(value)) => broker::DataValue::Int32(*value),
            Some(ProtoValueType::Int64(value)) => broker::DataValue::Int64(*value),
            Some(ProtoValueType::Uint8(value)) => broker::DataValue::Uint32(*value),
            Some(ProtoValueType::Uint16(value)) => broker::DataValue::Uint32(*value),
            Some(ProtoValueType::Uint32(value)) => broker::DataValue::Uint32(*value),
            Some(ProtoValueType::Uint64(value)) => broker::DataValue::Uint64(*value),
            Some(ProtoValueType::Float(value)) => broker::DataValue::Float(*value),
            Some(ProtoValueType::Double(value)) => broker::DataValue::Double(*value),
            Some(ProtoValueType::StringArray(array)) => {
                broker::DataValue::StringArray(array.values.clone())
            }
            Some(ProtoValueType::BoolArray(array)) => {
                broker::DataValue::BoolArray(array.values.clone())
            }
            Some(ProtoValueType::Int8Array(array)) => {
                broker::DataValue::Int32Array(array.values.clone())
            }
            Some(ProtoValueType::Int16Array(array)) => {
                broker::DataValue::Int32Array(array.values.clone())
            }
            Some(ProtoValueType::Int32Array(array)) => {
                broker::DataValue::Int32Array(array.values.clone())
            }
            Some(ProtoValueType::Int64Array(array)) => {
                broker::DataValue::Int64Array(array.values.clone())
            }
            Some(ProtoValueType::Uint8Array(array)) => {
                broker::DataValue::Uint32Array(array.values.clone())
            }
            Some(ProtoValueType::Uint16Array(array)) => {
                broker::DataValue::Uint32Array(array.values.clone())
            }
            Some(ProtoValueType::Uint32Array(array)) => {
                broker::DataValue::Uint32Array(array.values.clone())
            }
            Some(ProtoValueType::Uint64Array(array)) => {
                broker::DataValue::Uint64Array(array.values.clone())
            }
            Some(ProtoValueType::FloatArray(array)) => {
                broker::DataValue::FloatArray(array.values.clone())
            }
            Some(ProtoValueType::DoubleArray(array)) => {
                broker::DataValue::DoubleArray(array.values.clone())
            }
            Some(ProtoValueType::ValueObject(_)) => {
                return Err(proto::Error {
                    number: proto::ErrorCode::ErrorBadRequest.into(),
                    reason: proto::ErrorReason::ReasonInvalidData.into(),
                    description: Some("Struct values are not supported".to_owned()),
                })
            }
            None => broker::DataValue::NotAvailable,
        })
    }
}

impl From<broker::DataValue> for proto::ValueType {
    fn from(value: broker::DataValue) -> Self {
        let value_type = match value {
            broker::DataValue::String(value) => Some(ProtoValueType::String(value)),
            broker::DataValue::Bool(value) => Some(ProtoValueType::Bool(value)),
            broker::DataValue::Int32(value) => Some(ProtoValueType::Int32(value)),
            broker::DataValue::Int64(value) => Some(ProtoValueType::Int64(value)),
            broker::DataValue::Uint32(value) => Some(ProtoValueType::Uint32(value)),
            broker::DataValue::Uint64(value) => Some(ProtoValueType::Uint64(value)),
            broker::DataValue::Float(value) => Some(ProtoValueType::Float(value)),
            broker::DataValue::Double(value) => Some(ProtoValueType::Double(value)),
            broker::DataValue::StringArray(values) => {
                Some(ProtoValueType::StringArray(StringArray { values }))
            }
            broker::DataValue::BoolArray(values) => {
                Some(ProtoValueType::BoolArray(BoolArray { values }))
            }
            broker::DataValue::Int32Array(values) => {
                Some(ProtoValueType::Int32Array(Int32Array { values }))
            }
            broker::DataValue::Int64Array(values) => {
                Some(ProtoValueType::Int64Array(Int64Array { values }))
            }
            broker::DataValue::Uint32Array(values) => {
                Some(ProtoValueType::Uint32Array(Uint32Array { values }))
            }
            broker::DataValue::Uint64Array(values) => {
                Some(ProtoValueType::Uint64Array(Uint64Array { values }))
            }
            broker::DataValue::FloatArray(values) => {
                Some(ProtoValueType::FloatArray(FloatArray { values }))
            }
            broker::DataValue::DoubleArray(values) => {
                Some(ProtoValueType::DoubleArray(DoubleArray { values }))
            }
            broker::DataValue::NotAvailable => None,
        };

        proto::ValueType { value_type }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    mod timestamps {
        use super::*;
        use std::time::Duration;

        #[test]
        fn system_time_to_millis() {
            assert_eq!(system_time_to_i64(UNIX_EPOCH), 0);
            assert_eq!(
                system_time_to_i64(UNIX_EPOCH + Duration::from_millis(1500)),
                1500
            );
            assert_eq!(
                system_time_to_i64(UNIX_EPOCH - Duration::from_millis(1500)),
                -1500
            );
        }

        #[test]
        fn millis_to_system_time() {
            for millis in [0, 1500, -1500] {
                assert_eq!(system_time_to_i64(i64_to_system_time(millis)), millis);
            }
            // Out of chrono's range falls back to the epoch.
            assert_eq!(i64_to_system_time(i64::MAX), UNIX_EPOCH);
        }
    }

    mod datapoints {
        use super::*;
        use std::collections::HashSet;
        use std::time::Duration;

        #[test]
        fn current_to_broker() {
            let current = proto::DataPointCurrent {
                stored_timestamp: 1000,
                produced_timestamp: Some(900),
                value: Some(proto::ValueType::from(DataValue::Int32(7))),
                ..Default::default()
            };
            let before = SystemTime::now();
            let datapoint = broker::Datapoint::try_from(&current).unwrap();
            assert!(datapoint.ts >= before && datapoint.ts <= SystemTime::now());
            assert_eq!(
                datapoint.source_ts,
                Some(UNIX_EPOCH + Duration::from_millis(900))
            );
            assert_eq!(datapoint.value, DataValue::Int32(7));

            let empty = proto::DataPointCurrent::default();
            let datapoint = broker::Datapoint::try_from(&empty).unwrap();
            assert_eq!(datapoint.source_ts, None);
            assert_eq!(datapoint.value, DataValue::NotAvailable);
        }

        #[test]
        fn broker_to_current() {
            let datapoint = broker::Datapoint {
                ts: UNIX_EPOCH + Duration::from_millis(1000),
                source_ts: Some(UNIX_EPOCH + Duration::from_millis(900)),
                value: DataValue::Bool(true),
            };
            let current = datapoint_to_proto(datapoint.clone(), None);
            assert_eq!(current.stored_timestamp, 1000);
            assert_eq!(current.produced_timestamp, Some(900));
            assert_eq!(current.is_available_sensor, None);
            assert_eq!(current.is_available_actuator, None);
            let round_trip = broker::Datapoint::try_from(&current).unwrap();
            assert_eq!(round_trip.source_ts, datapoint.source_ts);
            assert_eq!(round_trip.value, datapoint.value);

            let not_available = datapoint_to_proto(
                broker::Datapoint {
                    ts: UNIX_EPOCH,
                    source_ts: None,
                    value: DataValue::NotAvailable,
                },
                None,
            );
            assert_eq!(not_available.value, None);
            assert_eq!(not_available.produced_timestamp, None);
        }

        #[test]
        fn target_round_trip() {
            let target = proto::DataPointTarget::from(DataValue::Double(1.5));
            assert!(target.value.is_some());
            assert_eq!(DataValue::try_from(&target), Ok(DataValue::Double(1.5)));

            let empty = proto::DataPointTarget::from(DataValue::NotAvailable);
            assert_eq!(empty.value, None);
            assert_eq!(DataValue::try_from(&empty), Ok(DataValue::NotAvailable));
        }

        #[test]
        fn updates_without_path_or_datapoint_are_dropped() {
            let datapoint = broker::Datapoint {
                ts: UNIX_EPOCH,
                source_ts: None,
                value: DataValue::Uint32(3),
            };
            let notification = |path: Option<&str>, datapoint: Option<broker::Datapoint>| {
                broker::ChangeNotification {
                    id: 1,
                    update: broker::EntryUpdate {
                        path: path.map(str::to_owned),
                        datapoint,
                        ..Default::default()
                    },
                    fields: HashSet::new(),
                }
            };
            let updates = broker::EntryUpdates {
                updates: vec![
                    notification(Some("Vehicle.A"), Some(datapoint.clone())),
                    notification(None, Some(datapoint.clone())),
                    notification(Some("Vehicle.B"), None),
                ],
            };

            let packages = proto::DataPackagesCurrent::from(updates);

            assert_eq!(packages.data.len(), 1);
            assert_eq!(packages.data[0].path, "Vehicle.A");
            assert_eq!(
                packages.data[0].dp,
                vec![datapoint_to_proto(datapoint, None)]
            );
        }
    }

    mod metadata_to_proto {
        use super::*;

        pub(super) fn metadata(
            min: Option<DataValue>,
            max: Option<DataValue>,
            allowed: Option<DataValue>,
        ) -> broker::Metadata {
            broker::Metadata {
                id: 1,
                path: "Vehicle.Speed".to_owned(),
                glob_path: "Vehicle/Speed".to_owned(),
                data_type: broker::DataType::Float,
                entry_type: broker::EntryType::Sensor,
                change_type: broker::ChangeType::Continuous,
                description: "Speed".to_owned(),
                min,
                max,
                allowed,
                unit: Some("km/h".to_owned()),
            }
        }

        #[test]
        fn maps_all_fields() {
            let entry = proto::MetadataEntry::from(&metadata(None, None, None));
            assert_eq!(
                entry,
                proto::MetadataEntry {
                    path: "Vehicle.Speed".to_owned(),
                    datatype: proto::DataType::DatatypeFloat as i32,
                    r#type: proto::NodeType::NodeSensor as i32,
                    description: "Speed".to_owned(),
                    unit: Some("km/h".to_owned()),
                    ..Default::default()
                }
            );
        }

        #[test]
        fn allowed_values_are_stringified() {
            let strings = |values: &[&str]| {
                Some(StringArray {
                    values: values.iter().map(|v| v.to_string()).collect(),
                })
            };
            let cases = [
                (
                    Some(DataValue::StringArray(vec!["a".to_owned()])),
                    strings(&["a"]),
                ),
                (
                    Some(DataValue::Int32Array(vec![-1, 2])),
                    strings(&["-1", "2"]),
                ),
                (Some(DataValue::Int64Array(vec![-3])), strings(&["-3"])),
                (Some(DataValue::Uint32Array(vec![4])), strings(&["4"])),
                (Some(DataValue::Uint64Array(vec![5])), strings(&["5"])),
                (Some(DataValue::FloatArray(vec![1.5])), strings(&["1.5"])),
                (Some(DataValue::DoubleArray(vec![2.5])), strings(&["2.5"])),
                (
                    Some(DataValue::BoolArray(vec![true, false])),
                    strings(&["true", "false"]),
                ),
                (Some(DataValue::Int32(1)), None),
                (None, None),
            ];
            for (allowed, expected) in cases {
                let entry = proto::MetadataEntry::from(&metadata(None, None, allowed.clone()));
                assert_eq!(entry.allowed, expected, "allowed: {allowed:?}");
            }
        }

        /// Converts `value` as both min and max and returns `(min, max)`.
        fn bounds(value: DataValue) -> (Option<i32>, Option<i32>) {
            let entry =
                proto::MetadataEntry::from(&metadata(Some(value.clone()), Some(value), None));
            (entry.min, entry.max)
        }

        #[test]
        fn integer_bounds_out_of_i32_range_are_omitted() {
            let cases = [
                (DataValue::Int32(-5), Some(-5)),
                (DataValue::Int64(-5), Some(-5)),
                (DataValue::Int64(i64::MAX), None),
                (DataValue::Int64(i64::MIN), None),
                (DataValue::Uint32(5), Some(5)),
                (DataValue::Uint32(u32::MAX), None),
                (DataValue::Uint64(5), Some(5)),
                (DataValue::Uint64(u64::MAX), None),
                (DataValue::String("5".to_owned()), None),
            ];
            for (value, expected) in cases {
                assert_eq!(bounds(value.clone()), (expected, expected), "{value:?}");
            }
        }

        #[test]
        fn non_integer_float_bounds_are_omitted() {
            let cases = [
                (DataValue::Float(0.4), None, None),
                (DataValue::Float(-0.4), None, None),
                (DataValue::Double(0.6), None, None),
                (DataValue::Double(-0.6), None, None),
                (DataValue::Double(3.0), Some(3), Some(3)),
            ];
            for (value, min, max) in cases {
                assert_eq!(bounds(value.clone()), (min, max), "{value:?}");
            }
        }

        #[test]
        fn float_bounds_out_of_i32_range_are_omitted() {
            let cases = [
                DataValue::Float(1e20),
                DataValue::Float(-1e20),
                DataValue::Double(1e20),
                DataValue::Double(-1e20),
            ];
            for value in cases {
                assert_eq!(bounds(value.clone()), (None, None), "{value:?}");
            }
        }

        #[test]
        fn nan_bounds_are_dropped() {
            assert_eq!(bounds(DataValue::Float(f32::NAN)), (None, None));
            assert_eq!(bounds(DataValue::Double(f64::NAN)), (None, None));
        }
    }

    mod metadata_from_proto {
        use super::*;

        fn entry(
            path: &str,
            node_type: proto::NodeType,
            datatype: proto::DataType,
        ) -> proto::MetadataEntry {
            proto::MetadataEntry {
                path: path.to_owned(),
                r#type: node_type as i32,
                datatype: datatype as i32,
                ..Default::default()
            }
        }

        #[test]
        fn branch_entry_is_skipped() {
            let result = broker_metadata_if_leaf(entry(
                "Vehicle.Cabin",
                proto::NodeType::NodeBranch,
                proto::DataType::DatatypeNone,
            ))
            .unwrap();
            assert!(result.is_none());
        }

        #[test]
        fn leaf_entry_is_converted() {
            let metadata = broker_metadata_if_leaf(entry(
                "Vehicle.Speed",
                proto::NodeType::NodeSensor,
                proto::DataType::DatatypeFloat,
            ))
            .unwrap()
            .unwrap();

            assert_eq!(metadata.path, "Vehicle.Speed");
            assert_eq!(metadata.entry_type, broker::EntryType::Sensor);
            assert_eq!(metadata.data_type, broker::DataType::Float);
        }

        #[test]
        fn maps_all_fields() {
            let mut leaf = entry(
                "Vehicle.Speed",
                proto::NodeType::NodeActuator,
                proto::DataType::DatatypeInt32,
            );
            leaf.description = "Speed".to_owned();
            leaf.unit = Some("km/h".to_owned());
            leaf.min = Some(-10);
            leaf.max = Some(250);
            leaf.allowed = Some(StringArray {
                values: vec!["1".to_owned(), "2".to_owned()],
            });

            let metadata = broker::Metadata::try_from(leaf).unwrap();

            assert_eq!(metadata.id, 0);
            assert_eq!(metadata.path, "Vehicle.Speed");
            assert_eq!(metadata.glob_path, "Vehicle/Speed");
            assert_eq!(metadata.data_type, broker::DataType::Int32);
            assert_eq!(metadata.entry_type, broker::EntryType::Actuator);
            assert!(matches!(metadata.change_type, broker::ChangeType::OnChange));
            assert_eq!(metadata.description, "Speed");
            assert_eq!(metadata.unit.as_deref(), Some("km/h"));
            assert_eq!(metadata.min, Some(DataValue::Int32(-10)));
            assert_eq!(metadata.max, Some(DataValue::Int32(250)));
            assert_eq!(metadata.allowed, Some(DataValue::Int32Array(vec![1, 2])));
        }

        fn with_allowed(datatype: proto::DataType, values: &[&str]) -> proto::MetadataEntry {
            let mut leaf = entry("Vehicle.X", proto::NodeType::NodeSensor, datatype);
            leaf.allowed = Some(StringArray {
                values: values.iter().map(|v| v.to_string()).collect(),
            });
            leaf
        }

        #[test]
        fn allowed_values_are_parsed_for_datatype() {
            use proto::DataType as Type;

            let cases = [
                (
                    Type::DatatypeString,
                    DataValue::StringArray(vec!["a".to_owned()]),
                ),
                (
                    Type::DatatypeArrayString,
                    DataValue::StringArray(vec!["a".to_owned()]),
                ),
                (Type::DatatypeBool, DataValue::BoolArray(vec![true])),
                (Type::DatatypeInt8, DataValue::Int32Array(vec![-1])),
                (Type::DatatypeInt16, DataValue::Int32Array(vec![-1])),
                (Type::DatatypeInt32, DataValue::Int32Array(vec![-1])),
                (Type::DatatypeArrayInt32, DataValue::Int32Array(vec![-1])),
                (Type::DatatypeInt64, DataValue::Int64Array(vec![-1])),
                (Type::DatatypeUint8, DataValue::Uint32Array(vec![1])),
                (Type::DatatypeUint16, DataValue::Uint32Array(vec![1])),
                (Type::DatatypeUint32, DataValue::Uint32Array(vec![1])),
                (Type::DatatypeUint64, DataValue::Uint64Array(vec![1])),
                (Type::DatatypeFloat, DataValue::FloatArray(vec![1.5])),
                (Type::DatatypeDouble, DataValue::DoubleArray(vec![1.5])),
            ];
            for (datatype, expected) in cases {
                let value = match datatype {
                    Type::DatatypeString | Type::DatatypeArrayString => "a",
                    Type::DatatypeBool => "true",
                    Type::DatatypeFloat | Type::DatatypeDouble => "1.5",
                    Type::DatatypeUint8
                    | Type::DatatypeUint16
                    | Type::DatatypeUint32
                    | Type::DatatypeUint64 => "1",
                    _ => "-1",
                };
                let metadata =
                    broker::Metadata::try_from(with_allowed(datatype, &[value])).unwrap();
                assert_eq!(metadata.allowed, Some(expected), "{datatype:?}");
            }
        }

        #[test]
        fn invalid_allowed_value_is_an_error() {
            let cases = [
                (proto::DataType::DatatypeBool, "yes"),
                (proto::DataType::DatatypeInt8, "200"),
                (proto::DataType::DatatypeInt16, "40000"),
                (proto::DataType::DatatypeInt32, "abc"),
                (proto::DataType::DatatypeInt64, "1.5"),
                (proto::DataType::DatatypeUint8, "300"),
                (proto::DataType::DatatypeUint16, "70000"),
                (proto::DataType::DatatypeUint32, "-1"),
                (proto::DataType::DatatypeUint64, "-1"),
                (proto::DataType::DatatypeFloat, "abc"),
                (proto::DataType::DatatypeDouble, "abc"),
            ];
            for (datatype, value) in cases {
                let error =
                    broker::Metadata::try_from(with_allowed(datatype, &[value])).unwrap_err();
                assert_eq!(
                    error.number,
                    i32::from(proto::ErrorCode::ErrorBadRequest),
                    "{datatype:?}: {value}"
                );
                assert!(error.description.unwrap().contains(value));
            }
        }

        #[test]
        fn allowed_values_round_trip() {
            let cases = [
                (
                    broker::DataType::String,
                    DataValue::StringArray(vec!["a".to_owned(), "b".to_owned()]),
                ),
                (
                    broker::DataType::Bool,
                    DataValue::BoolArray(vec![true, false]),
                ),
                (broker::DataType::Int32, DataValue::Int32Array(vec![-1, 2])),
                (
                    broker::DataType::Uint64,
                    DataValue::Uint64Array(vec![u64::MAX]),
                ),
                (
                    broker::DataType::Float,
                    DataValue::FloatArray(vec![0.1, 2.5]),
                ),
                (
                    broker::DataType::Double,
                    DataValue::DoubleArray(vec![0.1, 2.5]),
                ),
            ];
            for (data_type, allowed) in cases {
                let original = broker::Metadata {
                    data_type,
                    ..super::metadata_to_proto::metadata(None, None, Some(allowed.clone()))
                };
                let entry = proto::MetadataEntry::from(&original);
                let metadata = broker::Metadata::try_from(entry).unwrap();
                assert_eq!(metadata.allowed, Some(allowed));
            }
        }

        #[test]
        fn unknown_node_type_is_an_error() {
            let result = broker_metadata_if_leaf(entry(
                "Vehicle.X",
                proto::NodeType::NodeUnknown,
                proto::DataType::DatatypeFloat,
            ));
            assert!(result.is_err());

            let mut invalid = entry(
                "Vehicle.X",
                proto::NodeType::NodeSensor,
                proto::DataType::DatatypeFloat,
            );
            invalid.r#type = 999;
            assert!(broker_metadata_if_leaf(invalid).is_err());
        }

        #[test]
        fn unknown_datatype_value_is_an_error() {
            let mut invalid = entry(
                "Vehicle.X",
                proto::NodeType::NodeSensor,
                proto::DataType::DatatypeFloat,
            );
            invalid.datatype = 999;
            assert!(broker::Metadata::try_from(invalid).is_err());
        }

        #[test]
        fn leaf_without_datatype_is_an_error() {
            let result = broker_metadata_if_leaf(entry(
                "Vehicle.X",
                proto::NodeType::NodeSensor,
                proto::DataType::DatatypeNone,
            ));
            assert!(result.is_err());
        }
    }

    mod errors {
        use super::*;

        fn error(
            number: proto::ErrorCode,
            reason: proto::ErrorReason,
            description: &str,
        ) -> proto::Error {
            proto::Error {
                number: number.into(),
                reason: reason.into(),
                description: Some(description.to_owned()),
            }
        }

        #[test]
        fn update_errors() {
            use proto::ErrorCode as Code;
            use proto::ErrorReason as Reason;

            let cases = [
                (
                    broker::UpdateError::NotFound,
                    error(
                        Code::ErrorNotFound,
                        Reason::ReasonUnavailableData,
                        "Not Found",
                    ),
                ),
                (
                    broker::UpdateError::WrongType,
                    error(
                        Code::ErrorBadRequest,
                        Reason::ReasonInvalidData,
                        "Wrong Type",
                    ),
                ),
                (
                    broker::UpdateError::OutOfBoundsAllowed,
                    error(
                        Code::ErrorBadRequest,
                        Reason::ReasonInvalidData,
                        "Out of Bounds Allowed",
                    ),
                ),
                (
                    broker::UpdateError::OutOfBoundsMinMax,
                    error(
                        Code::ErrorBadRequest,
                        Reason::ReasonInvalidData,
                        "Out of Bounds MinMax",
                    ),
                ),
                (
                    broker::UpdateError::OutOfBoundsType,
                    error(
                        Code::ErrorBadRequest,
                        Reason::ReasonInvalidData,
                        "Out of Bounds Type",
                    ),
                ),
                (
                    broker::UpdateError::UnsupportedType,
                    error(
                        Code::ErrorBadRequest,
                        Reason::ReasonInvalidData,
                        "Unsupported Type",
                    ),
                ),
                (
                    broker::UpdateError::PermissionDenied,
                    error(
                        Code::ErrorForbidden,
                        Reason::ReasonForbiddenRequest,
                        "Permission Denied",
                    ),
                ),
                (
                    broker::UpdateError::PermissionExpired,
                    error(
                        Code::ErrorUnauthorized,
                        Reason::ReasonInvalidToken,
                        "Permission Expired",
                    ),
                ),
            ];
            for (update_error, expected) in cases {
                assert_eq!(proto::Error::from(&update_error), expected);
            }
        }

        #[test]
        fn read_errors() {
            use proto::ErrorCode as Code;
            use proto::ErrorReason as Reason;

            let cases = [
                (
                    broker::ReadError::NotFound,
                    error(
                        Code::ErrorNotFound,
                        Reason::ReasonUnavailableData,
                        "Not Found",
                    ),
                ),
                (
                    broker::ReadError::PermissionDenied,
                    error(
                        Code::ErrorForbidden,
                        Reason::ReasonForbiddenRequest,
                        "Permission Denied",
                    ),
                ),
                (
                    broker::ReadError::PermissionExpired,
                    error(
                        Code::ErrorUnauthorized,
                        Reason::ReasonInvalidToken,
                        "Permission Expired",
                    ),
                ),
            ];
            for (read_error, expected) in cases {
                assert_eq!(proto::Error::from(&read_error), expected);
            }
        }

        #[test]
        fn subscription_errors() {
            use proto::ErrorCode as Code;
            use proto::ErrorReason as Reason;

            let cases = [
                (
                    broker::SubscriptionError::NotFound,
                    error(
                        Code::ErrorNotFound,
                        Reason::ReasonUnavailableData,
                        "Not Found",
                    ),
                ),
                (
                    broker::SubscriptionError::InvalidInput,
                    error(
                        Code::ErrorBadRequest,
                        Reason::ReasonInvalidData,
                        "Invalid Input",
                    ),
                ),
                (
                    broker::SubscriptionError::InvalidBufferSize,
                    error(
                        Code::ErrorBadRequest,
                        Reason::ReasonInvalidData,
                        "Invalid Buffer Size",
                    ),
                ),
                (
                    broker::SubscriptionError::InternalError,
                    error(
                        Code::ErrorInternalServerError,
                        Reason::ReasonInternalServerError,
                        "Internal Error",
                    ),
                ),
                (
                    broker::SubscriptionError::PermissionDenied,
                    error(
                        Code::ErrorForbidden,
                        Reason::ReasonForbiddenRequest,
                        "Permission denied for some entries",
                    ),
                ),
                (
                    broker::SubscriptionError::PermissionExpired,
                    error(
                        Code::ErrorUnauthorized,
                        Reason::ReasonInvalidToken,
                        "Permission expired",
                    ),
                ),
            ];
            for (subscription_error, expected) in cases {
                assert_eq!(proto::Error::from(&subscription_error), expected);
            }
        }

        #[test]
        fn actuation_errors() {
            use broker::ActuationError as Actuation;
            use proto::ErrorCode as Code;
            use proto::ErrorReason as Reason;

            let cases = [
                (
                    Actuation::NotFound,
                    error(
                        Code::ErrorNotFound,
                        Reason::ReasonUnavailableData,
                        "Not Found",
                    ),
                ),
                (
                    Actuation::WrongType,
                    error(
                        Code::ErrorBadRequest,
                        Reason::ReasonInvalidData,
                        "Wrong Type",
                    ),
                ),
                (
                    Actuation::OutOfBounds,
                    error(
                        Code::ErrorBadRequest,
                        Reason::ReasonInvalidData,
                        "Out of Bounds",
                    ),
                ),
                (
                    Actuation::UnsupportedType,
                    error(
                        Code::ErrorBadRequest,
                        Reason::ReasonInvalidData,
                        "Unsupported Type",
                    ),
                ),
                (
                    Actuation::PermissionDenied,
                    error(
                        Code::ErrorForbidden,
                        Reason::ReasonForbiddenRequest,
                        "Permission Denied",
                    ),
                ),
                (
                    Actuation::PermissionExpired,
                    error(
                        Code::ErrorUnauthorized,
                        Reason::ReasonInvalidToken,
                        "Permission Expired",
                    ),
                ),
                (
                    Actuation::ProviderNotAvailable,
                    error(
                        Code::ErrorServiceUnavailable,
                        Reason::ReasonServiceUnavailable,
                        "Provider Not Available",
                    ),
                ),
                (
                    Actuation::ProviderAlreadyExists,
                    error(
                        Code::ErrorInternalServerError,
                        Reason::ReasonInternalServerError,
                        "Provider Already Exists",
                    ),
                ),
                (
                    Actuation::TransmissionFailure,
                    error(
                        Code::ErrorBadGateway,
                        Reason::ReasonBadGateway,
                        "Transmission Failure",
                    ),
                ),
            ];
            for (actuation_error, expected) in cases {
                assert_eq!(proto::Error::from(&actuation_error), expected);
            }
        }
    }

    mod types {
        use super::*;

        #[test]
        fn data_types_round_trip() {
            use broker::DataType::*;

            for data_type in [
                String,
                Bool,
                Int8,
                Int16,
                Int32,
                Int64,
                Uint8,
                Uint16,
                Uint32,
                Uint64,
                Float,
                Double,
                StringArray,
                BoolArray,
                Int8Array,
                Int16Array,
                Int32Array,
                Int64Array,
                Uint8Array,
                Uint16Array,
                Uint32Array,
                Uint64Array,
                FloatArray,
                DoubleArray,
            ] {
                let proto_type = proto::DataType::from(data_type.clone());
                assert_eq!(broker::DataType::try_from(proto_type).unwrap(), data_type);
            }
        }

        #[test]
        fn unsupported_data_types_are_errors() {
            for data_type in [
                proto::DataType::DatatypeStruct,
                proto::DataType::DatatypeNone,
            ] {
                let error = broker::DataType::try_from(data_type).unwrap_err();
                assert_eq!(error.number, i32::from(proto::ErrorCode::ErrorBadRequest));
                assert!(error.description.unwrap().contains(data_type.as_str_name()));
            }
        }

        #[test]
        fn entry_types_round_trip() {
            for entry_type in [
                broker::EntryType::Sensor,
                broker::EntryType::Actuator,
                broker::EntryType::Attribute,
            ] {
                let node_type = proto::NodeType::from(entry_type.clone());
                assert_eq!(broker::EntryType::try_from(node_type).unwrap(), entry_type);
            }
        }

        #[test]
        fn unsupported_node_types_are_errors() {
            for node_type in [proto::NodeType::NodeBranch, proto::NodeType::NodeUnknown] {
                let error = broker::EntryType::try_from(node_type).unwrap_err();
                assert!(error.description.unwrap().contains(node_type.as_str_name()));
            }
        }
    }

    mod values {
        use super::*;

        #[test]
        fn proto_to_broker() {
            let cases = [
                (
                    ProtoValueType::String("s".to_owned()),
                    DataValue::String("s".to_owned()),
                ),
                (ProtoValueType::Bool(true), DataValue::Bool(true)),
                (ProtoValueType::Int8(-1), DataValue::Int32(-1)),
                (ProtoValueType::Int16(-2), DataValue::Int32(-2)),
                (ProtoValueType::Int32(-3), DataValue::Int32(-3)),
                (ProtoValueType::Int64(-4), DataValue::Int64(-4)),
                (ProtoValueType::Uint8(1), DataValue::Uint32(1)),
                (ProtoValueType::Uint16(2), DataValue::Uint32(2)),
                (ProtoValueType::Uint32(3), DataValue::Uint32(3)),
                (ProtoValueType::Uint64(4), DataValue::Uint64(4)),
                (ProtoValueType::Float(1.5), DataValue::Float(1.5)),
                (ProtoValueType::Double(2.5), DataValue::Double(2.5)),
                (
                    ProtoValueType::StringArray(StringArray {
                        values: vec!["s".to_owned()],
                    }),
                    DataValue::StringArray(vec!["s".to_owned()]),
                ),
                (
                    ProtoValueType::BoolArray(BoolArray { values: vec![true] }),
                    DataValue::BoolArray(vec![true]),
                ),
                (
                    ProtoValueType::Int8Array(proto::Int8Array { values: vec![-1] }),
                    DataValue::Int32Array(vec![-1]),
                ),
                (
                    ProtoValueType::Int16Array(proto::Int16Array { values: vec![-2] }),
                    DataValue::Int32Array(vec![-2]),
                ),
                (
                    ProtoValueType::Int32Array(Int32Array { values: vec![-3] }),
                    DataValue::Int32Array(vec![-3]),
                ),
                (
                    ProtoValueType::Int64Array(Int64Array { values: vec![-4] }),
                    DataValue::Int64Array(vec![-4]),
                ),
                (
                    ProtoValueType::Uint8Array(proto::Uint8Array { values: vec![1] }),
                    DataValue::Uint32Array(vec![1]),
                ),
                (
                    ProtoValueType::Uint16Array(proto::Uint16Array { values: vec![2] }),
                    DataValue::Uint32Array(vec![2]),
                ),
                (
                    ProtoValueType::Uint32Array(Uint32Array { values: vec![3] }),
                    DataValue::Uint32Array(vec![3]),
                ),
                (
                    ProtoValueType::Uint64Array(Uint64Array { values: vec![4] }),
                    DataValue::Uint64Array(vec![4]),
                ),
                (
                    ProtoValueType::FloatArray(FloatArray { values: vec![1.5] }),
                    DataValue::FloatArray(vec![1.5]),
                ),
                (
                    ProtoValueType::DoubleArray(DoubleArray { values: vec![2.5] }),
                    DataValue::DoubleArray(vec![2.5]),
                ),
            ];
            for (value_type, expected) in cases {
                let value = proto::ValueType {
                    value_type: Some(value_type),
                };
                assert_eq!(DataValue::try_from(value), Ok(expected));
            }
            assert_eq!(
                DataValue::try_from(proto::ValueType { value_type: None }),
                Ok(DataValue::NotAvailable)
            );
        }

        #[test]
        fn struct_values_are_errors() {
            let value = proto::ValueType {
                value_type: Some(ProtoValueType::ValueObject(proto::ValueObject::default())),
            };
            let error = DataValue::try_from(value.clone()).unwrap_err();
            assert_eq!(error.number, proto::ErrorCode::ErrorBadRequest as i32);
            assert_eq!(error.reason, proto::ErrorReason::ReasonInvalidData as i32);

            let current = proto::DataPointCurrent {
                value: Some(value.clone()),
                ..Default::default()
            };
            assert!(broker::Datapoint::try_from(&current).is_err());
            let target = proto::DataPointTarget { value: Some(value) };
            assert!(DataValue::try_from(&target).is_err());
        }

        /// Narrow VSS types are stored widened in the broker but must be sent
        /// in the field matching the registered datatype.
        #[test]
        fn datapoint_uses_registered_narrow_type() {
            use broker::DataType as Type;

            let cases = [
                (Type::Int8, DataValue::Int32(-1), ProtoValueType::Int8(-1)),
                (Type::Int16, DataValue::Int32(-2), ProtoValueType::Int16(-2)),
                (Type::Uint8, DataValue::Uint32(1), ProtoValueType::Uint8(1)),
                (
                    Type::Uint16,
                    DataValue::Uint32(2),
                    ProtoValueType::Uint16(2),
                ),
                (
                    Type::Int8Array,
                    DataValue::Int32Array(vec![-1]),
                    ProtoValueType::Int8Array(proto::Int8Array { values: vec![-1] }),
                ),
                (
                    Type::Int16Array,
                    DataValue::Int32Array(vec![-2]),
                    ProtoValueType::Int16Array(proto::Int16Array { values: vec![-2] }),
                ),
                (
                    Type::Uint8Array,
                    DataValue::Uint32Array(vec![1]),
                    ProtoValueType::Uint8Array(proto::Uint8Array { values: vec![1] }),
                ),
                (
                    Type::Uint16Array,
                    DataValue::Uint32Array(vec![2]),
                    ProtoValueType::Uint16Array(proto::Uint16Array { values: vec![2] }),
                ),
                // A wide datatype keeps the broker's own representation.
                (Type::Int32, DataValue::Int32(-3), ProtoValueType::Int32(-3)),
            ];
            for (data_type, value, expected) in cases {
                let datapoint = broker::Datapoint {
                    ts: UNIX_EPOCH,
                    source_ts: None,
                    value,
                };
                let current = datapoint_to_proto(datapoint, Some(&data_type));
                assert_eq!(
                    current.value.and_then(|value| value.value_type),
                    Some(expected),
                    "datatype: {data_type:?}"
                );
            }
        }

        #[test]
        fn broker_to_proto() {
            let cases = [
                DataValue::String("s".to_owned()),
                DataValue::Bool(true),
                DataValue::Int32(-3),
                DataValue::Int64(-4),
                DataValue::Uint32(3),
                DataValue::Uint64(4),
                DataValue::Float(1.5),
                DataValue::Double(2.5),
                DataValue::StringArray(vec!["s".to_owned()]),
                DataValue::BoolArray(vec![true]),
                DataValue::Int32Array(vec![-3]),
                DataValue::Int64Array(vec![-4]),
                DataValue::Uint32Array(vec![3]),
                DataValue::Uint64Array(vec![4]),
                DataValue::FloatArray(vec![1.5]),
                DataValue::DoubleArray(vec![2.5]),
            ];
            for value in cases {
                let proto_value = proto::ValueType::from(value.clone());
                assert!(proto_value.value_type.is_some(), "value: {value:?}");
                assert_eq!(DataValue::try_from(proto_value), Ok(value));
            }
            assert_eq!(
                proto::ValueType::from(DataValue::NotAvailable).value_type,
                None
            );
        }
    }
}
