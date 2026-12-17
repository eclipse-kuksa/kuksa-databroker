# VISS integration test data

Recorded `Vehicle.Speed` traces replayed by `features/viss_v2_curvelog_csv.feature`.
Format: `field,signal,value,delay`, where `delay` is the time in seconds to the next sample.

| File | Samples | Rate | Source | Licence |
|------|---------|------|--------|---------|
| `signalsCovesaCvRecording.csv` | 472 | ~1 Hz | Delivery route in Waterloo, ON; `Vehicle.Speed` rows only (location rows removed). From the [Eclipse SDV Fleet Management Blueprint](https://github.com/eclipse-sdv-blueprints/fleet-management) (`csv-provider`). | Apache-2.0 |
| `vehicleSpeedRemotiveLabs.csv` | 13,520 | 50 Hz | RemotiveLabs "Night drive to Luftkastellet", via the [COVESA cdsp](https://github.com/COVESA/cdsp) IoTDB downsampling example. | CC-BY 4.0, © RemotiveLabs |

A copy of `signalsCovesaCvRecording.csv` is used by the curvelog unit tests as
`databroker/src/viss/v2/testdata/vehicle_speed_1hz.csv`.
