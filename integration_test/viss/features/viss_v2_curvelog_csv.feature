#
# Curvelog filter integration tests using recorded Vehicle.Speed data.
#
# Datasets (see data/README.md):
#   signalsCovesaCvRecording.csv  472 Vehicle.Speed samples at ~1 Hz, delivery route in Waterloo, ON
#                                 (Eclipse SDV Fleet Management Blueprint).
#   vehicleSpeedRemotiveLabs.csv  13,520 samples at 50 Hz, RemotiveLabs night drive
#                                 (COVESA cdsp example, CC-BY 4.0).
#
# 3.8 km/h is the error threshold the COVESA Fleet Management Data group
# recommends for Vehicle.Speed.
#
# Each replay also opens an unfiltered subscription, so the test can rebuild
# the signal from the curvelog points and check every raw sample against maxerr.
#

Feature: VISS v2 Curvelog filter - recorded drive replay

  Background:
    Given the VISS server is running
    Given the VISS client is connected via WebSocket
    Given the Provider connected via gRPC

  @MustHave
  Scenario: Vehicle.Speed curvelog replay at FMD threshold produces significant reduction
    When I subscribe to "Vehicle.Speed" using a curvelog filter with maxerr 3.8 and bufsize 50
    Then I should receive a valid subscribe response
    When I also subscribe to "Vehicle.Speed" without a filter
    When I feed "Vehicle.Speed" from CSV "signalsCovesaCvRecording.csv"
    Then the curvelog output count should be at least 50 percent fewer than the raw input count
    And every raw sample should be within 3.8 of the curvelog output

  @ShouldHave
  Scenario: Tighter maxerr retains more points than FMD threshold
    When I subscribe to "Vehicle.Speed" using a curvelog filter with maxerr 0.1 and bufsize 50
    Then I should receive a valid subscribe response
    When I also subscribe to "Vehicle.Speed" without a filter
    When I feed "Vehicle.Speed" from CSV "signalsCovesaCvRecording.csv"
    Then the curvelog output count should be more than with maxerr 3.8
    And every raw sample should be within 0.1 of the curvelog output

  # At 50 Hz the same threshold should still give a large reduction.
  @MustHave
  Scenario: RemotiveLabs 50Hz drive replay at FMD threshold produces significant reduction
    When I subscribe to "Vehicle.Speed" using a curvelog filter with maxerr 3.8 and bufsize 100
    Then I should receive a valid subscribe response
    When I also subscribe to "Vehicle.Speed" without a filter
    When I feed "Vehicle.Speed" from CSV "vehicleSpeedRemotiveLabs.csv"
    Then the curvelog output count should be at least 50 percent fewer than the raw input count
    And every raw sample should be within 3.8 of the curvelog output

  @ShouldHave
  Scenario: RemotiveLabs 50Hz drive tighter maxerr retains more points than FMD threshold
    When I subscribe to "Vehicle.Speed" using a curvelog filter with maxerr 0.1 and bufsize 100
    Then I should receive a valid subscribe response
    When I also subscribe to "Vehicle.Speed" without a filter
    When I feed "Vehicle.Speed" from CSV "vehicleSpeedRemotiveLabs.csv"
    Then the curvelog output count should be more than with maxerr 3.8
    And every raw sample should be within 0.1 of the curvelog output

  @MustHave
  Scenario: Curvelog with a negative maxerr is rejected
    When I subscribe to "Vehicle.Speed" using a curvelog filter with maxerr -1 and bufsize 10
    Then I should receive an error response with number 400 and reason "bad_request"
