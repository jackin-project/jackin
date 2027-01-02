// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

struct JackinRefreshSummary: Equatable, Sendable {
    let total: Int
    let refreshed: Int
    let skipped: Int
    let failed: Int
    let hubsFailed: Int

    var isAlreadyUpToDate: Bool {
        total > 0 && refreshed == 0 && failed == 0 && hubsFailed == 0
    }
}

struct JackinMappedOverview: Sendable {
    let generatedAt: Date
    let hasUsage: Bool
    let hasFailures: Bool
    let accounts: [Account]
    let descriptorsByCardID: [String: [WidgetDescriptor]]
    let snapshotsByCardID: [String: Result<ProviderSnapshot, RefreshFailure>]
    let healthByCardID: [String: AccountHealth]
    let spendFirst: SpendFirst
    let summary: JackinRefreshSummary?
    let providerNames: [String: String]

    func descriptors(for account: Account) -> [WidgetDescriptor] {
        descriptorsByCardID[account.cardID] ?? []
    }

    func snapshot(for account: Account) -> Result<ProviderSnapshot, RefreshFailure> {
        snapshotsByCardID[account.cardID] ?? .failure(RefreshFailure("No snapshot available."))
    }
}

enum JackinMapper {
    private static let knownTitles: [(key: String, title: String)] = [
        ("session", "Session"),
        ("weekly", "Weekly"),
        ("monthly", "Monthly"),
        ("sonnet", "Sonnet"),
        ("fable", "Fable"),
        ("spark", "Spark"),
        ("sparkWeekly", "Spark Weekly"),
        ("creditLimit", "Credit Limit"),
        ("general/interval", "General 5h"),
        ("general/weekly", "General weekly"),
        ("gemini-5h", "Gemini 5h"),
        ("gemini-weekly", "Gemini Weekly"),
        ("gemini-argon-wtu-weekly", "Argon Weekly"),
        ("3p-5h", "Other 5h"),
        ("3p-weekly", "Other Weekly"),
        ("tokenPlan", "Token Plan"),
        ("freeRequests", "Free Requests"),
        ("webSearches", "Web Searches"),
        ("extraUsage", "Extra usage spent"),
        ("balance", "Balance"),
        ("keyLimit", "Key Limit"),
        ("budget", "Budget"),
        ("credits", "Credits"),
        ("prepaidCredits", "Prepaid credits"),
        ("platformCredits", "Platform credits"),
        ("cloudCredits", "Cloud credits"),
        ("freeTrial", "Free trial"),
        ("rateLimitResets", "Rate Limit Resets"),
    ]

    private static let prepaidPrefix = "prepaidCredits/"
    private static let startsOnFirstUseKeys: Set<String> = [
        "claude:session",
        "antigravity:gemini-5h",
        "antigravity:3p-5h",
        "muse:session",
        "opencode:session",
    ]

    static func startsOnFirstUse(provider: String, key: String) -> Bool {
        startsOnFirstUseKeys.contains("\(provider):\(key)")
    }

