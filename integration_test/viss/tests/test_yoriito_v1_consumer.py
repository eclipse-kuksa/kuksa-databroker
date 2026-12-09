#!/usr/bin/env python3
# /********************************************************************************
# * Copyright (c) 2026 Contributors to the Eclipse Foundation
# *
# * See the NOTICE file(s) distributed with this work for additional
# * information regarding copyright ownership.
# *
# * This program and the accompanying materials are made available under the
# * terms of the Apache License 2.0 which is available at
# * http://www.apache.org/licenses/LICENSE-2.0
# *
# * SPDX-License-Identifier: Apache-2.0
# ********************************************************************************/

import pytest
from pytest_bdd import scenarios, given, when, then, parsers
import grpc
import sys
import os
import time

# Link Python test definitions to the Gherkin feature file
scenarios('../features/yoriito_v1_consumer.feature')

# Add gen_proto path to system paths for protobuf imports
sys.path.append(os.path.abspath(os.path.join(os.path.dirname(__file__), '../../gen_proto')))

from yoriito.viss.v1 import consumer_pb2_grpc as consumer_grpc
from yoriito.viss.v1 import consumer_pb2 as consumer_proto
from yoriito.viss.v1 import common_pb2 as consumer_common
from yoriito.viss.v1.types import value_pb2 as consumer_value
from yoriito.viss.v1.types import value_pb2 as types_proto

from gen_proto.kuksa.val.v2 import val_pb2
from gen_proto.kuksa.val.v2 import types_pb2

# Import official provider fixture from repo-root provider.py
from provider import connected_provider

# --- FIXTURES ---

@pytest.fixture
def yoriito_client(pytestconfig):
    # Same gRPC endpoint the provider fixture connects to
    channel = grpc.insecure_channel(pytestconfig.getini("viss_grpc_base_url"))
    stub = consumer_grpc.VISSStub(channel)
    yield stub
    channel.close()

# --- BACKGROUND STEPS (GIVEN) ---

@given("the Databroker is running")
def check_databroker_running(pytestconfig):
    """Verify that Databroker gRPC endpoint is reachable."""
    target = pytestconfig.getini("viss_grpc_base_url")
    channel = grpc.insecure_channel(target)
    try:
        grpc.channel_ready_future(channel).result(timeout=2)
    except Exception as exc:
        pytest.fail(f"Databroker is not running on {target}: {exc}")
    finally:
        channel.close()

@given("the Yoriito client is connected via gRPC")
def check_client_connection(yoriito_client):
    assert yoriito_client is not None

# --- BACKGROUND SETUP FOR VALID PATHS ---

@given(parsers.parse('"{path}" is registered with value {value:d}'))
def register_sensor(connected_provider, path, value):
    # Retrieve current metadata from Databroker
    metadata_map = connected_provider.list_metadata(root_branch="")
    assert metadata_map is not None, "Failed to retrieve metadata from Databroker"

    # Map the VSS path to its registered numeric signal ID
    signal_id = None
    for sig_id, meta in metadata_map.items():
        if meta.path == path:
            signal_id = int(sig_id)
            break

    assert signal_id is not None, f"Could not find signal ID for path: {path}"

    # Register interest in the signal (Claim)
    sample_intervals = {signal_id: types_pb2.SampleInterval(interval_ms=10)}
    connected_provider.send_provide_signal(signals_sample_intervals=sample_intervals)
    time.sleep(0.1)  # Yield execution to allow Databroker to register the claim

    # Publish the value as a float to match default VSS definition for Vehicle.Speed
    datapoint = types_pb2.Datapoint()
    datapoint.value.float = float(value)

    connected_provider.send_publish_values(request_id=1, data_points={signal_id: datapoint})
    time.sleep(0.1)  # Yield execution to allow Databroker to update internal state

@given(parsers.parse('"{path}" is registered as a sensor'))
def register_sensor_no_value(connected_provider, path):
    # Reuses the exact same registration logic with a default value of 42
    register_sensor(connected_provider, path, 42)

# --- BACKGROUND SETUP FOR ACTUATORS ---

