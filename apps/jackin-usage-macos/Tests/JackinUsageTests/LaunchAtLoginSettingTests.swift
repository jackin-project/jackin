// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Observation
import os
import XCTest
@testable import JackinUsage

@MainActor
final class LaunchAtLoginSettingTests: XCTestCase {
    func testCreatingTheSettingMakesNoStatusCheckAndTheFirstRefreshShowsALoginItemThatIsOn() {
        var statusChecks = 0
        let setting = LaunchAtLoginSetting(
            currentStatus: {
                statusChecks += 1
                return true
            },
            setEnabled: { _ in XCTFail("Creating or refreshing the setting must not update the login item") }
        )

        XCTAssertEqual(statusChecks, 0)

        setting.refreshStatus()

        XCTAssertEqual(statusChecks, 1)
        XCTAssertTrue(setting.isEnabled)
    }

    func testFailedChangeRollsBackWithoutMakingASecondSystemCall() {
        let systemEnabled = false
        var requestedValues: [Bool] = []
        let setting = LaunchAtLoginSetting(
            currentStatus: { systemEnabled },
            setEnabled: { enabled in
                requestedValues.append(enabled)
                throw TestError.rejected
            }
        )

        setting.update(to: true)

        XCTAssertEqual(requestedValues, [true])
        XCTAssertFalse(setting.isEnabled)
        XCTAssertEqual(setting.errorMessage, LaunchAtLoginSetting.failureMessage)
    }

    func testNonThrowingStatusMismatchSetsFailureMessage() {
        let registerSetting = LaunchAtLoginSetting(
            currentStatus: { false },
            setEnabled: { _ in }
        )

        XCTAssertNil(registerSetting.errorMessage)
        registerSetting.update(to: true)

        XCTAssertFalse(registerSetting.isEnabled)
        XCTAssertEqual(registerSetting.errorMessage, LaunchAtLoginSetting.failureMessage)

        let unregisterSetting = LaunchAtLoginSetting(
            currentStatus: { true },
            setEnabled: { _ in }
        )
        unregisterSetting.refreshStatus()

        XCTAssertTrue(unregisterSetting.isEnabled)
        XCTAssertNil(unregisterSetting.errorMessage)
        unregisterSetting.update(to: false)

        XCTAssertTrue(unregisterSetting.isEnabled)
        XCTAssertEqual(unregisterSetting.errorMessage, LaunchAtLoginSetting.failureMessage)
    }

    func testMatchingStatusClearsErrorMessage() {
        var systemEnabled = false
        var shouldApply = false
        let setting = LaunchAtLoginSetting(
            currentStatus: { systemEnabled },
            setEnabled: { enabled in
                if shouldApply {
                    systemEnabled = enabled
                }
            }
        )

        setting.update(to: true)
        XCTAssertFalse(setting.isEnabled)
        XCTAssertEqual(setting.errorMessage, LaunchAtLoginSetting.failureMessage)

        shouldApply = true
        setting.update(to: true)
        XCTAssertTrue(setting.isEnabled)
        XCTAssertNil(setting.errorMessage)

        shouldApply = false
        setting.update(to: false)
        XCTAssertTrue(setting.isEnabled)
        XCTAssertEqual(setting.errorMessage, LaunchAtLoginSetting.failureMessage)

        shouldApply = true
        setting.update(to: false)
        XCTAssertFalse(setting.isEnabled)
        XCTAssertNil(setting.errorMessage)
    }

    func testLaterSuccessUpdatesTheSwitchAndClearsTheError() {
        var systemEnabled = false
        var shouldFail = true
        let setting = LaunchAtLoginSetting(
            currentStatus: { systemEnabled },
            setEnabled: { enabled in
                if shouldFail { throw TestError.rejected }
                systemEnabled = enabled
            }
        )
        setting.update(to: true)
        shouldFail = false

        setting.update(to: true)

        XCTAssertTrue(setting.isEnabled)
        XCTAssertNil(setting.errorMessage)
    }

    func testRefreshStatusClearsStaleErrorAfterExternalChange() {
        var systemEnabled = false
        let setting = LaunchAtLoginSetting(
            currentStatus: { systemEnabled },
            setEnabled: { _ in throw TestError.rejected }
        )
        setting.update(to: true)
        XCTAssertEqual(setting.errorMessage, LaunchAtLoginSetting.failureMessage)

        systemEnabled = true
        setting.refreshStatus()

        XCTAssertTrue(setting.isEnabled)
        XCTAssertNil(setting.errorMessage)
    }

    func testUnchangedRefreshDoesNotInvalidateStatusObservers() {
        let setting = LaunchAtLoginSetting(
            currentStatus: { false },
            setEnabled: { _ in XCTFail("Refreshing must not update the login item") }
        )
        let invalidated = OSAllocatedUnfairLock(initialState: false)
        withObservationTracking {
            _ = setting.isEnabled
        } onChange: {
            invalidated.withLock { $0 = true }
        }

        setting.refreshStatus()

        XCTAssertFalse(invalidated.withLock { $0 })
    }

    private enum TestError: Error {
        case rejected
    }
}