    static func mapOverview(
        _ overview: JackinWireOverview,
        fallbackProviderNames: [String: String] = [:]
    ) -> JackinMappedOverview {
        var providerNames = fallbackProviderNames
        for provider in overview.providers {
            providerNames[provider.id] = provider.name
        }
        let generatedAt = overview.generatedAt.map { Date(timeIntervalSince1970: $0) } ?? Date()
        let hasUsage = overview.accounts.contains { $0.usage != nil }
        let hasFailures = overview.accounts.contains { $0.outcome?.state == "failed" }

        var accounts: [Account] = []
        var descriptorsByCardID: [String: [WidgetDescriptor]] = [:]
        var snapshotsByCardID: [String: Result<ProviderSnapshot, RefreshFailure>] = [:]
        var healthByCardID: [String: AccountHealth] = [:]
        var uuidByRawID: [String: UUID] = [:]

        for entry in overview.accounts {
            let kind = providerKind(entry.account.provider)
            let id = accountUUID(raw: entry.account.id, provider: entry.account.provider)
            uuidByRawID[entry.account.id] = id
            let customName = kind == .other ? (providerNames[entry.account.provider] ?? humanise(entry.account.provider)) : nil
            let account = Account(
                id: id,
                kind: kind,
                rawProviderSlug: entry.account.provider,
                label: accountDisplayLabel(entry.account),
                customProviderName: customName
            )
            accounts.append(account)

            let provider = account.provider
            let mapped = mapEntry(entry, provider: provider, fallbackTimestamp: generatedAt)
            descriptorsByCardID[account.cardID] = mapped.descriptors
            snapshotsByCardID[account.cardID] = mapped.snapshot
            healthByCardID[account.cardID] = mapped.health
        }

        let spendRows: [SpendFirstRow] = overview.spendPriority.map { row in
            let uuid = uuidByRawID[row.accountId]
                ?? UUID(uuidString: row.accountId)
                ?? JackinWire.deterministicID(provider: row.provider, id: row.accountId)
            let steps = (row.steps ?? []).map { step in
                SpendFirstRow.Step(
                    spendable: step.spendable,
                    deadline: step.deadline,
                    deadlineAt: Date(timeIntervalSince1970: step.deadlineAt),
                    recommendation: step.recommendation
                )
            }
            return SpendFirstRow(
                rank: row.rank,
                parallelCount: row.parallelCount,
                account: uuid,
                providerName: row.provider,
                accountLabel: row.account,
                spendable: row.spendable,
                deadline: row.deadline,
                deadlineAt: Date(timeIntervalSince1970: row.deadlineAt),
                run: row.run,
                recommendation: row.recommendation,
                steps: steps,
                start: Self.mapSpendStart(row),
                spare: row.spare ?? false,
                isExpected: row.expectedReset?.sets(deadlineAt: row.deadlineAt) ?? false
            )
        }

        let summary = overview.summary.map {
            JackinRefreshSummary(
                total: $0.total,
                refreshed: $0.refreshed,
                skipped: $0.skipped,
                failed: $0.failed,
                hubsFailed: $0.hubsFailed
            )
        }

        return JackinMappedOverview(
            generatedAt: generatedAt,
            hasUsage: hasUsage,
            hasFailures: hasFailures,
            accounts: accounts,
            descriptorsByCardID: descriptorsByCardID,
            snapshotsByCardID: snapshotsByCardID,
            healthByCardID: healthByCardID,
            spendFirst: SpendFirst(spendRows),
            summary: summary,
            providerNames: providerNames
        )
    }

