// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

@MainActor
final class SettingsTests: XCTestCase {
    func testTheJackinGroupStartsAutomaticWithASixMinuteRefresh() {
        let settings = JackinSettings(defaults: isolatedDefaults())
        XCTAssertNil(settings.binaryPath)
        XCTAssertNil(settings.configDirectory)
        XCTAssertEqual(settings.refreshInterval, .minutes6)
        XCTAssertEqual(settings.connection, JackinConnectionSettings(binaryPath: nil, configDirectory: nil))
    }

    func testTheBinaryPathSurvivesARelaunchAndClearsBackToAutomatic() {
        let defaults = isolatedDefaults()
        let settings = JackinSettings(defaults: defaults)
        settings.binaryPath = "/opt/jackin/bin/jackin"
        XCTAssertEqual(JackinSettings(defaults: defaults).binaryPath, "/opt/jackin/bin/jackin")
        XCTAssertEqual(defaults.string(forKey: "jackinusage.jackin.binaryPath"), "/opt/jackin/bin/jackin")

        settings.binaryPath = nil
        XCTAssertNil(JackinSettings(defaults: defaults).binaryPath)
        XCTAssertNil(defaults.object(forKey: "jackinusage.jackin.binaryPath"))
    }

    func testTheConfigDirectorySurvivesARelaunchAndABlankEntryClearsIt() {
        let defaults = isolatedDefaults()
        let settings = JackinSettings(defaults: defaults)
        settings.configDirectory = "/Users/me/My Config"
        XCTAssertEqual(JackinSettings(defaults: defaults).configDirectory, "/Users/me/My Config")
        XCTAssertEqual(defaults.string(forKey: "jackinusage.jackin.configDirectory"), "/Users/me/My Config")

        settings.configDirectory = "  "
        XCTAssertNil(defaults.object(forKey: "jackinusage.jackin.configDirectory"))
        XCTAssertNil(JackinSettings(defaults: defaults).connection.configDirectory)
    }

    func testTheConnectionHandedToJackinIsTrimmed() {
        let settings = JackinSettings(defaults: isolatedDefaults())
        settings.binaryPath = " /usr/local/bin/jackin\n"
        settings.configDirectory = "  /tmp/xdg "
        XCTAssertEqual(settings.connection, JackinConnectionSettings(binaryPath: "/usr/local/bin/jackin", configDirectory: "/tmp/xdg"))
    }

    func testTheRefreshIntervalOffersSixTenFifteenAndThirtyMinutes() {
        XCTAssertEqual(RefreshInterval.allCases.map(\.rawValue), [6, 10, 15, 30])
        XCTAssertEqual(RefreshInterval.allCases.map(\.interval), [360, 600, 900, 1800])
        XCTAssertEqual(RefreshInterval.allCases.map(\.label), ["6 min", "10 min", "15 min", "30 min"])
    }

    func testEachRefreshIntervalIsSavedAndRestored() {
        let defaults = isolatedDefaults()
        let settings = JackinSettings(defaults: defaults)
        for interval in RefreshInterval.allCases {
            settings.refreshInterval = interval
            XCTAssertEqual(defaults.object(forKey: "jackinusage.jackin.refreshMinutes") as? Int, interval.rawValue)
            XCTAssertEqual(JackinSettings(defaults: defaults).refreshInterval, interval)
        }
    }

    func testASavedIntervalOutsideTheOffersFallsBackToSixMinutes() {
        let defaults = isolatedDefaults()
        defaults.set(7, forKey: "jackinusage.jackin.refreshMinutes")
        XCTAssertEqual(JackinSettings(defaults: defaults).refreshInterval, .minutes6)
        defaults.set("ten", forKey: "jackinusage.jackin.refreshMinutes")
        XCTAssertEqual(JackinSettings(defaults: defaults).refreshInterval, .minutes6)
    }

    func testTheSpendFirstThresholdDefaultsToADayOffersTheDefaultAndIsSaved() {
        let defaults = isolatedDefaults()
        let store = WidgetDataStore.forTesting([], defaults: defaults)
        XCTAssertEqual(store.spendLeadHours, 24)
        XCTAssertTrue(WidgetDataStore.spendLeadOptions.contains(WidgetDataStore.defaultSpendLeadHours))
        for hours in WidgetDataStore.spendLeadOptions {
            store.spendLeadHours = hours
            XCTAssertEqual(WidgetDataStore.forTesting([], defaults: defaults).spendLead, TimeInterval(hours) * 3600)
        }
        XCTAssertEqual(defaults.object(forKey: "jackinusage.alerts.spendLeadHours") as? Int, WidgetDataStore.spendLeadOptions.last)
    }

    func testWithoutAnAdapterNothingIsDetectedAndTheTestFailsWithAReason() async {
        let status = JackinConnectionStatus()
        await status.refresh()
        XCTAssertNil(status.info)
        await status.runTest(with: JackinConnectionSettings(binaryPath: nil, configDirectory: nil))
        XCTAssertEqual(status.test, .failed("jackin is not connected."))
        XCTAssertNil(status.info)
    }

