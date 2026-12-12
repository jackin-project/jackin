// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import AppKit
import SwiftUI
import XCTest
@testable import JackinUsage

@MainActor
final class ConnectionBannerCardTests: QuietWindowTestCase {
    func testContentReturnsNilForLocatingAndReady() {
        XCTAssertNil(ConnectionBannerCard.content(for: .locating))
        XCTAssertNil(ConnectionBannerCard.content(for: .ready))
    }

    func testBannerStatesRenderExpectedCopyAndTriggerActions() async throws {
        useAccessibilityTree()

        var copied: [String] = []
        var choseBinary = 0
        var openedSettings = 0
        var refreshed = 0

        let notInstalledView = ConnectionBannerCard(
            state: .notInstalled,
            copyCommand: { copied.append($0) },
            onChooseBinary: { choseBinary += 1 },
            onOpenSettings: { openedSettings += 1 }
        )
        .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
        let (notInstalledWindow, notInstalledHost) = show(notInstalledView)
        defer { notInstalledWindow.close() }
        try await waitUntil { self.accessibilityTexts(in: notInstalledHost).contains("jackin not found") }
        XCTAssertTrue(accessibilityTexts(in: notInstalledHost).contains("Install jackin or choose its binary to track usage."))
        try pressButton("Choose…", in: notInstalledHost)
        try pressButton("Copy install command", in: notInstalledHost)
        try pressButton("Open Settings", in: notInstalledHost)
        XCTAssertEqual(choseBinary, 1)
        XCTAssertEqual(copied, [ConnectionBannerCard.installCommand])
        XCTAssertEqual(openedSettings, 1)

        copied.removeAll()
        let updateCLIView = ConnectionBannerCard(
            state: .schemaMismatch(found: 2, expected: 3),
            copyCommand: { copied.append($0) },
            onRefresh: { refreshed += 1 }
        )
        .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
        let (updateCLIWindow, updateCLIHost) = show(updateCLIView)
        defer { updateCLIWindow.close() }
        try await waitUntil { self.accessibilityTexts(in: updateCLIHost).contains("Update jackin") }
        try pressButton("Copy update command", in: updateCLIHost)
        try pressButton("Retry", in: updateCLIHost)
        XCTAssertEqual(copied, [ConnectionBannerCard.installCommand])
        XCTAssertEqual(refreshed, 1)

        openedSettings = 0
        refreshed = 0
        let updateAppView = ConnectionBannerCard(
            state: .schemaMismatch(found: 4, expected: 3),
            onOpenSettings: { openedSettings += 1 },
            onRefresh: { refreshed += 1 }
        )
        .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
        let (updateAppWindow, updateAppHost) = show(updateAppView)
        defer { updateAppWindow.close() }
        try await waitUntil { self.accessibilityTexts(in: updateAppHost).contains("Update Jackin Usage") }
        try pressButton("Retry", in: updateAppHost)
        try pressButton("Open Settings", in: updateAppHost)
        XCTAssertEqual(refreshed, 1)
        XCTAssertEqual(openedSettings, 1)

        openedSettings = 0
        refreshed = 0
        let failingView = ConnectionBannerCard(
            state: .failing(message: "database is locked"),
            onOpenSettings: { openedSettings += 1 },
            onRefresh: { refreshed += 1 }
        )
        .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
        let (failingWindow, failingHost) = show(failingView)
        defer { failingWindow.close() }
        try await waitUntil { self.accessibilityTexts(in: failingHost).contains("Can't connect to jackin") }
        XCTAssertTrue(accessibilityTexts(in: failingHost).contains("database is locked"))
        try pressButton("Retry", in: failingHost)
        try pressButton("Open Settings", in: failingHost)
        XCTAssertEqual(refreshed, 1)
        XCTAssertEqual(openedSettings, 1)

        refreshed = 0
        let noUsageView = ConnectionBannerCard(
            state: .noUsageYet,
            isRefreshing: false,
            onRefresh: { refreshed += 1 }
        )
        .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
        let (noUsageWindow, noUsageHost) = show(noUsageView)
        defer { noUsageWindow.close() }
        try await waitUntil { self.accessibilityTexts(in: noUsageHost).contains("Nothing fetched yet") }
        try pressButton("Refresh", in: noUsageHost)
        XCTAssertEqual(refreshed, 1)

        let refreshingNoUsageView = ConnectionBannerCard(
            state: .noUsageYet,
            isRefreshing: true,
            onRefresh: { refreshed += 1 }
        )
        .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
        let (disabledWindow, disabledHost) = show(refreshingNoUsageView)
        defer { disabledWindow.close() }
        try await waitUntil { self.buttonNode("Refresh", in: disabledHost) != nil }
        let disabledButton = try XCTUnwrap(buttonNode("Refresh", in: disabledHost))
        XCTAssertEqual(disabledButton.value(forKey: "accessibilityEnabled") as? Bool, false)
    }

