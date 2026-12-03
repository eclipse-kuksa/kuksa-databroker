# Kuksa VISS Server Specification Compliance Testing

## Test Framework Architecture

- pytest-bdd for Gherkin-based testing.
- reusable step definitions for HTTP, WebSockets, and MQTT interactions.
- tests structured in a modular way to allow easy extension for VISS v3.
- reports generated with allure-pytest to assess compliance.

## Pre-Requisites

- Python 3
- Databroker
- VSS Release 6.0
- Optional: MQTT broker for testing MQTT transport protocol
- kuksa-common for `jwt.key.pub` to test Authorization / Access Control

### Enable VISS feature

Build databroker with the `viss` feature enabled:

```
cargo build --bin databroker --features viss --release
```

### Dependencies

The integration tests require additional Python libraries to be installed:

```
cd integration_test/viss/
python -m venv .venv
source .venv/bin/activate

pip install pytest pytest-bdd allure-pytest-bdd requests websocket-client paho-mqtt tinydb grpcio protobuf pytest-html
```

## Running the tests

Start databroker from project root:
```
RUST_LOG=debug cargo run --bin databroker --release --features viss -- --vss data/vss-core/vss_release_6.0.json --insecure --enable-viss --viss-address 0.0.0.0 --viss-port 8090
```

> RUST_LOG=debug enables debug log messages of databroker, which shows incoming and outgoing VISS requests and makes it easier to troubleshoot failing tests.

Execute the test suite
```
# Just run all tests in ./integration_test/viss
pytest
```

### Troubleshooting tests

Debugging the tests: run `pytest` with additional arguments to disable capturing the output and to enable debug log level:
```
# Run all tests and show test-code log messages, e.g. outgoing client requests
pytest -s -v --log-level=DEBUG

# Only run tests which have the "@MustHave" marker:
pytest -m MustHave

# Run only specific tests using the keyword option, e.g. 'basic' or 'http' etc.
pytest -k 'basic'
```

## MQTT Setup (optional)

Run mqtt broker:
```
# Run in integration_test/viss:

docker run -it -p 1883:1883 -v "$PWD/mosquitto-config:/mosquitto/config" eclipse-mosquitto
```

## Authorization

_Setup:_ Clone kuksa-common for pre-built JWT tokens for testing purposes.

Start databroker with public key using `--jwt-public-key` to enable validation of access tokens:

```
RUST_LOG=debug cargo run --bin databroker --release --features viss -- --vss data/vss-core/vss_release_6.0.json --insecure --enable-databroker-v1 --enable-viss --viss-address 0.0.0.0 --viss-port 8090 --jwt-public-key kuksa-common/jwt/jwt.key.pub
```

Re-run tests:
```
```

## Test Reports

### Pre-Requisites

We use Allure Report to produce test results reports: https://allurereport.org/docs/pytest/

- Install Allure Report, see https://allurereport.org/docs/v2/install-for-linux
- Requires Java Runtime

```
sudo apt-get update
sudo apt-get install default-jre
wget https://github.com/allure-framework/allure2/releases/download/2.33.0/allure_2.33.0-1_all.deb
sudo dpkg -i allure_<version>_all.deb
```

### Run the tests to generate reports

```
pytest --alluredir allure-results
```

### Test Report User Interface

Start web server:
```
allure serve allure-results
```

Open browser (Note: port may have changed):
```
http://127.0.0.1:37541
```

## Running Yoriito VISS v1 Tests

To run the compliance tests for the Yoriito VISS v1 gRPC transport interface, follow these steps to ensure the Databroker and the mock provider are correctly aligned.

### 1. Build and Run the Databroker with Yoriito Enabled

Build the Databroker with the required `viss` and `yoriito` cargo features enabled:

```bash
cargo build --bin databroker --features "yoriito-viss viss" --release
```

Start the Databroker with the VSS release schema and enable the Yoriito VISS services. The tests connect to the gRPC endpoint set by `viss_grpc_base_url` in `pytest.ini` (default `localhost:55555`):

```bash
cargo run --bin databroker --features "yoriito-viss viss" -- \
  --insecure \
  --enable-viss \
  --viss-port 8090 \
  --enable-yoriito-viss \
  --metadata data/vss-core/vss_release_6.0.json
```

### 2. Generate the Python gRPC Stubs

The tests import stubs generated from the kuksa.val and Yoriito protos. Install the generator dependencies and generate them from the project root:

```bash
pip install -r integration_test/requirements-dev.txt
./integration_test/update-proto.sh
```

### 3. Run the Test Suite

Navigate to the VISS integration test directory, (activate your Python virtual environment if testing locally), and execute the tests using the correct Python path mappings so the generated protobuf modules are discovered:

```bash
cd integration_test/viss/

# Execute all Yoriito-specific consumer test cases
pytest tests/test_yoriito_v1_consumer.py -v

# Execute all Yoriito-specific consumer test cases with html report
pytest tests/test_yoriito_v1_consumer.py --html=report.html -v
```
