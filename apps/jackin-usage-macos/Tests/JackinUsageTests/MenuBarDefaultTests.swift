// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

@MainActor
final class MenuBarDefaultTests: XCTestCase {
    private let provider = Provider(id: "muse@1", kind: .muse)

    private func meter(_ key: String, windowSeconds: Int?) -> DashboardLine {
        var data = WidgetData(title: key, kind: .percent, used: 10, limit: 100)
        data.periodDurationMs = windowSeconds.map { $0 * 1000 }
        return DashboardLine(descriptor: provider.percent(key, LocalizedStringResource(stringLiteral: key)), data: data)
    }

    private func balance(_ key: String) -> DashboardLine {
        var data = WidgetData(title: key, kind: .dollars, used: 0, limit: nil)
        data.values = [MetricValue(number: 12, kind: .dollars)]
        let descriptor = provider.metric(key, LocalizedStringResource(stringLiteral: key), export: .init(key, kind: .balance, unit: "usd", source: .value(kind: .dollars)))
        return DashboardLine(descriptor: descriptor, data: data)
    }

    private func pick(_ lines: [DashboardLine]) -> String? { MenuBarDefault.pick(from: lines)?.id }

    func testTheShortestWindowWinsWhateverTheListOrder() {
        let session = meter("session", windowSeconds: 18_000)
        let weekly = meter("weekly", windowSeconds: 604_800)
        XCTAssertEqual(pick([weekly, session]), session.id)
        XCTAssertEqual(pick([session, weekly]), session.id)
    }

    func testEqualWindowsKeepTheOrderTheyAreGivenIn() {
        let weekly = meter("weekly", windowSeconds: 604_800)
        let fable = meter("fable", windowSeconds: 604_800)
        XCTAssertEqual(pick([weekly, fable]), weekly.id)
        XCTAssertEqual(pick([fable, weekly]), fable.id)
    }

    func testALimitWithAWindowBeatsOneWithout() {
        let extra = meter("extraUsage", windowSeconds: nil)
        let weekly = meter("weekly", windowSeconds: 604_800)
        XCTAssertEqual(pick([extra, weekly]), weekly.id)
        XCTAssertEqual(pick([extra, meter("other", windowSeconds: nil)]), extra.id, "no window anywhere: the first limit")
    }

    func testALimitBeatsABalance() {
        let credits = balance("credits")
        let weekly = meter("weekly", windowSeconds: 604_800)
        XCTAssertEqual(pick([credits, weekly]), weekly.id)
        XCTAssertEqual(pick([credits, meter("tokenPlan", windowSeconds: nil)]), "muse@1.tokenPlan")
    }

    func testAnAccountWithOnlyBalancesGetsItsFirstBalance() {
        XCTAssertEqual(pick([balance("platformCredits"), balance("other")]), "muse@1.platformCredits")
    }

    func testNothingToShowPicksNothing() {
        XCTAssertNil(MenuBarDefault.pick(from: []))
        var unreported = WidgetData(title: "Balance", kind: .dollars, used: 0, limit: nil)
        unreported.hasData = false
        let descriptor = provider.metric("balance", "Balance", export: .init("balance", kind: .balance, unit: "usd", source: .value(kind: .dollars)))
        XCTAssertNil(MenuBarDefault.pick(from: [DashboardLine(descriptor: descriptor, data: unreported)]))
    }
}
