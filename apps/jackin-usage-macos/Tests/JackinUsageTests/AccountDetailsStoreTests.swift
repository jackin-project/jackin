// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import AppKit
import SwiftUI
import XCTest
@testable import JackinUsage

private actor Gate {
    private var isOpen = false
    private(set) var waiting = 0
    private var continuations: [CheckedContinuation<Void, Never>] = []

    func wait() async {
        if isOpen { return }
        waiting += 1
        await withCheckedContinuation { continuations.append($0) }
    }

    func open() {
        isOpen = true
        continuations.forEach { $0.resume() }
        continuations = []
    }
}

private func input(_ account: UUID, lines: [String] = [], history: HistoryInput? = nil, spend: PeriodSpendInput? = nil) -> JackinDetailsInput {
    JackinDetailsInput(account: account, lines: lines, resets: [], history: history, periodSpend: spend)
}

struct StubDetails: AccountDetailsProviding {
    let handler: @Sendable (UUID) async throws -> JackinDetailsInput

    func details(for account: UUID, using connection: ValidatedJackinConnection) async throws -> JackinDetailsInput {
        try await handler(account)
    }
}

@MainActor
final class AccountDetailsStoreTests: QuietWindowTestCase {
    private let asOf = Date(timeIntervalSince1970: 1_796_866_262)
    private let account = UUID(uuidString: "00000000-0000-4000-8000-000000000002")!

    private func makeStore(_ handler: @escaping @Sendable (UUID) async throws -> JackinDetailsInput) -> AccountDetailsStore {
        AccountDetailsStore(source: StubDetails(handler: handler), connection: { .success(.automatic) }, now: { [asOf] in asOf })
    }

    private func usage(_ concealment: AccountConcealment, labels: [String] = []) -> ConcealedUsage {
        let runtimes = labels.enumerated().map { index, label in
            StubRuntime(provider: Provider(id: "claude@\(index)", kind: .claude, accountLabel: label), descriptors: []) { _ in
                .failure(RefreshFailure(message: "", logMessage: ""))
            }
        }
        return WidgetDataStore(registry: .from(runtimes), providers: runtimes, defaults: isolatedDefaults()).concealed(under: concealment)
    }

    func testLoadedHistoryAndPeriodSpendReachTheRowsTheAccountPageRenders() async throws {
        let codex = Provider(id: "codex@00000002", kind: .codex)
        let openrouter = Provider(id: "openrouter@00000014", kind: .openrouter)
        let ranges = HistoryInput(
            today: HistoryRangeInput(observedDays: 1),
            yesterday: HistoryRangeInput(observedDays: 1, totals: ["tokens": 2_000, "turns": 7, "spend": 9], byModel: ["gpt-6": ["turns": 7]]),
            last30: HistoryRangeInput(observedDays: 30, totals: ["tokens": 90_000, "turns": 400])
        )
        let spend = PeriodSpendInput(today: ["spend": "0"], thisWeek: ["spend": "0.5"], thisMonth: ["spend": "1.25"])
        let ranged = account
        let store = makeStore { [ranged] id in id == ranged ? input(id, history: ranges) : input(id, spend: spend) }
        let other = UUID()
        XCTAssertEqual(store.historyRows(for: account, provider: codex).count, 0, "nothing renders before the details load")

        await store.load(account)
        await store.load(other)

        let tokenRows = store.historyRows(for: account, provider: codex)
        XCTAssertEqual(tokenRows.map(\.id), ["codex@00000002.history/today", "codex@00000002.history/yesterday", "codex@00000002.history/last30"])
        let last30 = try XCTUnwrap(tokenRows.last)
        XCTAssertEqual(last30.line.data.values.map(\.number), [90_000, 400])
        XCTAssertTrue(last30.line.data.hasData)
        XCTAssertNotNil(last30.breakdown)
        XCTAssertEqual(tokenRows[1].line.data.values.map(\.number), [2_000, 7], "range spend is never shown")

        let spendRows = store.historyRows(for: other, provider: openrouter)
        XCTAssertEqual(spendRows.map(\.line.descriptor.key), ["history/spendToday", "history/spendWeek", "history/spendMonth"])
        XCTAssertEqual(spendRows.map { $0.line.data.values.map(\.number) }, [[0], [0.5], [1.25]])
    }

    func testDetailsWithoutHistoryRenderNoRows() async {
        let store = makeStore { input($0, lines: ["Plan · Pro"]) }
        await store.load(account)
        XCTAssertEqual(store.lines(for: account, in: usage(.off)), ["Plan · Pro"])
        XCTAssertEqual(store.historyRows(for: account, provider: Provider(id: "codex@00000002", kind: .codex)).count, 0)
    }

    func testACancelledLoadReturnsToThePreviousPhaseWithoutAFailureFlash() async {
        let cancels = TestSwitch(false)
        let store = makeStore { id in
            if cancels.value { throw CancellationError() }
            return input(id, lines: ["loaded"])
        }
        let fresh = UUID()

        await store.load(account)
        cancels.value = true
        await store.load(account)
        await store.load(fresh)

        XCTAssertEqual(store.lines(for: account, in: usage(.off)), ["loaded"], "a loaded account keeps its details")
        XCTAssertNil(store.status(for: fresh), "an account that never loaded goes back to no phase, not failed")
    }

    func testAnOrdinaryFailureStillShowsTheMessage() async {
        struct Boom: LocalizedError { var errorDescription: String? { "boom" } }
        let store = makeStore { _ in throw Boom() }
        await store.load(account)
        XCTAssertEqual(store.status(for: account), .failed)
        XCTAssertEqual(store.failure(for: account, in: usage(.off)), "boom")
    }