@given(parsers.parse('"{path}" is registered as an Actuator'))
def register_actuator(connected_provider, path):
    metadata_map = connected_provider.list_metadata(root_branch="")
    assert metadata_map is not None, "Failed to retrieve metadata from Databroker"

    # Map the VSS path to its registered numeric signal ID
    signal_id = None
    for sig_id, meta in metadata_map.items():
        if meta.path == path:
            signal_id = int(sig_id)
            break

    assert signal_id is not None, f"Could not find signal ID for actuator: {path}"

    # Claim actuation authority for the given actuator signal ID
    actuator_id = types_pb2.SignalID(id=signal_id)
    connected_provider.send_provide_actuation([actuator_id])
    # Wait for the broker to acknowledge the claim before proceeding: a
    # SetTarget sent before registration completes can race it and fail
    # with a 503 (no provider claims the actuator yet).
    response = connected_provider.received_provide_actuation_response(actuator_id)
    assert response is not None, f"Did not receive ProvideActuationResponse for actuator: {path}"

# --- BACKGROUND SETUP FOR ACTIVE SUBSCRIPTIONS ---

@given(parsers.parse('I have an active Yoriito subscription to "{path}"'), target_fixture="subscription_context")
def establish_active_subscription(yoriito_client, connected_provider, path):
    # Register the sensor in the Databroker
    register_sensor_no_value(connected_provider, path)

    # Open the subscription stream
    context = send_subscribe_request(yoriito_client, path)

    # Read and discard the success confirmation frame to make the subscription active
    verify_subscription_success(context)

    # Read and discard the initial data event (42.0) to synchronize the stream
    initial_frame = next(context["iterator"])
    assert initial_frame.HasField("event")

    return context

# --- STEP DEFINITIONS FOR GET CURRENT ---

@when(parsers.parse('I send a Yoriito GetCurrent request with path "{path}"'), target_fixture="grpc_response")
def send_get_current(yoriito_client, path):
    request = consumer_proto.GetCurrentRequest(path=path, filter=None)
    metadata = (('authorization', 'Bearer allow-all-token'),)
    return yoriito_client.GetCurrent(request, metadata=metadata)

# --- STEP DEFINITIONS FOR SET TARGET ---

@when(parsers.parse('I send a Yoriito SetTarget request for path "{path}" with value "{value}"'), target_fixture="set_target_response")
def send_set_target(yoriito_client, path, value):
    # Construct a SetTargetRequest using string-based ValueType
    datapoint = consumer_value.DataPointTarget(
        value=consumer_value.ValueType(string=str(value))
    )
    package = consumer_value.DataPackageTarget(path=path, dp=[datapoint])
    packages = consumer_value.DataPackagesTarget(data=[package])

    request = consumer_proto.SetTargetRequest(data=packages)
    metadata = (('authorization', 'Bearer allow-all-token'),)
    return yoriito_client.SetTarget(request, metadata=metadata)

# --- STEP DEFINITIONS FOR SUBSCRIBE ---

@when(parsers.parse('I send a Yoriito subscription request for "{path}"'), target_fixture="subscription_context")
def send_subscribe_request(yoriito_client, path):
    # Construct a SubscribeCurrentRequest for the given path
    request = consumer_proto.SubscribeCurrentRequest(path=path, filter=None)
    metadata = (('authorization', 'Bearer allow-all-token'),)

    # SubscribeCurrent returns a gRPC stream iterator
    stream_iterator = yoriito_client.SubscribeCurrent(request, metadata=metadata)

    return {
        "iterator": stream_iterator,
        "subscription_id": None
    }

@when(parsers.parse('the value of "{path}" is updated to {value:d}'))
def update_sensor_value(connected_provider, path, value):
    metadata_map = connected_provider.list_metadata(root_branch="")
    assert metadata_map is not None, "Failed to retrieve metadata"

    # Map the VSS path to its registered numeric signal ID
    signal_id = None
    for sig_id, meta in metadata_map.items():
        if meta.path == path:
            signal_id = int(sig_id)
            break

    assert signal_id is not None, f"Could not find signal ID for path: {path}"

    # Publish the new value as a float to match default VSS definition
    datapoint = types_pb2.Datapoint()
    datapoint.value.float = float(value)

    connected_provider.send_publish_values(request_id=1, data_points={signal_id: datapoint})
    time.sleep(0.1)  # Yield execution to allow Databroker to process the update

@when("I send a Yoriito unsubscribe request", target_fixture="unsubscribe_response")
def send_unsubscribe_request(yoriito_client, subscription_context):
    # Construct an UnsubscribeRequest from the common_pb2 module
    request = consumer_common.UnsubscribeRequest(
        subscription_id=subscription_context["subscription_id"]
    )
    metadata = (('authorization', 'Bearer allow-all-token'),)
    return yoriito_client.Unsubscribe(request, metadata=metadata)