    func testTheAdapterSuppliesTheDetectedVersionAndTheTestUsesTheChosenSettings() async {
        let found = JackinConnectionInfo(version: "0.9.0", schema: 3)
        let adapter = RecordingConnection(info: found)
        let status = JackinConnectionStatus(provider: adapter, isExecutableFile: { _ in true })
        await status.refresh()
        XCTAssertEqual(status.info, found)

        let chosen = JackinConnectionSettings(binaryPath: "/opt/jackin", configDirectory: "/tmp/xdg")
        await status.runTest(with: chosen)
        XCTAssertEqual(adapter.tested, [chosen])
        XCTAssertEqual(status.test, .passed(found))

        status.resetTest()
        XCTAssertEqual(status.test, .idle)
    }

    func testTheTestRejectsPathsThatAreNotAbsoluteBeforeAskingJackin() async {
        let message = "The jackin binary must be an absolute path to an executable file."
        let configMessage = "The config directory must be an absolute path."
        for (settings, expected) in [
            (JackinConnectionSettings(binaryPath: "jackin", configDirectory: nil), message),
            (JackinConnectionSettings(binaryPath: "", configDirectory: nil), message),
            (JackinConnectionSettings(binaryPath: "../bin/jackin", configDirectory: nil), message),
            (JackinConnectionSettings(binaryPath: nil, configDirectory: "config"), configMessage),
            (JackinConnectionSettings(binaryPath: nil, configDirectory: ""), configMessage),
        ] {
            let adapter = RecordingConnection(info: JackinConnectionInfo(version: "0.9.0", schema: 3))
            let status = JackinConnectionStatus(provider: adapter, isExecutableFile: { _ in true })
            await status.runTest(with: settings)
            XCTAssertEqual(status.test, .failed(expected), "\(settings)")
            XCTAssertTrue(adapter.tested.isEmpty, "jackin was asked to run with \(settings)")
        }
    }

    func testTheTestNeedsTheBinaryToBeAnExecutableRegularFile() async throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let plain = folder.appendingPathComponent("plain")
        let runnable = folder.appendingPathComponent("runnable")
        for url in [plain, runnable] { try Data("#!/bin/sh\n".utf8).write(to: url) }
        try FileManager.default.setAttributes([.posixPermissions: 0o644], ofItemAtPath: plain.path)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: runnable.path)

        for rejected in [plain.path, folder.path, folder.appendingPathComponent("missing").path] {
            let adapter = RecordingConnection(info: JackinConnectionInfo(version: "0.9.0", schema: 3))
            let status = JackinConnectionStatus(provider: adapter)
            await status.runTest(with: JackinConnectionSettings(binaryPath: rejected, configDirectory: nil))
            guard case .failed = status.test else { return XCTFail("\(rejected) was accepted") }
            XCTAssertTrue(adapter.tested.isEmpty, rejected)
        }
        let adapter = RecordingConnection(info: JackinConnectionInfo(version: "0.9.0", schema: 3))
        let status = JackinConnectionStatus(provider: adapter)
        await status.runTest(with: JackinConnectionSettings(binaryPath: runnable.path, configDirectory: folder.path))
        XCTAssertEqual(adapter.tested.count, 1)
    }

    func testARelativeSavedPathIsDroppedAtLaunchAndNeverSaved() {
        let defaults = isolatedDefaults()
        defaults.set("bin/jackin", forKey: "jackinusage.jackin.binaryPath")
        defaults.set("config", forKey: "jackinusage.jackin.configDirectory")
        let settings = JackinSettings(defaults: defaults)
        XCTAssertNil(settings.binaryPath)
        XCTAssertNil(settings.configDirectory)

        settings.binaryPath = "relative/jackin"
        settings.configDirectory = "~/config"
        XCTAssertNil(defaults.object(forKey: "jackinusage.jackin.binaryPath"))
        XCTAssertNil(defaults.object(forKey: "jackinusage.jackin.configDirectory"))
    }

    func testAFailedTestKeepsTheLastDetectedInfoAndReportsTheMessage() async {
        let found = JackinConnectionInfo(version: "0.9.0", schema: 3)
        let adapter = RecordingConnection(info: found, failure: "No such file")
        let status = JackinConnectionStatus(provider: adapter, isExecutableFile: { _ in true })
        await status.refresh()
        await status.runTest(with: JackinConnectionSettings(binaryPath: "/missing", configDirectory: nil))
        XCTAssertEqual(status.test, .failed("No such file"))
        XCTAssertEqual(status.info, found)
    }
}

private final class RecordingConnection: JackinConnectionProviding, @unchecked Sendable {
    private let info: JackinConnectionInfo
    private let failure: String?
    private let lock = NSLock()
    private var calls: [JackinConnectionSettings] = []

    init(info: JackinConnectionInfo, failure: String? = nil) {
        self.info = info
        self.failure = failure
    }

    var tested: [JackinConnectionSettings] { lock.withLock { calls } }

    func detected() async -> JackinConnectionInfo? { info }

    func test(_ settings: JackinConnectionSettings) async -> Result<JackinConnectionInfo, JackinConnectionFailure> {
        lock.withLock { calls.append(settings) }
        return failure.map { .failure(JackinConnectionFailure(message: $0)) } ?? .success(info)
    }
}