    static func mapDetails(_ document: JackinWireDetailsDocument, for targetID: UUID) throws -> JackinDetailsInput {
        guard let entry = document.accounts.first(where: {
            targetID == accountUUID(raw: $0.account.id, provider: $0.account.provider)
        }) else {
            throw AccountDetailsUnavailable()
        }
        let grants = entry.usage?.resets ?? []
        let resets: [ResetGrantInput] = grants.enumerated().compactMap { index, grant in
            guard let expires = grant.expiresAt, expires > 0 else { return nil }
            return ResetGrantInput(
                number: grant.number ?? (index + 1),
                kind: grant.kind ?? "reset",
                expiresAt: Date(timeIntervalSince1970: expires),
                usable: grant.usable ?? false,
                remaining: grant.remaining ?? 0,
                clears: grant.clears ?? [],
                givesBackWeekly: grant.givesBackWeekly ?? false
            )
        }
        let periodSpend = entry.usage?.periodSpend.map { spend in
            PeriodSpendInput(
                today: stringMap(spend.today),
                thisWeek: stringMap(spend.thisWeek),
                thisMonth: stringMap(spend.thisMonth)
            )
        }
        let history = entry.usage?.history?.ranges.map { ranges in
            HistoryInput(
                today: historyRange(ranges.today),
                yesterday: historyRange(ranges.yesterday),
                last30: historyRange(ranges.last30)
            )
        }
        let activity = mapActivity(entry.usage?.activity, generatedAt: document.generatedAt)
        let capInput = entry.usage?.extraUsageCap.flatMap { cap -> ExtraUsageCapInput? in
            guard cap.limit.value.isFinite, cap.limit.value >= 0 else { return nil }
            return ExtraUsageCapInput(limit: cap.limit.value, unit: cap.unit)
        }
        let keyType = entry.usage?.keyType.flatMap(KeyType.init(rawValue:))
        let notice = entry.usage?.notice?.trimmedNonEmpty
        var detailsLines = entry.details ?? []
        if capInput != nil {
            detailsLines.removeAll {
                $0.localizedCaseInsensitiveContains("extra usage cap")
                    || $0.localizedCaseInsensitiveContains("pay-as-you-go cap")
            }
        }
        if keyType != nil {
            detailsLines.removeAll { line in
                let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                return trimmed.hasPrefix("key type ·") || trimmed.hasPrefix("key type:")
            }
        }
        if let notice {
            detailsLines.removeAll {
                $0.trimmingCharacters(in: .whitespacesAndNewlines) == notice
            }
        }
        return JackinDetailsInput(
            account: targetID,
            lines: detailsLines,
            resets: resets,
            history: history,
            activity: activity,
            periodSpend: periodSpend,
            notice: notice,
            extraUsageCap: capInput,
            keyType: keyType
        )
    }

    static func providerKind(_ raw: String) -> ProviderKind {
        switch raw {
        case "claude": .claude
        case "codex": .codex
        case "muse": .muse
        case "grok": .grok
        case "kimi": .kimi
        case "zai": .zai
        case "minimax": .minimax
        case "mimo": .mimo
        case "antigravity": .antigravity
        case "opencode": .opencode
        case "openrouter": .openrouter
        case "anthropic-platform": .anthropicPlatform
        case "openai-platform": .openaiPlatform
        case "google-cloud-billing": .googleCloudBilling
        default: .other
        }
    }

    private static func accountUUID(raw: String, provider: String) -> UUID {
        UUID(uuidString: raw) ?? JackinWire.deterministicID(provider: provider, id: raw)
    }

    private static func accountDisplayLabel(_ account: WireAccountRef) -> String {
        let email = account.email?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let label = account.label.trimmingCharacters(in: .whitespacesAndNewlines)
        if !email.isEmpty {
            if !label.isEmpty,
               label.caseInsensitiveCompare(email) != .orderedSame,
               label.caseInsensitiveCompare("default") != .orderedSame {
                return "\(email) · \(label)"
            }
            return email
        }
        return label
    }

