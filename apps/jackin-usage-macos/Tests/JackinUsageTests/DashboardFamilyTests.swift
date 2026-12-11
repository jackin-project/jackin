// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

final class DashboardFamilyTests: XCTestCase {
    func testEveryMetricWithDataIsALineAndAccountsShareTheirProviderCard() {
        func provider(_ id: String) -> Provider {
            Provider(id: id, kind: .claude, accountLabel: id)
        }
        func data(_ title: String, hasData: Bool = true) -> WidgetData {
            var data = WidgetData(title: title, kind: .percent, used: 10, limit: 100)
            data.hasData = hasData
            return data
        }
        let samples = ["session": data("Session"), "fable": data("Fable"), "weekly": data("Weekly", hasData: false)]
        func descriptor(_ id: String) -> WidgetDescriptor {
            WidgetDescriptor(provider: Provider(id: "claude", kind: .claude), key: id, metricLabel: samples[id]!.title, sample: samples[id]!)
        }
        let groups = [
            ProviderMetrics(provider: provider("claude@1"), metrics: ["session", "fable", "weekly"].map(descriptor)),
            ProviderMetrics(provider: provider("claude@2"), metrics: [descriptor("fable")]),
        ]
        let families = DashboardFamily.make(groups: groups) { DashboardLine(descriptor: $0, data: $0.sample) }
        XCTAssertEqual(families.map(\.id), ["claude"])
        XCTAssertEqual(families[0].accounts.map { $0.lines.map(\.descriptor.key) }, [["session", "fable"], ["fable"]])
    }

    func testEachCaptionNamesItsAccount() {
        func family(_ accounts: [Provider]) -> DashboardFamily {
            DashboardFamily(id: "codex", provider: accounts[0], accounts: accounts.map { DashboardAccount(provider: $0, lines: []) })
        }
        func codex(_ label: String?) -> Provider {
            Provider(id: "codex@\(label ?? "plain")", kind: .codex, accountLabel: label)
        }
        XCTAssertEqual(family([codex("Sunstory")]).accounts.map(\.name), ["Sunstory"])
        XCTAssertEqual(family([codex("Sunstory"), codex("sam@hey.com"), codex("Codex"), codex(nil)]).accounts.map(\.name),
                       ["Sunstory", "sam@hey.com", "Codex", "Codex"])
    }

    func testTheLimitResetsRowShowsOnlyWhileAResetIsAvailable() {
        func resets(_ count: Double) -> WidgetData {
            var data = WidgetData(title: "Rate Limit Resets", kind: .count, used: count, limit: nil)
            data.values = [MetricValue(number: count, kind: .count, label: "available")]
            data.showsResetExpiries = true
            return data
        }
        let weekly = WidgetData(title: "Weekly", kind: .percent, used: 10, limit: 100)
        func account(resetCount: Double) -> DashboardAccount {
            let samples = ["resets": resets(resetCount), "weekly": weekly]
            let group = ProviderMetrics(
                provider: Provider(id: "codex@1", kind: .codex),
                metrics: ["resets", "weekly"].map { WidgetDescriptor(provider: Provider(id: "codex", kind: .codex), key: $0, metricLabel: samples[$0]!.title, sample: samples[$0]!) }
            )
            return DashboardFamily.make(groups: [group]) { DashboardLine(descriptor: $0, data: $0.sample) }[0].accounts[0]
        }
        XCTAssertEqual(account(resetCount: 2).lines.map(\.descriptor.key), ["resets", "weekly"])
        XCTAssertEqual(account(resetCount: 0).lines.map(\.descriptor.key), ["weekly"])
    }

    func testASharedCardNeverCarriesAnAccountLabelInPrivacyMode() {
        func family(_ label: String, siblings: Bool = false) -> DashboardFamily {
            let provider = Provider(id: "codex@1", kind: .codex, accountLabel: label)
            let member = Provider(id: "codex@2", kind: .codex, accountLabel: label)
            let account = DashboardAccount(provider: provider, lines: [], members: siblings ? [DashboardAccount(provider: member, lines: [])] : [])
            return DashboardFamily(id: "codex", provider: provider, accounts: [account])
        }
        func labels(_ family: DashboardFamily) -> [String?] {
            [family.provider.accountLabel] + family.accounts.flatMap { [$0.provider.accountLabel] + $0.members.map(\.provider.accountLabel) }
        }

        for label in ["private@example.com", "Sunstory Studio"] {
            let shared = family(label, siblings: true).concealingLabels(under: .accounts, masksNames: true)
            XCTAssertEqual(labels(shared), Array(repeating: AccountConcealment.mask, count: 3), label)
            XCTAssertEqual(shared.accounts[0].name, AccountConcealment.mask)
            XCTAssertEqual(labels(family(label).concealingLabels(under: .accounts, masksNames: false)), [label, label], "the panel keeps its own blur")
        }
        XCTAssertEqual(labels(family("private@example.com").concealingLabels(under: .emails, masksNames: true)), [nil, nil])
        XCTAssertEqual(labels(family("Sunstory Studio").concealingLabels(under: .emails, masksNames: true)), ["Sunstory Studio", "Sunstory Studio"])
        XCTAssertEqual(labels(family("Sunstory Studio").concealingLabels(under: .off, masksNames: true)), ["Sunstory Studio", "Sunstory Studio"])
        XCTAssertEqual(labels(family("Codex").concealingLabels(under: .accounts, masksNames: true)), ["Codex", "Codex"], "a label that only repeats the provider is not an account name")
    }
}
