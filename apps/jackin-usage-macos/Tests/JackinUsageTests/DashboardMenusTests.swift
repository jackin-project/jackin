// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

@MainActor
final class DashboardMenusTests: XCTestCase {
    private let claude = Provider(id: "claude@1", kind: .claude, accountLabel: "Personal")

    private func commands(_ sections: DashboardMenus.Sections) -> [[DashboardCommand?]] {
        sections.map { $0.map(\.command) }
    }

    private var account: DashboardAccount { DashboardAccount(provider: claude, lines: []) }

    func testTheProviderMenuRefreshesManagesAndSharesEveryAccount() {
        let sole = DashboardMenus.provider(DashboardFamily(id: "claude", provider: claude, accounts: [account]))
        XCTAssertEqual(commands(sole), [[.refresh(["claude@1"])], [.manageAccounts], [.shareScreenshot(["claude@1"])]],
                       "a one-account card's header has the provider's menu too")

        let other = Provider(id: "claude@2", kind: .claude, accountLabel: "AM 1")
        let family = DashboardFamily(id: "claude", provider: claude, accounts: [account, DashboardAccount(provider: other, lines: [])])

        XCTAssertEqual(commands(DashboardMenus.provider(family)), [
            [.refresh(["claude@1", "claude@2"])],
            [.manageAccounts, .unifyAccounts(.claude, true)],
            [.shareScreenshot(["claude@1", "claude@2"])],
        ])
    }

    func testOnlyClaudeAndChatGPTCardsOfferUnifyMultipleAccounts() {
        func unifyItems(_ kind: ProviderKind) -> [DashboardMenuItem] {
            let accounts = (1...2).map { DashboardAccount(provider: Provider(id: "\(kind.rawValue)@\($0)", kind: kind, accountLabel: "\($0)"), lines: []) }
            return DashboardMenus.provider(DashboardFamily(id: kind.rawValue, provider: accounts[0].provider, accounts: accounts))
                .flatMap { $0 }.filter { $0.title == "Unify Multiple Accounts" }
        }
        XCTAssertEqual(unifyItems(.codex).map(\.command), [.unifyAccounts(.codex, true)])
        for kind in ProviderKind.allCases where kind != .claude && kind != .codex {
            XCTAssertEqual(unifyItems(kind), [], "\(kind.displayName) has no Unify Multiple Accounts")
        }
    }

    func testTheMenuBarShortcutReflectsSelectionAndIsSeparateFromHide() {
        let hide = DashboardMenuItem(title: "Hide", command: .hide(["claude@1.weekly"]), systemImage: "eye.slash")
        XCTAssertEqual(DashboardMenus.metric(["claude@1.weekly"], inMenuBar: false), [
            DashboardMenuItem(title: "Show in Menu Bar", command: .showInMenuBar(["claude@1.weekly"], true), isChecked: false), hide,
        ])
        XCTAssertEqual(DashboardMenus.metric(["claude@1.weekly"], inMenuBar: true), [
            DashboardMenuItem(title: "Show in Menu Bar", command: .showInMenuBar(["claude@1.weekly"], false), isChecked: true), hide,
        ])
    }

    func testTheAccountMenuKeepsItsActionsWhenShowingAStatus() {
        let menu = DashboardMenus.account(account, status: nil)
        XCTAssertEqual(commands(menu), [
            [.refresh(["claude@1"]), .editAccount("claude@1")],
            [.shareScreenshot(["claude@1"])],
        ])
        let message = "Couldn't refresh. Check your connection."
        XCTAssertEqual(DashboardMenus.account(account, status: message), [[DashboardMenuItem(title: message)]] + menu)
    }
}