    private static func mapEntry(
        _ entry: WireAccountEntry,
        provider: Provider,
        fallbackTimestamp: Date
    ) -> (
        descriptors: [WidgetDescriptor],
        snapshot: Result<ProviderSnapshot, RefreshFailure>,
        health: AccountHealth
    ) {
        let sortedResources = (entry.usage?.resources ?? [:]).sorted { lhs, rhs in
            resourceOrder(lhs.key) < resourceOrder(rhs.key)
        }
        let plan = entry.usage?.plan
        var descriptors: [WidgetDescriptor] = []
        var lines: [MetricLine] = []
        var lineTitles: [String: String] = [:]

        for (key, resource) in sortedResources {
            if resource.status == "not_in_plan" { continue }
            guard let mapped = mapResource(
                key: key,
                resource: resource,
                rawProvider: entry.account.provider,
                plan: plan,
                provider: provider,
                now: fallbackTimestamp
            ) else { continue }
            descriptors.append(mapped.descriptor)
            if mapped.descriptor.metricLabel != mapped.descriptor.title {
                lineTitles[mapped.descriptor.metricLabel] = mapped.descriptor.title
            }
            if let line = mapped.line {
                lines.append(line)
            }
        }

        if let cap = entry.usage?.extraUsageCap,
           let capText = JackinDetails.formatCapLimit(limit: cap.limit.value, unit: cap.unit) {
            let capTitle = "Pay-as-you-go cap"
            let sample = WidgetData(title: capTitle, kind: .count, used: 0)
            descriptors.append(WidgetDescriptor(provider: provider, key: "extraUsageCap", metricLabel: capTitle, sample: sample))
            lines.append(.badge(label: capTitle, text: capText))
        }

        let fetchedAt = entry.fetchedAt.map { Date(timeIntervalSince1970: $0) } ?? fallbackTimestamp
        let outcome = mapOutcome(entry.outcome)
        let notice = entry.usage?.notice?.trimmedNonEmpty
        let health = AccountHealth(
            providerID: provider.id,
            outcome: outcome,
            isStale: entry.stale ?? false,
            acquisition: mapAcquisition(entry.acquisition),
            notice: notice
        )

        if case .failed(let message, _, _) = outcome, entry.usage == nil {
            return (descriptors, .failure(RefreshFailure(message: message, logMessage: message)), health)
        }

        var snapshot = ProviderSnapshot(
            provider: provider,
            plan: plan,
            lines: lines,
            notice: notice,
            refreshedAt: fetchedAt
        )
        if !lineTitles.isEmpty {
            snapshot.lineTitles = lineTitles
        }
        return (descriptors, .success(snapshot), health)
    }

    private static func mapResource(
        key: String,
        resource: WireResource,
        rawProvider: String,
        plan: String?,
        provider: Provider,
        now: Date
    ) -> (descriptor: WidgetDescriptor, line: MetricLine?)? {
        let title = resourceTitle(key: key, rawProvider: rawProvider, plan: plan)
        let lookupLabel = (isOrgPrepaid(key) || key == "extraUsage") ? key : title
        let startsOnFirstUse = startsOnFirstUse(provider: rawProvider, key: key)

        switch resource.kind {
        case "consumption", "quota":
            if resource.status == "unreported" {
                let sample = WidgetData(title: title, kind: .percent, used: 0, limit: 100, startsOnFirstUse: startsOnFirstUse)
                return (WidgetDescriptor(provider: provider, key: key, metricLabel: lookupLabel, sample: sample), nil)
            }
            if resource.status == "unlimited" {
                let sample = WidgetData(title: title, kind: .percent, used: 0)
                return (
                    WidgetDescriptor(provider: provider, key: key, metricLabel: lookupLabel, sample: sample),
                    .badge(label: lookupLabel, text: String(localized: "Unlimited"))
                )
            }
            if let meter = meterReading(for: resource, key: key, rawProvider: rawProvider, unit: resource.unit, now: now) {
                var sample = WidgetData(
                    title: title,
                    kind: meter.format.metricKind,
                    currencyCode: meter.format.currencyCode,
                    used: 0,
                    limit: meter.limit,
                    periodDurationMs: meter.periodMs,
                    startsOnFirstUse: startsOnFirstUse
                )
                sample.isRolledOver = meter.rolledOver
                let exportKind: LimitResourceDescriptor.Kind = .consumption
                let descriptor = WidgetDescriptor(
                    provider: provider,
                    key: key,
                    metricLabel: lookupLabel,
                    sample: sample,
                    limitResource: LimitResourceDescriptor(key, kind: exportKind, unit: resource.unit ?? "percent")
                )
                let line: MetricLine = .progress(
                    label: lookupLabel,
                    used: meter.used,
                    limit: meter.limit,
                    format: meter.format,
                    resetsAt: meter.resetsAt,
                    periodDurationMs: meter.periodMs,
                    isRolledOver: meter.rolledOver
                )
                return (descriptor, line)
            }
            if let rawValue = resource.available?.value ?? resource.used?.value ?? resource.remaining?.value ?? resource.value?.value {
                return mapScalarValue(key: key, title: title, metricLabel: lookupLabel, rawValue: rawValue, resource: resource, provider: provider)
            }
            return nil

        case "balance":
            return mapBalance(key: key, title: title, metricLabel: lookupLabel, resource: resource, provider: provider)

        case "amount":
            let expiries = (resource.expiresAt ?? []).filter { $0 > 0 }.map { Date(timeIntervalSince1970: $0) }
            if let rawAmount = resource.amount?.value ?? resource.value?.value ?? resource.remaining?.value {
                return mapScalarValue(key: key, title: title, metricLabel: lookupLabel, rawValue: rawAmount, resource: resource, provider: provider, expiries: expiries)
            }
            let text = resource.label ?? resource.detail ?? resource.state ?? "Amount"
            let sample = WidgetData(title: title, kind: .count, used: 0)
            return (WidgetDescriptor(provider: provider, key: key, metricLabel: lookupLabel, sample: sample), .badge(label: lookupLabel, text: text))

        case "offer":
            let text = resource.label ?? resource.state ?? "Offer"
            let sample = WidgetData(title: title, kind: .count, used: 0)
            return (WidgetDescriptor(provider: provider, key: key, metricLabel: lookupLabel, sample: sample), .badge(label: lookupLabel, text: text))

        default:
            let text = resource.label ?? resource.detail ?? resource.state ?? resource.status ?? resource.kind
            let sample = WidgetData(title: title, kind: .count, used: 0)
            return (WidgetDescriptor(provider: provider, key: key, metricLabel: lookupLabel, sample: sample), .badge(label: lookupLabel, text: text))
        }
    }