    func testDashboardContentViewRendersBannersAndHidesEmptyOrMetricStatesAppropriately() async throws {
        useAccessibilityTree()

        let missingCLI = try makeCLI()
        let missingSource = ProcessUsageSource(systemDirectories: [], baseEnvironment: missingCLI.environment)
        let missingDefaults = isolatedDefaults()
        let missingContainer = AppContainer(
            source: missingSource,
            detailsSource: missingSource,
            connection: missingSource,
            defaults: missingDefaults
        )
        await missingContainer.readUsageNow()
        let missingView = DashboardContentView(
            reorderLift: .constant(nil),
            scrollPosition: .constant(ScrollPosition(edge: .top))
        )
        .frame(width: PanelMetrics.width)
        .jackinUsageEnvironment(missingContainer)
        let (missingWindow, missingHost) = show(missingView)
        defer { missingWindow.close() }
        try await waitUntil { self.accessibilityTexts(in: missingHost).contains("jackin not found") }
        XCTAssertFalse(accessibilityTexts(in: missingHost).contains("No Accounts"))

        let accountID = "10000001-0000-4000-8000-000000000001"
        let noUsagePayload = """
        {"schema":3,"generated_at":1800000000,"accounts":[{"account":{"id":"\(accountID)","provider":"claude","label":"never-read@example.invalid"},"acquisition":"polled_api","freshness":"stale","stale":true,"outcome":{"state":"ok"},"usage":null}],"spend_priority":[]}
        """
        let readyPayload = """
        {"schema":3,"generated_at":1800000000,"accounts":[{"account":{"id":"\(accountID)","provider":"claude","label":"never-read@example.invalid"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1800000000,"outcome":{"state":"ok"},"usage":{"plan":"Ultra","resources":{"session":{"kind":"consumption","unit":"percent","used":20,"limit":100}}}}],"spend_priority":[]}
        """
        for tab in [DashboardTab.priority, DashboardTab.allUsage] {
            let cli = try makeCLI(installScript: true, readStdout: noUsagePayload, refreshStdout: noUsagePayload)
            let source = ProcessUsageSource(systemDirectories: [], baseEnvironment: cli.environment)
            let container = AppContainer(
                source: source,
                detailsSource: source,
                connection: source,
                defaults: isolatedDefaults()
            )
            try container.jackin.commitBinaryPath(cli.binaryURL.path)
            try container.jackin.commitConfigDirectory(cli.configDir.path)
            container.popover.dashboardTab = tab
            await container.readUsageNow()

            let view = DashboardContentView(
                reorderLift: .constant(nil),
                scrollPosition: .constant(ScrollPosition(edge: .top))
            )
            .frame(width: PanelMetrics.width)
            .jackinUsageEnvironment(container)
            let (window, host) = show(view)
            defer { window.close() }
            try await waitUntil { self.accessibilityTexts(in: host).contains("Nothing fetched yet") }
            let texts = accessibilityTexts(in: host)
            XCTAssertFalse(texts.contains("No Accounts"))
            XCTAssertFalse(texts.contains("Every metric is hidden. Turn them back on in Accounts."))
            XCTAssertFalse(texts.contains("Session"))

            try cli.writeReadStdout(readyPayload)
            try cli.writeRefreshStdout(readyPayload)
            try pressButton("Refresh", in: host)
            try await waitUntil { container.connectionState == .ready }
        }

        let noUsageFooterCLI = try makeCLI(installScript: true, readStdout: noUsagePayload, refreshStdout: noUsagePayload)
        let noUsageFooterSource = ProcessUsageSource(systemDirectories: [], baseEnvironment: noUsageFooterCLI.environment)
        let noUsageFooterContainer = AppContainer(
            source: noUsageFooterSource,
            detailsSource: noUsageFooterSource,
            connection: noUsageFooterSource,
            defaults: isolatedDefaults()
        )
        try noUsageFooterContainer.jackin.commitBinaryPath(noUsageFooterCLI.binaryURL.path)
        try noUsageFooterContainer.jackin.commitConfigDirectory(noUsageFooterCLI.configDir.path)
        noUsageFooterContainer.popover.dashboardTab = .allUsage
        await noUsageFooterContainer.readUsageNow()
        let footer = PopoverFooter(screen: .dashboard)
            .frame(width: PanelMetrics.width)
            .jackinUsageEnvironment(noUsageFooterContainer)
        let (footerWindow, footerHost) = show(footer)
        defer { footerWindow.close() }
        try await waitUntil { self.accessibilityTexts(in: footerHost).contains("Jackin Usage \(AppInfo.version)") }
        let footerTexts = accessibilityTexts(in: footerHost)
        XCTAssertFalse(footerTexts.contains("Customize Menu Bar"))
        XCTAssertFalse(footerTexts.contains { $0.hasPrefix("Next update in") })

        let locatingCLI = try makeCLI()
        let locatingSource = ProcessUsageSource(systemDirectories: [], baseEnvironment: locatingCLI.environment)
        let locatingContainer = AppContainer(
            source: locatingSource,
            detailsSource: locatingSource,
            connection: locatingSource,
            defaults: isolatedDefaults()
        )
        let locatingView = DashboardContentView(
            reorderLift: .constant(nil),
            scrollPosition: .constant(ScrollPosition(edge: .top))
        )
        .frame(width: PanelMetrics.width)
        .jackinUsageEnvironment(locatingContainer)
        let (locatingWindow, locatingHost) = show(locatingView)
        defer { locatingWindow.close() }
        try await waitUntil { self.accessibilityTexts(in: locatingHost).contains("Connecting to jackin…") }
        XCTAssertFalse(accessibilityTexts(in: locatingHost).contains("No Accounts"))

        let emptyPayload = #"{"schema":3,"generated_at":1800000000,"accounts":[],"spend_priority":[]}"#
        let emptyCLI = try makeCLI(installScript: true, readStdout: emptyPayload, refreshStdout: emptyPayload)
        let emptySource = ProcessUsageSource(systemDirectories: [], baseEnvironment: emptyCLI.environment)
        let emptyContainer = AppContainer(
            source: emptySource,
            detailsSource: emptySource,
            connection: emptySource,
            defaults: isolatedDefaults()
        )
        try emptyContainer.jackin.commitBinaryPath(emptyCLI.binaryURL.path)
        try emptyContainer.jackin.commitConfigDirectory(emptyCLI.configDir.path)
        await emptyContainer.readUsageNow()
        let emptyView = DashboardContentView(
            reorderLift: .constant(nil),
            scrollPosition: .constant(ScrollPosition(edge: .top))
        )
        .frame(width: PanelMetrics.width)
        .jackinUsageEnvironment(emptyContainer)
        let (emptyWindow, emptyHost) = show(emptyView)
        defer { emptyWindow.close() }
        try await waitUntil { self.accessibilityTexts(in: emptyHost).contains("No Accounts") }
        XCTAssertFalse(accessibilityTexts(in: emptyHost).contains("jackin not found"))
    }

