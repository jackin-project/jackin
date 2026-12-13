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
        .animationReduction(true)
        let (notInstalledWindow, notInstalledHost) = show(notInstalledView)
        try await waitUntil { self.accessibilityTexts(in: notInstalledHost).contains("jackin not found") }
        XCTAssertTrue(accessibilityTexts(in: notInstalledHost).contains("Install jackin or choose its binary to track usage."))
        try pressButton("Choose…", in: notInstalledHost)
        try pressButton("Copy install command", in: notInstalledHost)
        try pressButton("Open Settings", in: notInstalledHost)
        notInstalledWindow.close()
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
        .animationReduction(true)
        let (updateCLIWindow, updateCLIHost) = show(updateCLIView)
        try await waitUntil { self.accessibilityTexts(in: updateCLIHost).contains("Update jackin") }
        try pressButton("Copy update command", in: updateCLIHost)
        try pressButton("Retry", in: updateCLIHost)
        updateCLIWindow.close()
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
        .animationReduction(true)
        let (updateAppWindow, updateAppHost) = show(updateAppView)
        try await waitUntil { self.accessibilityTexts(in: updateAppHost).contains("Update Jackin Usage") }
        try pressButton("Retry", in: updateAppHost)
        try pressButton("Open Settings", in: updateAppHost)
        updateAppWindow.close()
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
        .animationReduction(true)
        let (failingWindow, failingHost) = show(failingView)
        try await waitUntil { self.accessibilityTexts(in: failingHost).contains("Can't connect to jackin") }
        XCTAssertTrue(accessibilityTexts(in: failingHost).contains("database is locked"))
        try pressButton("Retry", in: failingHost)
        try pressButton("Open Settings", in: failingHost)
        failingWindow.close()
        XCTAssertEqual(refreshed, 1)
        XCTAssertEqual(openedSettings, 1)

        refreshed = 0
        let noUsageView = ConnectionBannerCard(
            state: .noUsageYet,
            isRefreshing: false,
            onRefresh: { refreshed += 1 }
        )
        .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
        .animationReduction(true)
        let (noUsageWindow, noUsageHost) = show(noUsageView)
        try await waitUntil { self.accessibilityTexts(in: noUsageHost).contains("Nothing fetched yet") }
        try pressButton("Refresh", in: noUsageHost)
        noUsageWindow.close()
        XCTAssertEqual(refreshed, 1)

        let refreshingNoUsageView = ConnectionBannerCard(
            state: .noUsageYet,
            isRefreshing: true,
            onRefresh: { refreshed += 1 }
        )
        .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
        .animationReduction(true)
        let (disabledWindow, disabledHost) = show(refreshingNoUsageView)
        try await waitUntil { self.buttonNode("Refresh", in: disabledHost) != nil }
        let disabledButton = try XCTUnwrap(buttonNode("Refresh", in: disabledHost))
        XCTAssertEqual(disabledButton.value(forKey: "accessibilityEnabled") as? Bool, false)
        disabledWindow.close()
    }

    func testDashboardContentViewRendersBannersAndHidesEmptyOrMetricStatesAppropriately() async throws {
        useAccessibilityTree()

        let missingConnection = StubConnection(.failure(JackinConnectionFailure(kind: .notInstalled, message: "jackin binary not found.")))
        let missingContainer = AppContainer(
            source: StubUsageSource(),
            connection: missingConnection,
            defaults: isolatedDefaults()
        )
        await missingContainer.readUsageNow()
        let (missingWindow, missingHost) = showDashboard(missingContainer)
        try await waitUntil { self.accessibilityTexts(in: missingHost).contains("jackin not found") }
        XCTAssertFalse(accessibilityTexts(in: missingHost).contains("No Accounts"))
        missingWindow.close()

        let account = Account(kind: .claude, label: "never-read@example.invalid")
        let descriptor = account.provider.percent("session", "Session")
        for tab in [DashboardTab.priority, DashboardTab.allUsage] {
            let hasUsageBox = TestSwitch(false)
            let source = StubUsageSource(
                accountList: [account],
                descriptorsByAccount: { _ in [descriptor] },
                snapshotForAccount: { _ in
                    hasUsageBox.value
                        ? .success(ProviderSnapshot(provider: account.provider, plan: "Ultra", lines: [.percent("Session", 20)]))
                        : .success(ProviderSnapshot(provider: account.provider, plan: nil, lines: []))
                },
                onBeginRefresh: { _, _ in
                    UsageSourceRefresh(hasAccounts: true, hasUsage: hasUsageBox.value, summary: nil, failure: nil)
                }
            )
            let container = AppContainer(
                source: source,
                connection: StubConnection(),
                defaults: isolatedDefaults()
            )
            container.popover.dashboardTab = tab
            await container.readUsageNow()

            let (window, host) = showDashboard(container)
            try await waitUntil { self.accessibilityTexts(in: host).contains("Nothing fetched yet") }
            let texts = accessibilityTexts(in: host)
            XCTAssertFalse(texts.contains("No Accounts"))
            XCTAssertFalse(texts.contains("Every metric is hidden. Turn them back on in Accounts."))
            XCTAssertFalse(texts.contains("Session"))

            hasUsageBox.value = true
            try pressButton("Refresh", in: host)
            try await waitUntil { container.connectionState == .ready }
            window.close()
        }

        let noUsageFooterSource = StubUsageSource(
            accountList: [account],
            descriptorsByAccount: { _ in [descriptor] },
            snapshotForAccount: { _ in .success(ProviderSnapshot(provider: account.provider, plan: nil, lines: [])) },
            onBeginRefresh: { _, _ in UsageSourceRefresh(hasAccounts: true, hasUsage: false, summary: nil, failure: nil) }
        )
        let noUsageFooterContainer = AppContainer(
            source: noUsageFooterSource,
            connection: StubConnection(),
            defaults: isolatedDefaults()
        )
        noUsageFooterContainer.popover.dashboardTab = .allUsage
        await noUsageFooterContainer.readUsageNow()
        let footer = PopoverFooter(screen: .dashboard)
            .frame(width: PanelMetrics.width)
            .jackinUsageEnvironment(noUsageFooterContainer)
            .animationReduction(true)
        let (footerWindow, footerHost) = show(footer)
        try await waitUntil { self.accessibilityTexts(in: footerHost).contains("Jackin Usage \(AppInfo.version)") }
        let footerTexts = accessibilityTexts(in: footerHost)
        XCTAssertFalse(footerTexts.contains("Customize Menu Bar"))
        XCTAssertFalse(footerTexts.contains { $0.hasPrefix("Next update in") })
        footerWindow.close()

        let locatingContainer = AppContainer(
            source: StubUsageSource(),
            connection: StubConnection(.failure(JackinConnectionFailure(kind: .notInstalled, message: "jackin binary not found."))),
            defaults: isolatedDefaults()
        )
        let (locatingWindow, locatingHost) = showDashboard(locatingContainer)
        try await waitUntil { self.accessibilityTexts(in: locatingHost).contains("Connecting to jackin…") }
        XCTAssertFalse(accessibilityTexts(in: locatingHost).contains("No Accounts"))
        locatingWindow.close()

        let emptyContainer = AppContainer(
            source: StubUsageSource(
                onBeginRefresh: { _, _ in UsageSourceRefresh(hasAccounts: false, hasUsage: false, summary: nil, failure: nil) }
            ),
            connection: StubConnection(),
            defaults: isolatedDefaults()
        )
        await emptyContainer.readUsageNow()
        let (emptyWindow, emptyHost) = showDashboard(emptyContainer)
        try await waitUntil { self.accessibilityTexts(in: emptyHost).contains("No Accounts") }
        XCTAssertFalse(accessibilityTexts(in: emptyHost).contains("jackin not found"))
        emptyWindow.close()

        let errorConnection = StubConnection(.failure(JackinConnectionFailure(kind: .notInstalled, message: "jackin binary not found.")))
        let errorFailure = TestSwitch<JackinConnectionFailure?>(JackinConnectionFailure(kind: .notInstalled, message: "jackin binary not found."))
        let errorSource = StubUsageSource(
            onBeginRefresh: { _, _ in
                UsageSourceRefresh(hasAccounts: false, hasUsage: false, summary: nil, failure: errorFailure.value)
            }
        )
        let errorContainer = AppContainer(
            source: errorSource,
            connection: errorConnection,
            defaults: isolatedDefaults()
        )
        await errorContainer.readUsageNow()
        let errorView = DashboardContentView(
            reorderLift: .constant(nil),
            scrollPosition: .constant(ScrollPosition(edge: .top)),
            chooseBinary: { completion in
                Task { @MainActor in
                    completion(URL(fileURLWithPath: "/nonexistent/invalid-jackin"))
                }
            }
        )
        .frame(width: PanelMetrics.width)
        .jackinUsageEnvironment(errorContainer)
        .animationReduction(true)
        let (errorWindow, errorHost) = show(errorView)
        try await waitUntil { self.buttonNode("Choose…", in: errorHost) != nil }
        try pressButton("Choose…", in: errorHost)
        let expectedPickerMessage = JackinConnectionFailure.binaryNotExecutable.message
        try await waitUntil { self.accessibilityTexts(in: errorHost).contains(expectedPickerMessage) }

        errorConnection.result = .success(JackinConnectionInfo(version: "0.1.0", schema: JackinWire.supportedSchema))
        errorFailure.value = JackinConnectionFailure(kind: .schemaMismatch(found: 2, expected: 3), message: "Update jackin")
        await errorContainer.readUsageNow()
        try await waitUntil { self.accessibilityTexts(in: errorHost).contains("Update jackin") }
        XCTAssertFalse(accessibilityTexts(in: errorHost).contains(expectedPickerMessage))

        errorFailure.value = JackinConnectionFailure(kind: .other, message: "daemon offline")
        await errorContainer.readUsageNow()
        try await waitUntil { self.accessibilityTexts(in: errorHost).contains("Can't connect to jackin") }
        XCTAssertFalse(accessibilityTexts(in: errorHost).contains(expectedPickerMessage))
        errorWindow.close()
    }

    func testFailedOnlyAccountWithNullUsageRendersFailureInsteadOfNothingFetchedYet() async throws {
        useAccessibilityTree()
        let overviewJSON = """
        {
          "schema": 3,
          "generated_at": 1797041087,
          "providers": [
            { "id": "claude", "name": "Claude", "status": "connected", "account_count": 1 }
          ],
          "accounts": [
            {
              "account": {
                "id": "10000001-0000-4000-8000-000000000001",
                "provider": "claude",
                "email": "failed-only@example.invalid",
                "email_source": "provider",
                "label": ""
              },
              "acquisition": "polled_api",
              "freshness": "never_read",
              "stale": true,
              "fetched_at": null,
              "expires_at": null,
              "outcome": {
                "state": "failed",
                "kind": "auth_required",
                "message": "Sign in expired",
                "recovery": "reconnect"
              },
              "usage": null
            }
          ],
          "spend_priority": []
        }
        """
        let dir = FileManager.default.temporaryDirectory.appending(
            path: "jackin-banner-\(UUID().uuidString)",
            directoryHint: .isDirectory
        )
        let configDir = dir.appending(path: "config", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        let binaryURL = dir.appending(path: "jackin", directoryHint: .notDirectory)
        try Data().write(to: binaryURL)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: binaryURL.path)

        let runner = JackinProcessRunner { _, arguments, _, _ in
            if arguments == ["--version"] {
                return JackinProcessResult(status: 0, stdout: Data("jackin 0.1.0 (50a6115a)\n".utf8), stderr: Data())
            }
            if arguments == ["usage", "--json"] || arguments == ["usage", "refresh", "--json"] {
                return JackinProcessResult(status: 0, stdout: Data(overviewJSON.utf8), stderr: Data())
            }
            return JackinProcessResult(status: 2, stdout: Data(), stderr: Data())
        }
        let source = ProcessUsageSource(
            runner: runner,
            systemDirectories: [],
            baseEnvironment: ["PATH": dir.path, "XDG_CONFIG_HOME": configDir.path]
        )

        for tab in [DashboardTab.priority, DashboardTab.allUsage] {
            let defaults = isolatedDefaults()
            defaults.set(binaryURL.path, forKey: JackinSettings.binaryPathKey)
            defaults.set(configDir.path, forKey: JackinSettings.configDirectoryKey)
            let container = AppContainer(
                source: source,
                connection: source,
                defaults: defaults
            )
            container.popover.dashboardTab = tab
            await container.readUsageNow()

            XCTAssertEqual(container.connectionState, .ready, "Failed-only accounts must not trigger .noUsageYet")
            let (window, host) = showDashboard(container)
            try await waitUntil { self.accessibilityTexts(in: host).contains { $0.contains("Sign in expired") } }
            let texts = accessibilityTexts(in: host)
            XCTAssertFalse(texts.contains("Nothing fetched yet"))
            XCTAssertTrue(texts.contains { $0.contains("Sign in expired") })
            window.close()
        }
    }

    private func showDashboard(_ container: AppContainer) -> (NSWindow, NSView) {
        let view = DashboardContentView(
            reorderLift: .constant(nil),
            scrollPosition: .constant(ScrollPosition(edge: .top))
        )
        .frame(width: PanelMetrics.width)
        .jackinUsageEnvironment(container)
        .animationReduction(true)
        return show(view)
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
}
