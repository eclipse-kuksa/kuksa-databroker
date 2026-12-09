#
# Yoriito VISS v1 Consumer Compliance Testing
#

Feature: Yoriito VISS v1 Consumer Testing - gRPC Transport

  Background:
    Given the Databroker is running
    And the Yoriito client is connected via gRPC

  Scenario: Get Current Value of a valid path
    Given "Vehicle.Speed" is registered with value 42
    When I send a Yoriito GetCurrent request with path "Vehicle.Speed"
    Then I should receive a valid GetCurrent response with value 42

  Scenario: Set Target Value on a writable actuator
    Given "Vehicle.Cabin.Infotainment.HMI.FontSize" is registered as an Actuator
    When I send a Yoriito SetTarget request for path "Vehicle.Cabin.Infotainment.HMI.FontSize" with value "LARGE"
    Then I should receive a valid SetTarget success response

  Scenario: Subscribe and receive Live Updates
    Given "Vehicle.Speed" is registered as a sensor
    When I send a Yoriito subscription request for "Vehicle.Speed"
    Then I should receive a subscription success frame with a valid subscription ID
    When the value of "Vehicle.Speed" is updated to 120
    Then I should receive a subscription event with value 120

  Scenario: Unsubscribe from an active subscription
    Given I have an active Yoriito subscription to "Vehicle.Speed"
    When I send a Yoriito unsubscribe request
    Then I should receive a valid Yoriito unsubscribe success response
    And I should no longer receive any updates for "Vehicle.Speed"

  Scenario: Get Current Value of an unknown path
    When I send a Yoriito GetCurrent request with path "Vehicle.Unknown"
    Then I should receive a gRPC NOT_FOUND error

  Scenario: Set Target on unknown path fails
    When I send a Yoriito SetTarget request for path "Vehicle.Unknown" with value "true"
    Then I should receive a SetTarget error response with code "NotFound"

  Scenario: Set Target on unprovided actuator fails
    When I send a Yoriito SetTarget request for path "Vehicle.Cabin.Infotainment.HMI.FontSize" with value "LARGE"
    Then I should receive a SetTarget error response with code "ServiceUnavailable"