    private func pressButton(_ title: String, in view: NSView) throws {
        let button = try XCTUnwrap(buttonNode(title, in: view), "Missing button \(title)")
        XCTAssertEqual((button as AnyObject).accessibilityPerformPress?(), true, title)
    }

    private func buttonNode(_ title: String, in view: NSView) -> NSObject? {
        accessibilityNodes(in: view).first { node in
            let role = accessibilityAttribute("accessibilityRole", on: node)
            let label = accessibilityAttribute("accessibilityLabel", on: node)
                ?? accessibilityAttribute("accessibilityTitle", on: node)
            let isActionRole = role == NSAccessibility.Role.button.rawValue
                || role == NSAccessibility.Role.link.rawValue
            return isActionRole && label == title
        }
    }

    private func accessibilityTexts(in view: NSView) -> [String] {
        accessibilityNodes(in: view).compactMap { node in
            accessibilityAttribute("accessibilityValue", on: node)
                ?? accessibilityAttribute("accessibilityLabel", on: node)
                ?? accessibilityAttribute("accessibilityTitle", on: node)
        }
    }

    private func accessibilityAttribute(_ key: String, on node: NSObject) -> String? {
        guard node.responds(to: NSSelectorFromString(key)) else { return nil }
        return node.value(forKey: key) as? String
    }

