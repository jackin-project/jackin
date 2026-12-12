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

        let missingCLI = try makeExternalJackinCLI(prefix: "banner-cli")
        let missingContainer = try makeConfiguredProcessContainer(
            cli: missingCLI,
            commitBinary: false,
            defaults: isolatedDefaults()
        )
        await missingContainer.readUsageNow()
        let (missingWindow, missingHost) = showDashboard(missingContainer)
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
            let cli = try makeExternalJackinCLI(prefix: "banner-cli", installScript: true, readStdout: noUsagePayload, refreshStdout: noUsagePayload)
            let container = try makeConfiguredProcessContainer(cli: cli, defaults: isolatedDefaults())
            container.popover.dashboardTab = tab
            await container.readUsageNow()

            let (window, host) = showDashboard(container)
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

        let noUsageFooterCLI = try makeExternalJackinCLI(prefix: "banner-cli", installScript: true, readStdout: noUsagePayload, refreshStdout: noUsagePayload)
        let noUsageFooterContainer = try makeConfiguredProcessContainer(cli: noUsageFooterCLI, defaults: isolatedDefaults())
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

        let locatingCLI = try makeExternalJackinCLI(prefix: "banner-cli")
        let locatingContainer = try makeConfiguredProcessContainer(
            cli: locatingCLI,
            commitBinary: false,
            defaults: isolatedDefaults()
        )
        let (locatingWindow, locatingHost) = showDashboard(locatingContainer)
        defer { locatingWindow.close() }
        try await waitUntil { self.accessibilityTexts(in: locatingHost).contains("Connecting to jackin…") }
        XCTAssertFalse(accessibilityTexts(in: locatingHost).contains("No Accounts"))

        let emptyPayload = #"{"schema":3,"generated_at":1800000000,"accounts":[],"spend_priority":[]}"#
        let emptyCLI = try makeExternalJackinCLI(prefix: "banner-cli", installScript: true, readStdout: emptyPayload, refreshStdout: emptyPayload)
        let emptyContainer = try makeConfiguredProcessContainer(cli: emptyCLI, defaults: isolatedDefaults())
        await emptyContainer.readUsageNow()
        let (emptyWindow, emptyHost) = showDashboard(emptyContainer)
        defer { emptyWindow.close() }
        try await waitUntil { self.accessibilityTexts(in: emptyHost).contains("No Accounts") }
        XCTAssertFalse(accessibilityTexts(in: emptyHost).contains("jackin not found"))
    }

    private func showDashboard(_ container: AppContainer) -> (NSWindow, NSView) {
        let view = DashboardContentView(
            reorderLift: .constant(nil),
            scrollPosition: .constant(ScrollPosition(edge: .top))
        )
        .frame(width: PanelMetrics.width)
        .jackinUsageEnvironment(container)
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