# --- VALIDATION FOR VALID GET PATH ---

@then(parsers.parse('I should receive a valid GetCurrent response with value {expected_value:d}'))
def verify_valid_response(grpc_response, expected_value):
    assert grpc_response is not None
    assert not grpc_response.HasField('error'), f"Response returned unexpected error: {grpc_response.error}"
    assert grpc_response.HasField('data')

    # Extract value from repeated DataPackages structures
    actual_value = grpc_response.data.data[0].dp[0].value.float
    assert actual_value == float(expected_value)

# --- VALIDATION FOR SET TARGET SUCCESS ---

@then("I should receive a valid SetTarget success response")
def verify_set_target_success(set_target_response):
    assert set_target_response is not None
    assert not set_target_response.HasField('error'), f"SetTarget returned unexpected error: {set_target_response.error}"
    assert set_target_response.HasField('success')

# --- VALIDATION FOR UNKNOWN GET PATH ---

@then('I should receive a gRPC NOT_FOUND error')
def verify_not_found_error(grpc_response):
    assert grpc_response is not None
    assert grpc_response.HasField('error')

    from yoriito.viss.v1.types import error_pb2
    assert grpc_response.error.number == error_pb2.ERROR_NOT_FOUND
    assert "Path not found" in grpc_response.error.description

# --- VALIDATION FOR SUBSCRIBE ---

@then("I should receive a subscription success frame with a valid subscription ID")
def verify_subscription_success(subscription_context):
    # The first frame from the stream MUST be the success confirmation
    first_frame = next(subscription_context["iterator"])
    assert first_frame is not None
    assert first_frame.HasField("success"), f"Expected success frame, got: {first_frame}"

    subscription_id = first_frame.success.subscription_id
    assert subscription_id != "", "Received empty subscription ID"
    subscription_context["subscription_id"] = subscription_id

@then(parsers.parse('I should receive a subscription event with value {expected_value:d}'))
def verify_subscription_event(subscription_context, expected_value):
    # Read the next frame from the stream
    event_frame = next(subscription_context["iterator"])
    assert event_frame is not None
    assert event_frame.HasField("event"), f"Expected event frame, got: {event_frame}"

    actual_value = event_frame.event.data.data[0].dp[0].value.float

    # Handle optional initial event from Databroker
    if actual_value != float(expected_value):
        event_frame = next(subscription_context["iterator"])
        assert event_frame is not None
        assert event_frame.HasField("event"), f"Expected update event frame, got: {event_frame}"
        actual_value = event_frame.event.data.data[0].dp[0].value.float

    assert actual_value == float(expected_value)
    assert event_frame.event.subscription_id == subscription_context["subscription_id"]

# --- VALIDATION FOR UNSUBSCRIBE ---

@then("I should receive a valid Yoriito unsubscribe success response")
def verify_unsubscribe_success(unsubscribe_response):
    assert unsubscribe_response is not None
    assert not unsubscribe_response.HasField('error'), f"Unsubscribe returned error: {unsubscribe_response.error}"
    assert unsubscribe_response.HasField('success')

@then(parsers.parse('I should no longer receive any updates for "{path}"'))
def verify_no_more_updates(connected_provider, subscription_context, path):
    # Update the sensor value in the Databroker to trigger a potential event
    update_sensor_value(connected_provider, path, 99)

    # Assert that reading the stream raises StopIteration (stream closed)
    with pytest.raises(StopIteration):
        next(subscription_context["iterator"])

# --- VALIDATION FOR SET TARGET ERRORS (NotFound & ServiceUnavailable) ---

@then(parsers.parse('I should receive a SetTarget error response with code "{error_code}"'))
def verify_set_target_error_response(set_target_response, error_code):
    assert set_target_response is not None
    assert set_target_response.WhichOneof("result") == "error", (
        f"Expected 'error' in response result oneof, got: {set_target_response.WhichOneof('result')}"
    )
    error = set_target_response.error
    assert error is not None

    if error_code == "NotFound":
        assert error.number == 404 or "NotFound" in str(error.number)
    elif error_code == "ServiceUnavailable":
        assert error.number == 503 or "ServiceUnavailable" in str(error.number)
    else:
        pytest.fail(f"Unsupported error code check: {error_code}")