    private func makeCLI(
        installScript: Bool = false,
        readStdout: String = #"{"schema":3,"generated_at":1800000000,"accounts":[],"spend_priority":[]}"#,
        refreshStdout: String = #"{"schema":3,"generated_at":1800000000,"accounts":[],"spend_priority":[]}"#
    ) throws -> BannerExternalCLI {
        let cli = try BannerExternalCLI()
        addTeardownBlock { try? FileManager.default.removeItem(at: cli.rootDir) }
        try cli.writeReadStdout(readStdout)
        try cli.writeRefreshStdout(refreshStdout)
        if installScript {
            try cli.installBinary()
        }
        return cli
    }
}

private struct BannerExternalCLI {
    let rootDir: URL
    let homeDir: URL
    let configDir: URL
    let cacheDir: URL
    let stateDir: URL
    let binaryURL: URL

    init() throws {
        rootDir = FileManager.default.temporaryDirectory.appending(path: "banner-cli-\(UUID().uuidString)", directoryHint: .isDirectory)
        homeDir = rootDir.appending(path: "home", directoryHint: .isDirectory)
        configDir = rootDir.appending(path: "config", directoryHint: .isDirectory)
        cacheDir = rootDir.appending(path: "cache", directoryHint: .isDirectory)
        stateDir = rootDir.appending(path: "state", directoryHint: .isDirectory)
        let localBin = homeDir.appending(path: ".local/bin", directoryHint: .isDirectory)
        binaryURL = localBin.appending(path: "jackin", directoryHint: .notDirectory)

        try FileManager.default.createDirectory(at: rootDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        try FileManager.default.createDirectory(at: homeDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        try FileManager.default.createDirectory(at: homeDir.appending(path: ".local", directoryHint: .isDirectory), withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        try FileManager.default.createDirectory(at: cacheDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        try FileManager.default.createDirectory(at: stateDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        try FileManager.default.createDirectory(at: localBin, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
    }

    var environment: [String: String] {
        [
            "HOME": homeDir.path,
            "PATH": "/usr/bin:/bin",
            "SHELL": "/nonexistent",
            "XDG_CONFIG_HOME": configDir.path,
            "XDG_CACHE_HOME": cacheDir.path,
        ]
    }

    func writeReadStdout(_ json: String) throws {
        try Data(json.utf8).write(to: stateDir.appending(path: "read.stdout"))
    }

    func writeRefreshStdout(_ json: String) throws {
        try Data(json.utf8).write(to: stateDir.appending(path: "refresh.stdout"))
    }

    func installBinary() throws {
        let script = """
        #!/bin/sh
        if [ "$1" = "--version" ]; then
          echo "jackin 0.1.0 (50a6115a)"
          exit 0
        fi
        if [ "$1" = "usage" ] && [ "$2" = "refresh" ] && [ "$3" = "--json" ]; then
          cat "\(stateDir.appending(path: "refresh.stdout").path)"
          exit 0
        fi
        if [ "$1" = "usage" ] && [ "$2" = "--json" ]; then
          cat "\(stateDir.appending(path: "read.stdout").path)"
          exit 0
        fi
        exit 2
        """
        try Data(script.utf8).write(to: binaryURL)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: binaryURL.path)
    }
}