    func testPrivacyModeScrubsLabelsAndAddressesOutOfTheFailureAndTheDetailLines() async {
        struct Leaky: LocalizedError { var errorDescription: String? { "jackin could not read Müller@x.com (Work) in the network" } }
        let failing = makeStore { _ in throw Leaky() }
        await failing.load(account)
        let privacy = usage(.accounts, labels: ["work"])
        XCTAssertEqual(failing.failure(for: account, in: privacy), "jackin could not read \(AccountConcealment.mask) (\(AccountConcealment.mask)) in the network")
        XCTAssertEqual(failing.failure(for: account, in: usage(.off)), "jackin could not read Müller@x.com (Work) in the network")
        XCTAssertNil(failing.failure(for: UUID(), in: privacy), "an account with no failed load has no error text")

        let loaded = makeStore { id in input(id, lines: ["Signed in as me@x.com", "Work plan"]) }
        await loaded.load(account)
        XCTAssertNil(loaded.failure(for: account, in: privacy))
        XCTAssertEqual(loaded.lines(for: account, in: privacy), ["Signed in as \(AccountConcealment.mask)", "\(AccountConcealment.mask) plan"])
        XCTAssertEqual(loaded.lines(for: account, in: usage(.off)), ["Signed in as me@x.com", "Work plan"])
    }

    func testALoadThatFinishesAfterPruneDoesNotReinsertTheAccount() async {
        let gate = Gate()
        let store = makeStore { id in
            await gate.wait()
            return input(id, lines: ["late"])
        }
        let task = Task { await store.load(account) }
        var waiting = 0
        for _ in 0..<200 where waiting == 0 {
            waiting = await gate.waiting
            if waiting == 0 { try? await Task.sleep(for: .milliseconds(10)) }
        }
        XCTAssertEqual(waiting, 1, "the load is suspended in the source")
        XCTAssertEqual(store.status(for: account), .loading)

        store.prune(keeping: [])
        await gate.open()
        await task.value

        XCTAssertNil(store.status(for: account))
    }

    func testAnInvalidatedAccountReloadsOnceTheNextTimeStaleAccountsAreReloaded() async {
        let calls = TestSwitch(0)
        let store = makeStore { id in
            calls.value += 1
            return input(id, lines: ["call \(calls.value)"])
        }
        await store.load(account)
        await store.reloadStale()
        XCTAssertEqual(calls.value, 1, "nothing is stale after a fresh load")

        store.invalidate(account)
        await store.reloadStale()
        XCTAssertEqual(store.lines(for: account, in: usage(.off)), ["call 2"])
        await store.reloadStale()
        XCTAssertEqual(calls.value, 2, "the reload clears the stale mark")
    }

    func testAPrunedAccountIsNeverReloaded() async {
        let calls = TestSwitch(0)
        let store = makeStore { id in
            calls.value += 1
            return input(id)
        }
        await store.load(account)
        store.invalidate(account)
        store.prune(keeping: [])
        await store.reloadStale()
        XCTAssertEqual(calls.value, 1)
        XCTAssertNil(store.status(for: account))
    }

    func testStartingATerminalActionMarksThatAccountStaleInTheContainer() async {
        let first = Account(kind: .claude, label: "Personal")
        let second = Account(kind: .codex, label: "Work")
        let calls = TestSwitch<[UUID]>([])
        let container = AppContainer(
            source: StubUsageSource.percentLimits(accounts: [first, second]),
            detailsSource: StubDetails { id in
                calls.value += [id]
                return input(id)
            },
            defaults: isolatedDefaults()
        )
        await container.syncAccounts()
        await container.details.load(first.id)
        await container.details.load(second.id)
        calls.value = []

        container.terminalRunner.didOpen(.connect(.claude))
        await container.details.reloadStale()
        XCTAssertEqual(calls.value, [], "connecting adds an account, it does not change a loaded one")

        container.terminalRunner.didOpen(.redeem(providerID: first.cardID, reset: 1))
        await container.details.reloadStale()
        XCTAssertEqual(calls.value, [first.id])
    }

