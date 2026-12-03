#!/bin/bash
# /********************************************************************************
# * Copyright (c) 2022 Contributors to the Eclipse Foundation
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
# shellcheck disable=SC2086

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR" || exit 1

GEN_DIR="${SCRIPT_DIR}/gen_proto"

[ -d "$GEN_DIR" ] || mkdir -p "$GEN_DIR"

DATABROKER_PROTO="${SCRIPT_DIR}/../proto"
YORIITO_PROTO="${SCRIPT_DIR}/../databroker-proto/yoriito-viss/proto"

if [ ! -d "$DATABROKER_PROTO" ]; then
    echo "Warning! Can't find DataBroker proto dir in: $DATABROKER_PROTO"
    exit 1
fi

set -xe
# Include Yoriito protos in search if directory exists
if [ -d "$YORIITO_PROTO" ]; then
    PROTO_FILES=$(find "$DATABROKER_PROTO" "$YORIITO_PROTO" -name '*.proto')
else
    PROTO_FILES=$(find "$DATABROKER_PROTO" -name '*.proto')
fi

python3 -m grpc_tools.protoc --version >/dev/null || {
    echo "# Installing requirements-dev.txt ..."
    pip3 install -q -r "$SCRIPT_DIR/requirements-dev.txt"
}

echo "# Generating grpc stubs from: $DATABROKER_PROTO ..."
python3 -m grpc_tools.protoc \
    --python_out="$GEN_DIR" \
    --grpc_python_out="$GEN_DIR" \
    --proto_path="$DATABROKER_PROTO" \
    --proto_path="$YORIITO_PROTO" \
    --mypy_out="$GEN_DIR" \
    $PROTO_FILES
# Mark all generated directories as Python packages by adding __init__.py files
find "$GEN_DIR" -type d -exec touch '{}/__init__.py' \;
set +x

echo "# Generated files:"
find "$GEN_DIR" -type f -name '*.py'