    private struct MappedMeter {
        let used: Double
        let limit: Double
        let format: ProgressFormat
        var resetsAt: Date?
        let periodMs: Int?
        let rolledOver: Bool
    }

    private static func meterReading(
        for resource: WireResource,
        key: String,
        rawProvider: String,
        unit: String?,
        now: Date
    ) -> MappedMeter? {
        var resetsAt: Date? = resource.resetsAt.flatMap { $0 > 0 ? Date(timeIntervalSince1970: $0) : nil }
        let startsAt: Date? = resource.startsAt.flatMap { $0 > 0 ? Date(timeIntervalSince1970: $0) : nil }
        let periodMs: Int? = if let windowSeconds = resource.windowSeconds, windowSeconds > 0 {
            Int(exactly: (windowSeconds * 1000).rounded())
        } else if let startsAt, let resetsAt, resetsAt > startsAt {
            Int(exactly: (resetsAt.timeIntervalSince(startsAt) * 1000).rounded())
        } else {
            nil
        }
        let rolledOver = resource.rolledOver == true

        let format: ProgressFormat = if let code = unit.flatMap(currencyCode) {
            .currency(code: code)
        } else if unit == "millionths_of_cent" {
            .count(suffix: "cents")
        } else if unit == nil || unit == "percent" {
            .percent
        } else {
            .count(suffix: unit ?? "count")
        }

        if rolledOver {
            let base = measuredMeter(for: resource, format: format, resetsAt: resetsAt, periodMs: periodMs)
            if base == nil,
               resource.available != nil || resource.used != nil || resource.remaining != nil || resource.value != nil {
                return nil
            }
            return MappedMeter(
                used: 0,
                limit: base?.limit ?? 100,
                format: base?.format ?? .percent,
                resetsAt: resetsAt,
                periodMs: periodMs,
                rolledOver: true
            )
        }
        if resource.status == "exhausted" {
            let base = measuredMeter(for: resource, format: format, resetsAt: resetsAt, periodMs: periodMs)
            return MappedMeter(
                used: base?.limit ?? 100,
                limit: base?.limit ?? 100,
                format: base?.format ?? .percent,
                resetsAt: resetsAt,
                periodMs: periodMs,
                rolledOver: false
            )
        }
        guard var meter = measuredMeter(for: resource, format: format, resetsAt: resetsAt, periodMs: periodMs) else {
            return nil
        }
        meter.resetsAt = visibleResetsAt(
            rawProvider: rawProvider,
            key: key,
            resetsAt: meter.resetsAt,
            used: meter.used,
            now: now
        )
        return meter
    }

