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

    private func validated(_ settings: JackinConnectionSettings) throws -> ValidatedJackinConnection {
        try ValidatedJackinConnection.validate(settings, resolveExecutable: { $0 }).get()
    }

    func testWithoutAnAdapterNothingIsDetectedAndTheTestFailsWithAReason() async {
        let status = JackinConnectionStatus()
        await status.refresh(with: JackinConnectionSettings(binaryPath: nil, configDirectory: nil))
        XCTAssertNil(status.info)
        XCTAssertEqual(status.detection, .notFound)
        await status.runTest(with: JackinConnectionSettings(binaryPath: nil, configDirectory: nil))
        XCTAssertEqual(status.test, .failed("jackin is not connected."))
        XCTAssertNil(status.info)
    }

    func testTheAdapterSuppliesTheDetectedVersionAndTheTestUsesTheChosenSettings() async throws {
        let found = JackinConnectionInfo(version: "0.9.0", schema: 3)
        let adapter = RecordingConnection(info: found)
        let status = JackinConnectionStatus(provider: adapter, resolveExecutable: { $0 })
        let chosen = JackinConnectionSettings(binaryPath: "/opt/jackin", configDirectory: "/tmp/xdg/")
        await status.refresh(with: chosen)
        XCTAssertEqual(status.info, found)
        XCTAssertEqual(adapter.detectedWith, [try validated(chosen)])

        await status.runTest(with: chosen)
        XCTAssertEqual(adapter.tested, [try validated(chosen)])
        XCTAssertEqual(adapter.tested.first?.configDirectory, "/tmp/xdg", "the directory reaches jackin standardized")
        XCTAssertEqual(status.test, .passed(found))

        status.resetTest()
        XCTAssertEqual(status.test, .idle)
    }

    func testInvalidSettingsNeverRunJackinAndShowASettingsInvalidState() async {
        let binaryMessage = "The jackin binary must be an absolute path to an executable file."
        let configMessage = "The config directory must be an absolute path without “..”."
        for (settings, expected) in [
            (JackinConnectionSettings(binaryPath: "jackin", configDirectory: nil), binaryMessage),
            (JackinConnectionSettings(binaryPath: "", configDirectory: nil), binaryMessage),
            (JackinConnectionSettings(binaryPath: "../bin/jackin", configDirectory: nil), binaryMessage),
            (JackinConnectionSettings(binaryPath: "/opt/../bin/jackin", configDirectory: nil), binaryMessage),
            (JackinConnectionSettings(binaryPath: nil, configDirectory: "config"), configMessage),
            (JackinConnectionSettings(binaryPath: nil, configDirectory: ""), configMessage),
            (JackinConnectionSettings(binaryPath: nil, configDirectory: "/tmp/../etc"), configMessage),
            (JackinConnectionSettings(binaryPath: nil, configDirectory: "/tmp/xdg/.."), configMessage),
        ] {
            let adapter = RecordingConnection(info: JackinConnectionInfo(version: "0.9.0", schema: 3))
            let status = JackinConnectionStatus(provider: adapter, resolveExecutable: { $0 })
            await status.runTest(with: settings)
            XCTAssertEqual(status.test, .failed(expected), "\(settings)")
            await status.refresh(with: settings)
            XCTAssertEqual(status.detection, .settingsInvalid(expected), "\(settings)")
            XCTAssertNil(status.info)
            XCTAssertTrue(adapter.tested.isEmpty && adapter.detectedWith.isEmpty, "jackin was asked to run with \(settings)")
        }
    }

    func testTheValidatedBinaryIsTheResolvedExecutableRegularFile() async throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString).resolvingSymlinksInPath()
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let plain = folder.appendingPathComponent("plain")
        let runnable = folder.appendingPathComponent("runnable")
        let link = folder.appendingPathComponent("link")
        let brokenLink = folder.appendingPathComponent("broken")
        for url in [plain, runnable] { try Data("#!/bin/sh\n".utf8).write(to: url) }
        try FileManager.default.setAttributes([.posixPermissions: 0o644], ofItemAtPath: plain.path)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: runnable.path)
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: runnable)
        try FileManager.default.createSymbolicLink(at: brokenLink, withDestinationURL: folder.appendingPathComponent("gone"))

        for rejected in [plain.path, folder.path, folder.appendingPathComponent("missing").path, brokenLink.path] {
            let adapter = RecordingConnection(info: JackinConnectionInfo(version: "0.9.0", schema: 3))
            let status = JackinConnectionStatus(provider: adapter)
            await status.runTest(with: JackinConnectionSettings(binaryPath: rejected, configDirectory: nil))
            guard case .failed = status.test else { return XCTFail("\(rejected) was accepted") }
            XCTAssertTrue(adapter.tested.isEmpty, rejected)
        }

        let adapter = RecordingConnection(info: JackinConnectionInfo(version: "0.9.0", schema: 3))
        let status = JackinConnectionStatus(provider: adapter)
        await status.runTest(with: JackinConnectionSettings(binaryPath: "  \(link.path)\n", configDirectory: " \(folder.path)/ "))
        XCTAssertEqual(adapter.tested.map(\.binaryPath), [runnable.path], "jackin runs the file that was checked, not the link")
        XCTAssertEqual(adapter.tested.map(\.configDirectory), [folder.path])
        await status.refresh(with: JackinConnectionSettings(binaryPath: link.path, configDirectory: nil))
        XCTAssertEqual(adapter.detectedWith.map(\.binaryPath), [runnable.path])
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
        XCTAssertEqual(defaults.string(forKey: "jackinusage.jackin.binaryPath"), "bin/jackin", "an invalid edit saves nothing and erases nothing")
        XCTAssertEqual(defaults.string(forKey: "jackinusage.jackin.configDirectory"), "config")
    }

    func testAnInvalidEditKeepsTheLastValidSavedValueUntilABlankOrValidOneReplacesIt() {
        let defaults = isolatedDefaults()
        let settings = JackinSettings(defaults: defaults)
        settings.configDirectory = "/Users/me/config"
        for typing in ["/Users/me/../", "config", "/Users/me/config/..", "~"] {
            settings.configDirectory = typing
            XCTAssertEqual(settings.configDirectory, typing, "the field shows what was typed")
            XCTAssertEqual(settings.connection.configDirectory, typing, "and the connection is validated, so it is rejected, not run")
            XCTAssertEqual(defaults.string(forKey: "jackinusage.jackin.configDirectory"), "/Users/me/config", typing)
            XCTAssertEqual(JackinSettings(defaults: defaults).configDirectory, "/Users/me/config", "a relaunch restores the last valid value")
        }
        settings.configDirectory = "/Users/me/other"
        XCTAssertEqual(defaults.string(forKey: "jackinusage.jackin.configDirectory"), "/Users/me/other")
        settings.configDirectory = ""
        XCTAssertNil(defaults.object(forKey: "jackinusage.jackin.configDirectory"), "blank still means Automatic")

        settings.binaryPath = "/opt/jackin/bin/jackin"
        settings.binaryPath = "jackin"
        XCTAssertEqual(defaults.string(forKey: "jackinusage.jackin.binaryPath"), "/opt/jackin/bin/jackin")
        settings.binaryPath = nil
        XCTAssertNil(defaults.object(forKey: "jackinusage.jackin.binaryPath"))
    }

    func testAFailedTestKeepsTheLastDetectedInfoAndReportsTheMessage() async {
        let found = JackinConnectionInfo(version: "0.9.0", schema: 3)
        let adapter = RecordingConnection(info: found, failure: "No such file")
        let status = JackinConnectionStatus(provider: adapter, resolveExecutable: { $0 })
        await status.refresh(with: JackinConnectionSettings(binaryPath: nil, configDirectory: nil))
        await status.runTest(with: JackinConnectionSettings(binaryPath: "/missing", configDirectory: nil))
        XCTAssertEqual(status.test, .failed("No such file"))
        XCTAssertEqual(status.info, found)
    }
}

private final class RecordingConnection: JackinConnectionProviding, @unchecked Sendable {
    private let info: JackinConnectionInfo
    private let failure: String?
    private let lock = NSLock()
    private var testCalls: [ValidatedJackinConnection] = []
    private var detectCalls: [ValidatedJackinConnection] = []

    init(info: JackinConnectionInfo, failure: String? = nil) {
        self.info = info
        self.failure = failure
    }

    var tested: [ValidatedJackinConnection] { lock.withLock { testCalls } }
    var detectedWith: [ValidatedJackinConnection] { lock.withLock { detectCalls } }

    func detected(_ connection: ValidatedJackinConnection) async -> JackinConnectionInfo? {
        lock.withLock { detectCalls.append(connection) }
        return info
    }

    func test(_ connection: ValidatedJackinConnection) async -> Result<JackinConnectionInfo, JackinConnectionFailure> {
        lock.withLock { testCalls.append(connection) }
        return failure.map { .failure(JackinConnectionFailure(message: $0)) } ?? .success(info)
    }
}
