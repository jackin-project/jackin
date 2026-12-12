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

        let missingDefaults = isolatedDefaults()
        let missingContainer = AppContainer(
            source: BannerSource(mode: .notInstalled),
            connection: BannerConnection(info: nil),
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

        let account = Account(kind: .claude, label: "never-read@example.invalid")
        let descriptor = account.provider.percent("session", "Session")
        for tab in [DashboardTab.priority, DashboardTab.allUsage] {
            let source = BannerSource(mode: .noUsageYet(account: account, descriptors: [descriptor]))
            let container = AppContainer(
                source: source,
                connection: BannerConnection(info: JackinConnectionInfo(version: "0.1.0", schema: 3)),
                defaults: isolatedDefaults()
            )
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

            source.mode = .ready(account: account, descriptors: [descriptor])
            try pressButton("Refresh", in: host)
            try await waitUntil { container.connectionState == .ready }
        }

        let noUsageFooterSource = BannerSource(mode: .noUsageYet(account: account, descriptors: [descriptor]))
        let noUsageFooterContainer = AppContainer(
            source: noUsageFooterSource,
            connection: BannerConnection(info: JackinConnectionInfo(version: "0.1.0", schema: 3)),
            defaults: isolatedDefaults()
        )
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

        let locatingContainer = AppContainer(
            source: BannerSource(mode: .emptyReady),
            connection: BannerConnection(info: nil),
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

        let emptyContainer = AppContainer(
            source: BannerSource(mode: .emptyReady),
            connection: BannerConnection(info: JackinConnectionInfo(version: "0.1.0", schema: 3)),
            defaults: isolatedDefaults()
        )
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
            let role = node.value(forKey: "accessibilityRole") as? String
            let label = node.value(forKey: "accessibilityLabel") as? String
                ?? node.value(forKey: "accessibilityTitle") as? String
            let isActionRole = role == NSAccessibility.Role.button.rawValue
                || role == NSAccessibility.Role.link.rawValue
            return isActionRole && label == title
        }
    }

    private func accessibilityTexts(in view: NSView) -> [String] {
        accessibilityNodes(in: view).compactMap { node in
            node.value(forKey: "accessibilityValue") as? String
                ?? node.value(forKey: "accessibilityLabel") as? String
                ?? node.value(forKey: "accessibilityTitle") as? String
        }
    }
}

private struct BannerConnection: JackinConnectionProviding {
    let info: JackinConnectionInfo?

    func detected(_ connection: ValidatedJackinConnection) async -> JackinConnectionInfo? { info }

    func test(_ connection: ValidatedJackinConnection) async -> Result<JackinConnectionInfo, JackinConnectionFailure> {
        guard let info else {
            return .failure(JackinConnectionFailure(kind: .notInstalled, message: "jackin binary not found."))
        }
        return .success(info)
    }
}

private final class BannerSource: UsageSource, @unchecked Sendable {
    enum Mode {
        case notInstalled
        case noUsageYet(account: Account, descriptors: [WidgetDescriptor])
        case ready(account: Account, descriptors: [WidgetDescriptor])
        case emptyReady
    }

    var mode: Mode

    init(mode: Mode) {
        self.mode = mode
    }

    func beginRefresh(using connection: ValidatedJackinConnection, force: Bool) async -> UsageSourceRefresh? {
        switch mode {
        case .notInstalled:
            return UsageSourceRefresh(
                hasAccounts: false,
                hasUsage: false,
                summary: nil,
                failure: JackinConnectionFailure(kind: .notInstalled, message: "jackin binary not found.")
            )
        case .noUsageYet:
            return UsageSourceRefresh(hasAccounts: true, hasUsage: false, summary: nil, failure: nil)
        case .ready:
            return UsageSourceRefresh(hasAccounts: true, hasUsage: true, summary: nil, failure: nil)
        case .emptyReady:
            return UsageSourceRefresh(hasAccounts: false, hasUsage: false, summary: nil, failure: nil)
        }
    }

    func accounts(using connection: ValidatedJackinConnection) async -> [Account] {
        switch mode {
        case .notInstalled, .emptyReady: []
        case .noUsageYet(let account, _), .ready(let account, _): [account]
        }
    }

    func descriptors(for account: Account, using connection: ValidatedJackinConnection) async -> [WidgetDescriptor] {
        switch mode {
        case .notInstalled, .emptyReady: []
        case .noUsageYet(_, let descriptors), .ready(_, let descriptors): descriptors
        }
    }

    func snapshot(for account: Account, using connection: ValidatedJackinConnection) async -> Result<ProviderSnapshot, RefreshFailure> {
        switch mode {
        case .notInstalled, .emptyReady:
            return .failure(RefreshFailure("No snapshot"))
        case .noUsageYet:
            return .success(ProviderSnapshot(provider: account.provider, plan: nil, lines: []))
        case .ready:
            return .success(ProviderSnapshot(provider: account.provider, plan: "Ultra", lines: [.percent("Session", 20)]))
        }
    }
}