    private static func visibleResetsAt(
        rawProvider: String,
        key: String,
        resetsAt: Date?,
        used: Double,
        now: Date
    ) -> Date? {
        guard let resetsAt else { return nil }
        let idle = rawProvider == "antigravity"
            && (key == "gemini-5h" || key == "3p-5h")
            && used <= 0
            && resetsAt > now
        return idle ? nil : resetsAt
    }

    private static func measuredMeter(
        for resource: WireResource,
        format: ProgressFormat,
        resetsAt: Date?,
        periodMs: Int?
    ) -> MappedMeter? {
        if let boost = resource.boostPermille, boost != 1000, let remaining = resource.remainingPercent {
            return MappedMeter(used: max(0, 100 - remaining), limit: 100, format: .percent, resetsAt: resetsAt, periodMs: periodMs, rolledOver: false)
        }
        if let used = resource.used?.value, let limit = resource.limit?.value, used.isFinite, limit.isFinite, limit > 0 {
            let scale = resourceScale(for: resource)
            return MappedMeter(used: used / scale, limit: limit / scale, format: format, resetsAt: resetsAt, periodMs: periodMs, rolledOver: false)
        }
        let pctUsed: Double? = resource.utilization.map { $0 * 100 }
            ?? resource.remainingPercent.map { 100 - $0 }
            ?? resource.remainingFraction.map { (1 - $0) * 100 }
        if let pctUsed, pctUsed.isFinite {
            return MappedMeter(used: pctUsed, limit: 100, format: .percent, resetsAt: resetsAt, periodMs: periodMs, rolledOver: false)
        }
        return nil
    }

    private static func resourceScale(for resource: WireResource) -> Double {
        if resource.unit == "millionths_of_cent" {
            return 1_000_000
        }
        let exponent = min(9, max(0, resource.exponent ?? 0))
        return pow(10.0, Double(exponent))
    }

    private static func mapScalarValue(
        key: String,
        title: String,
        metricLabel: String,
        rawValue: Double,
        resource: WireResource,
        provider: Provider,
        expiries: [Date] = []
    ) -> (descriptor: WidgetDescriptor, line: MetricLine?) {
        let divisor = resourceScale(for: resource)
        let scaled = divisor > 0 ? rawValue / divisor : rawValue
        if let code = currencyCode(resource.currency ?? resource.unit ?? "") {
            let sample = WidgetData(title: title, kind: .dollars, currencyCode: code, used: 0)
            let descriptor = WidgetDescriptor(
                provider: provider,
                key: key,
                metricLabel: metricLabel,
                sample: sample,
                limitResource: LimitResourceDescriptor(key, kind: .balance, unit: code.lowercased(), source: .value(kind: .dollars))
            )
            let value = MetricValue(number: scaled, kind: .dollars, englishLabel: nil, currencyCode: code)
            return (descriptor, .values(label: metricLabel, values: [value], expiriesAt: expiries))
        }
        let word = resource.unit == "millionths_of_cent" ? "cents" : (resource.unit ?? "count")
        let sample = WidgetData(title: title, kind: .count, used: 0, unboundedValueWord: word)
        let descriptor = WidgetDescriptor(provider: provider, key: key, metricLabel: metricLabel, sample: sample)
        let value = MetricValue(number: scaled, kind: .count, englishLabel: word)
        return (descriptor, .values(label: metricLabel, values: [value], expiriesAt: expiries))
    }