    func testExtraUsageCapReachesAccountDetailsStoreAndAccountDetailViewOnlyWhenPresent() async throws {
        useAccessibilityTree()

        let dir = FileManager.default.temporaryDirectory.appending(path: "jackin-details-test-\(UUID().uuidString)", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }

        func renderTexts(
            lines: [String],
            capLimit: Double? = nil,
            accountLabel: String = "Personal",
            hideForScreenShare: Bool = false
        ) async throws -> [String] {
            let accountID = "30000001-0000-4000-8000-000000000001"
            let capField = capLimit.map { "\"extraUsageCap\": { \"limit\": \($0), \"unit\": \"usd\" }," } ?? ""
            let detailsLines = (try? String(data: JSONSerialization.data(withJSONObject: lines), encoding: .utf8)) ?? "[]"
            let overviewJSON = """
            {
              "schema": 3,
              "generated_at": 1797041087,
              "providers": [
                { "id": "grok", "name": "Grok", "status": "connected", "account_count": 1 }
              ],
              "spend_priority": [],
              "accounts": [
                {
                  "account": { "id": "\(accountID)", "provider": "grok", "label": "\(accountLabel)" },
                  "acquisition": "polled_api",
                  "freshness": "fresh",
                  "stale": false,
                  "fetched_at": 1797040900,
                  "outcome": { "state": "ok" },
                  "usage": {
                    "plan": "SuperGrok",
                    \(capField)
                    "resources": {
                      "weekly": { "kind": "consumption", "unit": "percent", "used": 10, "limit": 100 }
                    }
                  }
                }
              ]
            }
            """
            let detailsJSON = """
            {
              "schema": 3,
              "generated_at": 1797041087,
              "accounts": [
                {
                  "account": { "id": "\(accountID)", "provider": "grok", "label": "\(accountLabel)" },
                  "acquisition": "polled_api",
                  "freshness": "fresh",
                  "stale": false,
                  "fetched_at": 1797040900,
                  "outcome": { "state": "ok" },
                  "details": \(detailsLines),
                  "usage": {
                    "plan": "SuperGrok",
                    \(capField)
                    "resources": {
                      "weekly": { "kind": "consumption", "unit": "percent", "used": 10, "limit": 100 }
                    }
                  }
                }
              ]
            }
            """
            let overviewFile = dir.appending(path: "overview-\(UUID().uuidString).json", directoryHint: .notDirectory)
            let detailsFile = dir.appending(path: "details-\(UUID().uuidString).json", directoryHint: .notDirectory)
            try Data(overviewJSON.utf8).write(to: overviewFile)
            try Data(detailsJSON.utf8).write(to: detailsFile)

            let executable = dir.appending(path: "jackin-\(UUID().uuidString)", directoryHint: .notDirectory)
            let script = """
            #!/bin/sh
            case "$1" in
              --version)
                echo "jackin 0.1.0"
                exit 0
                ;;
              usage)
                if [ "$2" = "details" ]; then
                  cat "\(detailsFile.path)"
                else
                  cat "\(overviewFile.path)"
                fi
                exit 0
                ;;
            esac
            exit 1
            """
            try Data(script.utf8).write(to: executable)
            try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)

            let defaults = isolatedDefaults()
            defaults.set(executable.path, forKey: JackinSettings.binaryPathKey)
            defaults.set(dir.path, forKey: JackinSettings.configDirectoryKey)
            if hideForScreenShare {
                defaults.set(true, forKey: HideFromScreenShareSetting.key)
            }
            let source = ProcessUsageSource()
            let container = AppContainer(
                source: source,
                detailsSource: source,
                connection: source,
                defaults: defaults
            )
            await container.syncAccounts()
            let grok = try XCTUnwrap(container.accounts.first { $0.kind == .grok })
            XCTAssertNil(container.details.extraUsageCap(for: grok.id, in: container.dataStore.concealed))
            let view = AccountDetailView(
                providerID: grok.cardID,
                reorderLift: .constant(nil),
                frameStore: ReorderFrameStore()
            )
            .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
            .jackinUsageEnvironment(container)
            let (window, host) = show(view)
            defer { window.close() }
            try await waitUntil { container.details.status(for: grok.id) == .loaded }
            let expectedCap = capLimit.map { limit -> String in
                let raw = JackinDetails.formatCapLimit(limit: limit, unit: "usd") ?? ""
                return hideForScreenShare ? container.dataStore.concealed.scrub(raw) : raw
            }
            XCTAssertEqual(container.details.extraUsageCap(for: grok.id, in: container.dataStore.concealed), expectedCap)
            if hideForScreenShare, let limit = capLimit {
                XCTAssertEqual(
                    container.details.extraUsageCap(for: grok.id, in: container.dataStore.concealed(under: .off)),
                    JackinDetails.formatCapLimit(limit: limit, unit: "usd")
                )
            }
            let expectedAnchor = expectedCap.map { "Pay-as-you-go cap: \($0)" } ?? (lines.first ?? "Weekly")
            try await waitUntil {
                accessibilityNodes(in: host).contains { node in
                    let text = node.value(forKey: "accessibilityValue") as? String
                        ?? node.value(forKey: "accessibilityLabel") as? String
                    return text == expectedAnchor
                }
            }
            if capLimit != nil && lines.contains("Tier: Pro") {
                XCTAssertEqual(container.details.lines(for: grok.id, in: container.dataStore.concealed), ["Tier: Pro"])
            }
            return accessibilityNodes(in: host).compactMap { node in
                node.value(forKey: "accessibilityValue") as? String
                    ?? node.value(forKey: "accessibilityLabel") as? String
            }
        }

        let emptyLinesWithCap = try await renderTexts(lines: [], capLimit: 50)
        XCTAssertTrue(emptyLinesWithCap.contains("Pay-as-you-go cap: $50"), "\(emptyLinesWithCap)")

        let mixedWithCap = try await renderTexts(lines: ["Extra usage cap · 50 USD", "Tier: Pro"], capLimit: 50)
        XCTAssertTrue(mixedWithCap.contains("Tier: Pro"), "\(mixedWithCap)")
        XCTAssertEqual(
            mixedWithCap.filter { $0 == "Pay-as-you-go cap: $50" }.count,
            mixedWithCap.filter { $0 == "Tier: Pro" }.count,
            "\(mixedWithCap)"
        )
        XCTAssertFalse(mixedWithCap.contains { $0.localizedCaseInsensitiveContains("Extra usage cap") }, "\(mixedWithCap)")

        let concealedWithCap = try await renderTexts(lines: [], capLimit: 75.5, accountLabel: "75.50", hideForScreenShare: true)
        XCTAssertTrue(concealedWithCap.contains("Pay-as-you-go cap: $\(AccountConcealment.mask)"), "\(concealedWithCap)")
        XCTAssertFalse(concealedWithCap.contains { $0.contains("75.50") }, "\(concealedWithCap)")