    private static func mapBalance(
        key: String,
        title: String,
        metricLabel: String,
        resource: WireResource,
        provider: Provider
    ) -> (descriptor: WidgetDescriptor, line: MetricLine?)? {
        let expiries = (resource.expiresAt ?? []).filter { $0 > 0 }.map { Date(timeIntervalSince1970: $0) }
        if key == "rateLimitResets" {
            let count = resource.available?.value ?? 0
            let sample = WidgetData(title: title, kind: .count, used: 0, showsResetExpiries: true)
            let descriptor = WidgetDescriptor(
                provider: provider,
                key: key,
                metricLabel: metricLabel,
                sample: sample,
                limitResource: LimitResourceDescriptor(key, kind: .balance, unit: "resets", source: .value(kind: .count, label: "available"))
            )
            let values = [MetricValue(number: count, kind: .count, englishLabel: "available")]
            return (descriptor, .values(label: metricLabel, values: values, expiriesAt: expiries))
        }

        if let usd = resource.usd?.value {
            var values: [MetricValue] = [MetricValue(number: usd, kind: .dollars, englishLabel: nil, currencyCode: "USD")]
            if let available = resource.available?.value {
                values.append(MetricValue(number: available, kind: .count, englishLabel: resource.unit ?? "credits"))
            }
            let sample = WidgetData(title: title, kind: .dollars, currencyCode: "USD", used: 0)
            let descriptor = WidgetDescriptor(
                provider: provider,
                key: key,
                metricLabel: metricLabel,
                sample: sample,
                limitResource: LimitResourceDescriptor(key, kind: .balance, unit: "usd", source: .value(kind: .dollars))
            )
            return (descriptor, .values(label: metricLabel, values: values, expiriesAt: expiries))
        }

        if let available = resource.available?.value {
            return mapScalarValue(
                key: key,
                title: title,
                metricLabel: metricLabel,
                rawValue: available,
                resource: resource,
                provider: provider,
                expiries: expiries
            )
        }
        return nil
    }

    private static func isOrgPrepaid(_ key: String) -> Bool {
        key.hasPrefix(prepaidPrefix) && key.count > prepaidPrefix.count
    }

    private static func resourceTitle(key: String, rawProvider: String, plan: String?) -> String {
        if rawProvider == "claude",
           key == "extraUsage",
           plan?.localizedCaseInsensitiveContains("enterprise") == true {
            return "Spend"
        }
        if key.hasPrefix(prepaidPrefix), key.count > prepaidPrefix.count {
            return "Prepaid credits (organization)"
        }
        if let found = knownTitles.first(where: { $0.key == key }) {
            return found.title
        }
        return humanise(key)
    }

    private static func resourceOrder(_ key: String) -> (Int, String) {
        let family = key.hasPrefix(prepaidPrefix) && key.count > prepaidPrefix.count ? "prepaidCredits" : key
        let rank = knownTitles.firstIndex(where: { $0.key == family }) ?? Int.max
        return (rank, key)
    }

    private static func humanise(_ key: String) -> String {
        var words = ""
        var previous: Character?
        for c in key {
            if c == "/" || c == "-" || c == "_" {
                if !words.isEmpty, !words.hasSuffix(" ") {
                    words.append(" ")
                }
            } else {
                if c.isUppercase, let prev = previous, prev.isLowercase || prev.isNumber {
                    words.append(" ")
                }
                words.append(contentsOf: c.lowercased())
            }
            previous = c
        }
        let trimmed = words.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let first = trimmed.first else { return key }
        return first.uppercased() + trimmed.dropFirst()
    }

    static func currencyCode(_ candidate: String) -> String? {
        let code = candidate.trimmingCharacters(in: .whitespacesAndNewlines)
        guard code.count == 3, code.allSatisfy(\.isASCII), code.allSatisfy(\.isLetter) else { return nil }
        return code.uppercased()
    }

    private static func mapOutcome(_ outcome: WireOutcome?) -> AccountHealth.Outcome {
        guard let outcome else { return .ok }
        let retryAt = outcome.retryAt.flatMap { $0 > 0 ? Date(timeIntervalSince1970: $0) : nil }
        switch outcome.state {
        case "failed":
            let message = outcome.message?.trimmingCharacters(in: .whitespacesAndNewlines)
            return .failed(
                message: (message?.isEmpty == false ? message : nil) ?? String(localized: "Refresh failed."),
                recovery: mapRecovery(outcome.recovery),
                retryAt: retryAt
            )
        case "skipped":
            return .skipped(mapSkipReason(outcome.reason), retryAt: retryAt)
        default:
            return .ok
        }
    }

    private static func mapSpendStart(_ row: WireSpendPriority) -> SpendStart {
        switch row.start {
        case "now": .now
        case "by": .by(Date(timeIntervalSince1970: row.startBy))
        case "from": .from(Date(timeIntervalSince1970: row.availableAt))
        default: .unknown
        }
    }

    private static func mapRecovery(_ raw: String?) -> AccountHealth.Recovery {
        switch raw {
        case "reconnect": .reconnect
        case "recapture": .recapture
        case "wait_for_status_line": .waitForStatusLine
        case "retry_or_wait": .retryOrWait
        default: .unknown
        }
    }

    private static func mapSkipReason(_ raw: String?) -> AccountHealth.SkipReason {
        switch raw {
        case "within_poll_cooldown": .withinPollCooldown
        case "rate_limit_hold": .rateLimitHold
        case "push_feed_only": .pushFeedOnly
        case "browser_not_connected": .browserNotConnected
        case "browser_sign_in_required": .browserSignInRequired
        case "browser_on_demand_only": .browserOnDemandOnly
        default: .unknown
        }
    }

    private static func mapAcquisition(_ raw: String?) -> AccountHealth.Acquisition? {
        switch raw {
        case "polled_api": .polledApi
        case "push_status_line": .pushStatusLine
        case "browser_capture": .browserCapture
        default: .unknown
        }
    }

    private static func mapActivity(_ activity: WireActivity?, generatedAt: Double?) -> ActivityInput? {
        guard let activity,
              let generatedAt, generatedAt.isFinite, generatedAt > 0,
              let asOfText = activity.asOf,
              let asOf = Calendar.utcDay(from: asOfText),
              asOf == Calendar.utc.startOfDay(for: Date(timeIntervalSince1970: generatedAt)) else {
            return nil
        }
        let days: [Date: HistoryRangeInput] = Dictionary(uniqueKeysWithValues: (activity.days ?? [:]).compactMap { key, day in
            guard let date = Calendar.utcDay(from: key),
                  let mapped = historyRange(day) else { return nil }
            return (date, mapped)
        })
        let yesterday = historyRange(activity.yesterday)
        let prior30Days = activity.prior30Days?.mapValues(\.value)
        guard !days.isEmpty || yesterday != nil || prior30Days != nil else {
            return nil
        }
        return ActivityInput(
            asOf: asOf,
            expectedDays: activity.expectedDays,
            observedDays: activity.observedDays,
            days: days,
            yesterday: yesterday,
            prior30Days: prior30Days
        )
    }

    private static func historyRange(_ entry: WireHistory.RangeEntry?) -> HistoryRangeInput? {
        guard let entry else { return nil }
        let totals = (entry.totals ?? [:]).mapValues(\.value)
        let byModel = (entry.byModel ?? [:]).mapValues { $0.mapValues(\.value) }
        return HistoryRangeInput(
            observedDays: entry.observedDays,
            expectedDays: entry.expectedDays,
            totals: totals,
            byModel: byModel
        )
    }

    private static func stringMap(_ map: [String: WireNumber]?) -> [String: String]? {
        map?.mapValues { number in
            number.exact ?? String(number.value)
        }
    }
}