        let withoutCap = try await renderTexts(lines: ["Tier: Pro"], capLimit: nil)
        XCTAssertTrue(withoutCap.contains("Tier: Pro"), "\(withoutCap)")
        XCTAssertFalse(withoutCap.contains { $0.localizedCaseInsensitiveContains("Pay-as-you-go cap") }, "\(withoutCap)")
    }

    func testNoticeAccountsSurfaceInformationalNoticeWithoutRetryAcrossDashboardAndAccountDetails() async throws {
        let grokID = "50000001-0000-4000-8000-000000000001"
        let museID = "50000002-0000-4000-8000-000000000002"
        let opencodeID = "50000003-0000-4000-8000-000000000003"
        let zaiID = "50000004-0000-4000-8000-000000000004"

        let overviewJSON = """
        {
          "schema": 3,
          "generated_at": 1797041087,
          "providers": [
            { "id": "grok", "name": "Grok", "status": "connected", "account_count": 1 },
            { "id": "muse", "name": "Muse", "status": "connected", "account_count": 1 },
            { "id": "opencode", "name": "OpenCode", "status": "connected", "account_count": 1 },
            { "id": "zai", "name": "Z.AI", "status": "connected", "account_count": 1 }
          ],
          "spend_priority": [],
          "accounts": [
            {
              "account": { "id": "\(grokID)", "provider": "grok", "label": "Grok Team Secret" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "usage": {
                "plan": "Team",
                "notice": "Grok team accounts have no personal quota for Grok Team Secret.",
                "resources": {}
              }
            },
            {
              "account": { "id": "\(museID)", "provider": "muse", "label": "muse@example.com" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "usage": {
                "notice": "No Muse Code subscription on this account.",
                "resources": {}
              }
            },
            {
              "account": { "id": "\(opencodeID)", "provider": "opencode", "label": "oc@example.com" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "usage": {
                "notice": "No OpenCode Go subscription on this account.",
                "resources": {}
              }
            },
            {
              "account": { "id": "\(zaiID)", "provider": "zai", "label": "zai@example.com" },
              "acquisition": "polled_api",
              "freshness": "never_read",
              "stale": true,
              "outcome": {
                "state": "failed",
                "kind": "limitation",
                "message": "no active GLM Coding Plan",
                "retry_at": 1797044500,
                "recovery": "retry_or_wait"
              },
              "usage": null
            }
          ]
        }
        """
        let detailsJSON = """
        {
          "schema": 3,
          "generated_at": 1797041087,
          "accounts": [
            {
              "account": { "id": "\(grokID)", "provider": "grok", "label": "Grok Team Secret" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "details": [
                "Plan · Team",
                "Grok team accounts have no personal quota for Grok Team Secret."
              ],
              "usage": {
                "plan": "Team",
                "notice": "Grok team accounts have no personal quota for Grok Team Secret.",
                "resources": {}
              }
            },
            {
              "account": { "id": "\(museID)", "provider": "muse", "label": "muse@example.com" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "details": [
                "No Muse Code subscription on this account."
              ],
              "usage": {
                "notice": "No Muse Code subscription on this account.",
                "resources": {}
              }
            },
            {
              "account": { "id": "\(opencodeID)", "provider": "opencode", "label": "oc@example.com" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "details": [
                "No OpenCode Go subscription on this account."
              ],
              "usage": {
                "notice": "No OpenCode Go subscription on this account.",
                "resources": {}
              }
            },
            {
              "account": { "id": "\(zaiID)", "provider": "zai", "label": "zai@example.com" },
              "acquisition": "polled_api",
              "freshness": "never_read",
              "stale": true,
              "outcome": {
                "state": "failed",
                "kind": "limitation",
                "message": "no active GLM Coding Plan",
                "retry_at": 1797044500,
                "recovery": "retry_or_wait"
              },
              "details": [
                "no active GLM Coding Plan"
              ],
              "usage": null
            }
          ]
        }
        """

        let container = try makeFixtureContainer(prefix: "jackin-notice", overviewJSON: overviewJSON, detailsJSON: detailsJSON)

        let grok = try XCTUnwrap(container.accounts.first { $0.kind == .grok })
        let muse = try XCTUnwrap(container.accounts.first { $0.kind == .muse })
        let opencode = try XCTUnwrap(container.accounts.first { $0.kind == .opencode })
        let zai = try XCTUnwrap(container.accounts.first { $0.kind == .zai })

        XCTAssertEqual(Set(container.layout.displayGroups.map(\.id)), Set([grok.cardID, muse.cardID, opencode.cardID, zai.cardID]))
        XCTAssertEqual(container.dataStore.concealed.plan(for: grok.cardID), "Team")

        let board = container.dataStore.concealed.priorityBoard(in: container.layout.displayGroups, now: Date(timeIntervalSince1970: 1_797_041_087))
        XCTAssertEqual(board.needsAttention.map(\.provider.id), [zai.cardID])
        XCTAssertEqual(Set(board.notes.map(\.provider.id)), Set([grok.cardID, muse.cardID, opencode.cardID]))
        XCTAssertTrue(board.notes.allSatisfy { $0.attention.action == nil && !$0.attention.countsAsAttention })

        let noticesOnlyBoard = container.dataStore.concealed.priorityBoard(
            in: container.layout.displayGroups.filter { $0.id != zai.cardID },
            now: Date(timeIntervalSince1970: 1_797_041_087)
        )
        XCTAssertEqual(noticesOnlyBoard.summary, .noReportedLimits)
        XCTAssertTrue(noticesOnlyBoard.needsAttention.isEmpty)

        let grokTexts = try await detailAccessibilityTexts(in: container, for: grok)
        XCTAssertEqual(
            container.details.lines(for: grok.id, in: container.dataStore.concealed),
            ["Plan · Team"]
        )
        XCTAssertEqual(
            container.details.notice(for: grok.id, in: container.dataStore.concealed),
            "Grok team accounts have no personal quota for Grok Team Secret."
        )
        XCTAssertTrue(grokTexts.contains("Team"), "\(grokTexts)")
        XCTAssertTrue(grokTexts.contains("Plan · Team"), "\(grokTexts)")
        XCTAssertTrue(grokTexts.contains("Grok team accounts have no personal quota for Grok Team Secret."), "\(grokTexts)")
        XCTAssertFalse(grokTexts.contains("Retry"), "\(grokTexts)")

        let museTexts = try await detailAccessibilityTexts(in: container, for: muse)
        XCTAssertTrue(container.details.lines(for: muse.id, in: container.dataStore.concealed).isEmpty)
        XCTAssertTrue(museTexts.contains("No Muse Code subscription on this account."), "\(museTexts)")
        XCTAssertFalse(museTexts.contains("Details"), "\(museTexts)")
        XCTAssertFalse(museTexts.contains("Retry"), "\(museTexts)")

        let opencodeTexts = try await detailAccessibilityTexts(in: container, for: opencode)
        XCTAssertTrue(container.details.lines(for: opencode.id, in: container.dataStore.concealed).isEmpty)
        XCTAssertTrue(opencodeTexts.contains("No OpenCode Go subscription on this account."), "\(opencodeTexts)")
        XCTAssertFalse(opencodeTexts.contains("Details"), "\(opencodeTexts)")
        XCTAssertFalse(opencodeTexts.contains("Retry"), "\(opencodeTexts)")

        let zaiTexts = try await detailAccessibilityTexts(in: container, for: zai)
        XCTAssertTrue(zaiTexts.contains("no active GLM Coding Plan"), "\(zaiTexts)")
        XCTAssertTrue(zaiTexts.contains("Retry"), "\(zaiTexts)")

        let listView = WidgetGroupedListView(reorderLift: .constant(nil))
            .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
            .jackinUsageEnvironment(container)
        let (listWindow, listHost) = show(listView)
        defer { listWindow.close() }
        try await waitUntil {
            let texts = accessibilityNodes(in: listHost).compactMap {
                $0.value(forKey: "accessibilityValue") as? String ?? $0.value(forKey: "accessibilityLabel") as? String
            }
            return texts.contains("No Muse Code subscription on this account.")
                && texts.contains("No OpenCode Go subscription on this account.")
                && texts.contains("Grok team accounts have no personal quota for Grok Team Secret.")
        }

        container.hideFromScreenShare.isEnabled = true
        let maskedNotice = "Grok team accounts have no personal quota for \(AccountConcealment.mask)."
        let maskedBoard = container.dataStore.concealed.priorityBoard(in: container.layout.displayGroups, now: Date(timeIntervalSince1970: 1_797_041_087))
        let maskedGrokNote = try XCTUnwrap(maskedBoard.notes.first { $0.provider.id == grok.cardID })
        XCTAssertEqual(maskedGrokNote.attention.lines(now: Date(timeIntervalSince1970: 1_797_041_087)), [maskedNotice])
        let maskedTexts = try await detailAccessibilityTexts(in: container, for: grok)
        XCTAssertTrue(maskedTexts.contains(maskedNotice), "\(maskedTexts)")
        XCTAssertFalse(maskedTexts.contains { $0.contains("Grok Team Secret") }, "\(maskedTexts)")

        let maskedListView = WidgetGroupedListView(reorderLift: .constant(nil))
            .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
            .jackinUsageEnvironment(container)
        let (maskedListWindow, maskedListHost) = show(maskedListView)
        defer { maskedListWindow.close() }
        try await waitUntil {
            let texts = accessibilityNodes(in: maskedListHost).compactMap {
                $0.value(forKey: "accessibilityValue") as? String ?? $0.value(forKey: "accessibilityLabel") as? String
            }
            return texts.contains(maskedNotice)
                && !texts.contains("Grok team accounts have no personal quota for Grok Team Secret.")
        }
    }

    func testAccountDetailViewFallsBackToDetailsNoticeWhenHealthMissingAndShowsCachedNoticeAlongsideFailure() async throws {
        let fallbackID = UUID(uuidString: "70000001-0000-4000-8000-000000000001")!
        let failedID = UUID(uuidString: "70000002-0000-4000-8000-000000000002")!

        let overviewJSON = """
        {
          "schema": 3,
          "generated_at": 1797041087,
          "accounts": [
            {
              "account": { "id": "\(fallbackID)", "provider": "grok", "label": "grokfallback" },
              "acquisition": "polled_api",
              "freshness": "never_read",
              "stale": false,
              "outcome": { "state": "ok" },
              "usage": null
            },
            {
              "account": { "id": "\(failedID)", "provider": "muse", "label": "museretry" },
              "acquisition": "polled_api",
              "freshness": "stale",
              "stale": true,
              "fetched_at": 1797040900,
              "outcome": {
                "state": "failed",
                "kind": "network",
                "message": "Network error",
                "recovery": "retry_or_wait"
              },
              "usage": null
            }
          ]
        }
        """

        let detailsJSON = """
        {
          "schema": 3,
          "generated_at": 1797041087,
          "accounts": [
            {
              "account": { "id": "\(fallbackID)", "provider": "grok", "label": "grokfallback" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "details": [
                "Grok team accounts have no personal quota."
              ],
              "usage": {
                "notice": "Grok team accounts have no personal quota.",
                "resources": {}
              }
            },
            {
              "account": { "id": "\(failedID)", "provider": "muse", "label": "museretry" },
              "acquisition": "polled_api",
              "freshness": "stale",
              "stale": true,
              "fetched_at": 1797040900,
              "outcome": {
                "state": "failed",
                "kind": "network",
                "message": "Network error",
                "recovery": "retry_or_wait"
              },
              "details": [
                "No Muse Code subscription on this account."
              ],
              "usage": {
                "notice": "No Muse Code subscription on this account.",
                "resources": {}
              }
            }
          ]
        }
        """

        let container = try makeFixtureContainer(prefix: "jackin-branches", overviewJSON: overviewJSON, detailsJSON: detailsJSON)

        let fallbackAccount = try XCTUnwrap(container.accounts.first { $0.id == fallbackID })
        let failedAccount = try XCTUnwrap(container.accounts.first { $0.id == failedID })
        XCTAssertNil(container.dataStore.concealed.health(for: fallbackAccount.cardID).flatMap { AccountAttention.make($0, now: Date()) })

        let fallbackTexts = try await detailAccessibilityTexts(in: container, for: fallbackAccount) {
            $0.contains("Grok team accounts have no personal quota.")
        }
        XCTAssertTrue(fallbackTexts.contains("Grok team accounts have no personal quota."), "\(fallbackTexts)")
        XCTAssertFalse(fallbackTexts.contains("Details"), "\(fallbackTexts)")
        XCTAssertFalse(fallbackTexts.contains("Retry"), "\(fallbackTexts)")

        let failedTexts = try await detailAccessibilityTexts(in: container, for: failedAccount) {
            $0.contains("Network error") && $0.contains("No Muse Code subscription on this account.")
        }
        XCTAssertTrue(failedTexts.contains("Network error"), "\(failedTexts)")
        XCTAssertTrue(failedTexts.contains("Retry"), "\(failedTexts)")
        XCTAssertTrue(failedTexts.contains("Details"), "\(failedTexts)")
        XCTAssertTrue(failedTexts.contains("No Muse Code subscription on this account."), "\(failedTexts)")
    }

    func testUnifiedNoticeMemberDoesNotMaskSubsequentFailedMemberInGroupedList() async throws {
        let noticeID = UUID(uuidString: "80000001-0000-4000-8000-000000000001")!
        let failedID = UUID(uuidString: "80000002-0000-4000-8000-000000000002")!

        let overviewJSON = """
        {
          "schema": 3,
          "generated_at": 1797041087,
          "accounts": [
            {
              "account": { "id": "\(noticeID)", "provider": "grok", "label": "teamnotice" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "usage": {
                "plan": "Team",
                "notice": "Grok team accounts have no personal quota.",
                "resources": {}
              }
            },
            {
              "account": { "id": "\(failedID)", "provider": "grok", "label": "brokenwork" },
              "acquisition": "polled_api",
              "freshness": "never_read",
              "stale": true,
              "outcome": {
                "state": "failed",
                "kind": "network",
                "message": "Network error",
                "recovery": "retry_or_wait"
              },
              "usage": null
            }
          ]
        }
        """

        let container = try makeFixtureContainer(prefix: "jackin-unified", overviewJSON: overviewJSON)
        XCTAssertTrue(container.layout.setUnifiesAccounts(true, of: .grok))

        let failedAccount = try XCTUnwrap(container.accounts.first { $0.id == failedID })
        let view = WidgetGroupedListView(reorderLift: .constant(nil))
            .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
            .jackinUsageEnvironment(container)
        let (window, host) = show(view)
        defer { window.close() }

        var warningButton: NSObject?
        try await waitUntil {
            warningButton = accessibilityNodes(in: host).first { node in
                (node.value(forKey: "accessibilityRole") as? String) == NSAccessibility.Role.button.rawValue
                    && (node.value(forKey: "accessibilityLabel") as? String) == "Network error"
            }
            return warningButton != nil
        }

        let button = try XCTUnwrap(warningButton)
        XCTAssertEqual((button as AnyObject).accessibilityPerformPress?(), true)
        XCTAssertEqual(container.popover.screen, .accounts)
        XCTAssertEqual(container.popover.customizeProviderID, failedAccount.cardID)
    }

    private func makeFixtureContainer(
        prefix: String,
        overviewJSON: String,
        detailsJSON: String? = nil
    ) throws -> AppContainer {
        useAccessibilityTree()
        let mapped = try ProcessUsageSource.decodeOverviewResult(
            JackinProcessResult(status: 0, stdout: Data(overviewJSON.utf8), stderr: Data())
        ).get()

        let defaults = isolatedDefaults()
        defaults.set("/nonexistent/\(prefix)-isolated", forKey: JackinSettings.binaryPathKey)
        let source = ProcessUsageSource()
        let container = AppContainer(source: source, detailsSource: source, connection: source, defaults: defaults)
        container.applyOverview(mapped)

        if let detailsJSON {
            let detailsData = Data(detailsJSON.utf8)
            for account in mapped.accounts {
                let input = try ProcessUsageSource.decodeDetailsResult(
                    JackinProcessResult(status: 0, stdout: detailsData, stderr: Data()),
                    for: account.id
                )
                container.details.apply(input)
            }
        }
        return container
    }

    private func detailAccessibilityTexts(
        in container: AppContainer,
        for account: Account,
        matching ready: @escaping ([String]) -> Bool = { _ in true }
    ) async throws -> [String] {
        let view = AccountDetailView(
            providerID: account.cardID,
            reorderLift: .constant(nil),
            frameStore: ReorderFrameStore()
        )
        .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
        .jackinUsageEnvironment(container)
        let (window, host) = show(view)
        defer { window.close() }
        var captured: [String] = []
        try await waitUntil {
            guard container.details.status(for: account.id) == .loaded else { return false }
            let texts = accessibilityNodes(in: host).compactMap {
                $0.value(forKey: "accessibilityValue") as? String ?? $0.value(forKey: "accessibilityLabel") as? String
            }
            guard ready(texts) else { return false }
            captured = texts
            return true
        }
        return captured
    }

    func testOpenRouterActivityReachesAccountDetailsStoreAndAccountDetailViewForManagementKeysOnly() async throws {
        useAccessibilityTree()
        defer { HoverPopoverState.dismissAll() }

        let nowTimestamp = 1_797_041_087.0
        let todayDate = Date(timeIntervalSince1970: nowTimestamp)
        let todayKey = "2026-12-12"
        let yesterdayKey = "2026-12-11"
        let twoDaysAgoKey = "2026-12-10"
        let accountID = "10000014-0000-4000-8000-000000000014"

        func runOpenRouter(activityJSON: String?, keyType: String) async throws -> (
            texts: [String], accessibilityTexts: [String], rows: [AccountHistoryRow]
        ) {
            let activityField = activityJSON.map { "\"activity\": \($0)," } ?? ""
            let overviewJSON = """
            {
              "schema": 3,
              "generated_at": \(Int(nowTimestamp)),
              "providers": [{ "id": "openrouter", "name": "OpenRouter", "status": "connected", "account_count": 1 }],
              "spend_priority": [],
              "accounts": [{
                "account": { "id": "\(accountID)", "provider": "openrouter", "label": "OpenRouter Account" },
                "acquisition": "polled_api",
                "freshness": "fresh",
                "stale": false,
                "fetched_at": \(Int(nowTimestamp)),
                "outcome": { "state": "ok" },
                "usage": {
                  "plan": "Pay-as-you-go",
                  "key_type": "\(keyType)",
                  "resources": { "balance": { "kind": "balance", "unit": "usd", "available": "19.95" } }
                }
              }]
            }
            """
            let detailsJSON = """
            {
              "schema": 3,
              "generated_at": \(Int(nowTimestamp)),
              "accounts": [{
                "account": { "id": "\(accountID)", "provider": "openrouter", "label": "OpenRouter Account" },
                "acquisition": "polled_api",
                "freshness": "fresh",
                "stale": false,
                "fetched_at": \(Int(nowTimestamp)),
                "outcome": { "state": "ok" },
                "details": ["Plan · Pay-as-you-go", "Activity · \(yesterdayKey) · spend 0.85 · tokens 31000"],
                "usage": {
                  "plan": "Pay-as-you-go",
                  "key_type": "\(keyType)",
                  "resources": { "balance": { "kind": "balance", "unit": "usd", "available": "19.95" } },
                  \(activityField)
                  "period_spend": {
                    "today": { "spend": "0.45", "byokSpend": "0.05" },
                    "thisWeek": { "spend": "4.20", "byokSpend": "0.10" },
                    "thisMonth": { "spend": "18.75", "byokSpend": "0.25" }
                  }
                }
              }]
            }
            """
            let mappedOverview = JackinMapper.mapOverview(
                try JSONDecoder().decode(JackinWireOverview.self, from: Data(overviewJSON.utf8))
            )
            let detailsData = Data(detailsJSON.utf8)
            let source = StubUsageSource(
                accountList: mappedOverview.accounts,
                descriptorsByAccount: { mappedOverview.descriptors(for: $0) },
                snapshotForAccount: { mappedOverview.snapshot(for: $0) }
            )
            let container = AppContainer(
                source: source,
                detailsSource: StubDetails { id in
                    try ProcessUsageSource.decodeDetailsResult(
                        JackinProcessResult(status: 0, stdout: detailsData, stderr: Data()),
                        for: id
                    )
                },
                defaults: isolatedDefaults(),
                now: { todayDate }
            )
            await container.syncAccounts()
            let openrouter = try XCTUnwrap(container.accounts.first { $0.kind == .openrouter })
            let view = AccountDetailView(
                providerID: openrouter.cardID,
                reorderLift: .constant(nil),
                frameStore: ReorderFrameStore()
            )
            .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
            .jackinUsageEnvironment(container)
            .animationReduction(true)
            let (_, host) = show(view)
            try await waitUntil { container.details.status(for: openrouter.id) == .loaded }
            func labels() -> [String] {
                accessibilityNodes(in: host).flatMap { node in
                    ["accessibilityLabel", "accessibilityValue", "accessibilityTitle"].compactMap { key in
                        guard node.responds(to: NSSelectorFromString(key)) else { return nil }
                        return (node.value(forKey: key) as? String).flatMap { $0.isEmpty ? nil : $0 }
                    }
                }
            }
            try await waitUntil { labels().contains("Plan · Pay-as-you-go") }
            let accessibilityTexts = labels()
            let renderer = ImageRenderer(
                content: view
                    .padding(8)
                    .background(Color.white)
                    .environment(\.colorScheme, .light)
            )
            renderer.scale = 4
            let ocrLines = try recognizedLines(in: try XCTUnwrap(renderer.cgImage), usesLanguageCorrection: false)
            return (accessibilityTexts + ocrLines, accessibilityTexts, container.details.historyRows(for: openrouter.id, provider: openrouter.provider))
        }

        let managementActivity = """
        {
          "as_of": "\(todayKey)",
          "expected_days": 30,
          "observed_days": 2,
          "days": {
            "\(twoDaysAgoKey)": {
              "totals": { "spend": "1.10", "byokSpend": "0.10", "tokens": 42000 },
              "by_model": { "anthropic/claude-sonnet-4.5": { "spend": "1.10", "tokens": 42000 } }
            },
            "\(yesterdayKey)": {
              "totals": { "spend": "0.85", "byokSpend": "0.05", "tokens": 36000 },
              "by_model": { "openai/gpt-5.4": { "spend": "0.85", "tokens": 36000 } }
            }
          },
          "yesterday": {
            "observedDays": 1,
            "expectedDays": 1,
            "totals": { "spend": "0.85", "byokSpend": "0.05", "tokens": 36000 },
            "by_model": { "openai/gpt-5.4": { "spend": "0.85", "tokens": 36000 } }
          },
          "prior30Days": { "spend": "1.95", "byokSpend": "0.15", "tokens": 78000 }
        }
        """
        let management = try await runOpenRouter(activityJSON: managementActivity, keyType: "management")
        XCTAssertEqual(management.rows.map(\.line.descriptor.key), [
            "history/spendToday", "history/yesterday", "history/spendWeek", "history/spendMonth", "history/prior30",
        ])
        XCTAssertEqual(management.rows[1].line.data.values.map(\.number), [0.85, 36_000])
        XCTAssertEqual(management.rows[4].line.data.values.map(\.number), [1.95, 78_000])
        XCTAssertTrue(management.rows.allSatisfy { $0.breakdown != nil })
        XCTAssertEqual(management.rows[4].breakdown?.modelFigures, [.cost, .tokens])
        XCTAssertTrue(management.texts.contains { $0.contains("Yesterday") }, "\(management.texts)")
        XCTAssertTrue(management.texts.contains { $0.contains("Prior 30 Days") }, "\(management.texts)")
        XCTAssertTrue(management.accessibilityTexts.contains { $0.contains("$0.85") && $0.contains("36K") }, "\(management.accessibilityTexts)")
        XCTAssertTrue(management.accessibilityTexts.contains { $0.contains("$1.95") && $0.contains("78K") }, "\(management.accessibilityTexts)")
        XCTAssertTrue(management.texts.contains { $0.contains("$0.85") && $0.contains("36K") }, "\(management.texts)")
        XCTAssertTrue(management.texts.contains { $0.contains("$1.95") && $0.contains("78K") }, "\(management.texts)")

        let standard = try await runOpenRouter(activityJSON: "null", keyType: "standard")
        XCTAssertEqual(standard.rows.map(\.line.descriptor.key), [
            "history/spendToday", "history/spendWeek", "history/spendMonth",
        ])
        XCTAssertFalse(standard.texts.contains { $0.contains("Yesterday") }, "\(standard.texts)")
        XCTAssertFalse(standard.texts.contains { $0.contains("Prior 30 Days") }, "\(standard.texts)")

        let stale = try await runOpenRouter(activityJSON: managementActivity.replacingOccurrences(of: "\"\(todayKey)\"", with: "\"\(yesterdayKey)\""), keyType: "management")
        XCTAssertEqual(stale.rows.map(\.line.descriptor.key), [
            "history/spendToday", "history/spendWeek", "history/spendMonth",
        ])
        XCTAssertFalse(stale.texts.contains { $0.contains("Yesterday") }, "\(stale.texts)")
        XCTAssertFalse(stale.texts.contains { $0.contains("Prior 30 Days") }, "\(stale.texts)")
        XCTAssertTrue(stale.texts.contains("Plan · Pay-as-you-go"), "\(stale.texts)")
    }

    func testOpenRouterKeyTypeReachesAccountDetailsStoreAndAccountDetailView() async throws {
        useAccessibilityTree()

        let nowDate = Date(timeIntervalSince1970: 1_797_041_087)
        let accountID = "10000014-0000-4000-8000-000000000014"

        func runKeyType(
            keyTypeJSON: String?,
            details: [String],
            accountLabel: String = "OpenRouter Account",
            hideForScreenShare: Bool = false
        ) async throws -> (
            texts: [String],
            concealedKeyType: String?,
            revealedKeyType: String?
        ) {
            let keyTypeField = keyTypeJSON.map { "\"key_type\": \($0)," } ?? ""
            let detailsJSON = String(decoding: try JSONSerialization.data(withJSONObject: details), as: UTF8.self)
            let overviewJSON = """
            {
              "schema": 3,
              "generated_at": 1797041087,
              "providers": [{ "id": "openrouter", "name": "OpenRouter", "status": "connected", "account_count": 1 }],
              "spend_priority": [],
              "accounts": [{
                "account": { "id": "\(accountID)", "provider": "openrouter", "label": "\(accountLabel)" },
                "acquisition": "polled_api",
                "freshness": "fresh",
                "stale": false,
                "fetched_at": 1797041087,
                "outcome": { "state": "ok" },
                "usage": {
                  "plan": "Pay-as-you-go",
                  \(keyTypeField)
                  "resources": { "balance": { "kind": "balance", "unit": "usd", "available": "19.95" } }
                }
              }]
            }
            """
            let detailsDocumentJSON = """
            {
              "schema": 3,
              "generated_at": 1797041087,
              "accounts": [{
                "account": { "id": "\(accountID)", "provider": "openrouter", "label": "\(accountLabel)" },
                "acquisition": "polled_api",
                "freshness": "fresh",
                "stale": false,
                "fetched_at": 1797041087,
                "outcome": { "state": "ok" },
                "details": \(detailsJSON),
                "usage": {
                  "plan": "Pay-as-you-go",
                  \(keyTypeField)
                  "resources": { "balance": { "kind": "balance", "unit": "usd", "available": "19.95" } }
                }
              }]
            }
            """
            let mappedOverview = JackinMapper.mapOverview(
                try JSONDecoder().decode(JackinWireOverview.self, from: Data(overviewJSON.utf8))
            )
            let detailsData = Data(detailsDocumentJSON.utf8)
            let source = StubUsageSource(
                accountList: mappedOverview.accounts,
                descriptorsByAccount: { mappedOverview.descriptors(for: $0) },
                snapshotForAccount: { mappedOverview.snapshot(for: $0) }
            )
            let defaults = isolatedDefaults()
            if hideForScreenShare {
                defaults.set(true, forKey: HideFromScreenShareSetting.key)
            }
            let container = AppContainer(
                source: source,
                detailsSource: StubDetails { id in
                    try ProcessUsageSource.decodeDetailsResult(
                        JackinProcessResult(status: 0, stdout: detailsData, stderr: Data()),
                        for: id
                    )
                },
                defaults: defaults,
                now: { nowDate }
            )
            await container.syncAccounts()
            let openrouter = try XCTUnwrap(container.accounts.first { $0.kind == .openrouter })
            XCTAssertNil(container.details.keyType(for: openrouter.id, in: container.dataStore.concealed))

            let view = AccountDetailView(
                providerID: openrouter.cardID,
                reorderLift: .constant(nil),
                frameStore: ReorderFrameStore()
            )
            .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
            .jackinUsageEnvironment(container)
            .animationReduction(true)
            let (window, host) = show(view)
            defer { window.close() }
            try await waitUntil { container.details.status(for: openrouter.id) == .loaded }

            func renderedTexts() -> [String] {
                accessibilityNodes(in: host).compactMap { node in
                    node.value(forKey: "accessibilityValue") as? String
                        ?? node.value(forKey: "accessibilityLabel") as? String
                }
            }

            try await waitUntil { renderedTexts().contains("Tier: Pro") }
            return (
                renderedTexts(),
                container.details.keyType(for: openrouter.id, in: container.dataStore.concealed),
                container.details.keyType(for: openrouter.id, in: container.dataStore.concealed(under: .off))
            )
        }

        let management = try await runKeyType(
            keyTypeJSON: "\"management\"",
            details: ["Key type · management", "Tier: Pro"]
        )
        XCTAssertEqual(management.concealedKeyType, "Management")
        XCTAssertTrue(management.texts.contains("Key type: Management"), "\(management.texts)")
        XCTAssertEqual(
            management.texts.filter { $0 == "Key type: Management" }.count,
            management.texts.filter { $0 == "Tier: Pro" }.count,
            "\(management.texts)"
        )
        XCTAssertFalse(management.texts.contains("Key type · management"), "\(management.texts)")

        let standard = try await runKeyType(
            keyTypeJSON: "\"standard\"",
            details: [
                "Key type · standard",
                "Workspace balance and activity history require a management key.",
                "Tier: Pro",
            ]
        )
        XCTAssertEqual(standard.concealedKeyType, "Standard")
        XCTAssertTrue(standard.texts.contains("Key type: Standard"), "\(standard.texts)")
        XCTAssertTrue(
            standard.texts.contains("Workspace balance and activity history require a management key."),
            "\(standard.texts)"
        )
        XCTAssertFalse(standard.texts.contains("Key type · standard"), "\(standard.texts)")

        for invalidKeyType in [nil, "\"enterprise\""] as [String?] {
            let omitted = try await runKeyType(keyTypeJSON: invalidKeyType, details: ["Tier: Pro"])
            XCTAssertNil(omitted.concealedKeyType)
            XCTAssertTrue(omitted.texts.contains("Tier: Pro"), "\(omitted.texts)")
            XCTAssertFalse(omitted.texts.contains { $0.contains("Key type:") }, "\(omitted.texts)")
        }

        let concealed = try await runKeyType(
            keyTypeJSON: "\"standard\"",
            details: ["Key type · standard", "Tier: Pro"],
            accountLabel: "Standard",
            hideForScreenShare: true
        )
        XCTAssertEqual(concealed.concealedKeyType, AccountConcealment.mask)
        XCTAssertEqual(concealed.revealedKeyType, "Standard")
        XCTAssertTrue(concealed.texts.contains("Key type: \(AccountConcealment.mask)"), "\(concealed.texts)")
        XCTAssertFalse(concealed.texts.contains { $0.contains("Standard") }, "\(concealed.texts)")
    }
}
