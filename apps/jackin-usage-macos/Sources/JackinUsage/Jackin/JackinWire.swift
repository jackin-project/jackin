// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import CryptoKit
import Foundation

enum JackinWire {
    static let supportedSchema: UInt32 = 4

    static func deterministicID(provider: String, id: String) -> UUID {
        var bytes = Array(SHA256.hash(data: Data("\(provider):\(id)".utf8)).prefix(16))
        bytes[6] = (bytes[6] & 0x0f) | 0x40
        bytes[8] = (bytes[8] & 0x3f) | 0x80
        return UUID(uuid: (
            bytes[0], bytes[1], bytes[2], bytes[3],
            bytes[4], bytes[5], bytes[6], bytes[7],
            bytes[8], bytes[9], bytes[10], bytes[11],
            bytes[12], bytes[13], bytes[14], bytes[15]
        ))
    }

    static func parseVersion(_ stdout: String) -> String? {
        let firstLine = stdout.split(whereSeparator: \.isNewline).first.map(String.init) ?? stdout
        let trimmed = firstLine.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("jackin ") else { return nil }
        let rest = String(trimmed.dropFirst("jackin ".count))
        guard !rest.isEmpty else { return nil }
        let parts = rest.split(separator: " ", omittingEmptySubsequences: true)
        guard let version = parts.first, !version.isEmpty else { return nil }
        if parts.count == 1 { return String(version) }
        if parts.count == 2 {
            let suffix = String(parts[1])
            guard suffix.hasPrefix("("), suffix.hasSuffix(")") else { return nil }
            let hash = String(suffix.dropFirst().dropLast())
            guard (7...8).contains(hash.count),
                  hash.allSatisfy({ ("0"..."9").contains($0) || ("a"..."f").contains($0) }) else {
                return nil
            }
            return "\(version) (\(hash))"
        }
        return nil
    }
}

struct WireNumber: Decodable, Equatable, Sendable {
    let value: Double
    let exact: String?

    init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if let doubleValue = try? container.decode(Double.self), doubleValue.isFinite {
            value = doubleValue
            exact = nil
            return
        }
        let text = try container.decode(String.self).trimmingCharacters(in: .whitespacesAndNewlines)
        guard let parsed = Double(text), parsed.isFinite else {
            throw DecodingError.dataCorruptedError(in: container, debugDescription: "Invalid wire number")
        }
        value = parsed
        exact = text
    }
}

struct WireSchemaProbe: Decodable, Sendable {
    let schema: UInt32
}

struct WireTimestampList: Decodable, Sendable {
    let values: [Double]

    init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if let array = try? container.decode([Double].self) {
            values = array
            return
        }
        let single = try container.decode(Double.self)
        values = [single]
    }
}

struct WireRefreshSummary: Decodable, Equatable, Sendable {
    let total: Int
    let refreshed: Int
    let skipped: Int
    let failed: Int
    let hubsFailed: Int

    enum CodingKeys: String, CodingKey {
        case total
        case refreshed
        case skipped
        case failed
        case hubsFailed = "hubs_failed"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        total = try c.decode(Int.self, forKey: .total)
        refreshed = try c.decode(Int.self, forKey: .refreshed)
        skipped = try c.decode(Int.self, forKey: .skipped)
        failed = try c.decode(Int.self, forKey: .failed)
        hubsFailed = try c.decodeIfPresent(Int.self, forKey: .hubsFailed) ?? 0
    }
}

struct JackinWireOverview: Decodable, Sendable {
    let schema: UInt32
    let generatedAt: Double?
    let accounts: [WireAccountEntry]
    let spendPriority: [WireSpendPriority]
    let providers: [WireProvider]
    let summary: WireRefreshSummary?

    enum CodingKeys: String, CodingKey {
        case schema
        case generatedAt = "generated_at"
        case accounts
        case spendPriority = "spend_priority"
        case providers
        case summary
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        schema = try c.decode(UInt32.self, forKey: .schema)
        generatedAt = try c.decodeIfPresent(Double.self, forKey: .generatedAt)
        accounts = try c.decodeIfPresent([WireAccountEntry].self, forKey: .accounts) ?? []
        spendPriority = try c.decodeIfPresent([WireSpendPriority].self, forKey: .spendPriority) ?? []
        providers = try c.decodeIfPresent([WireProvider].self, forKey: .providers) ?? []
        summary = try c.decodeIfPresent(WireRefreshSummary.self, forKey: .summary)
    }
}

struct JackinWireDetailsDocument: Decodable, Sendable {
    let schema: UInt32
    let generatedAt: Double?
    let accounts: [WireAccountEntry]

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        schema = try c.decode(UInt32.self, forKey: .schema)
        generatedAt = try c.decodeIfPresent(Double.self, forKey: .generatedAt)
        accounts = try c.decodeIfPresent([WireAccountEntry].self, forKey: .accounts) ?? []
    }

    enum CodingKeys: String, CodingKey {
        case schema
        case generatedAt = "generated_at"
        case accounts
    }
}

struct WireProvider: Decodable, Sendable {
    let id: String
    let name: String
    let status: String?
    let accountCount: Int?

    enum CodingKeys: String, CodingKey {
        case id
        case name
        case status
        case accountCount = "account_count"
    }
}

struct WireAccountEntry: Decodable, Sendable {
    let account: WireAccountRef
    let acquisition: String?
    let freshness: String?
    let stale: Bool?
    let fetchedAt: Double?
    let expiresAt: Double?
    let outcome: WireOutcome?
    let usage: WireUsage?
    let details: [String]?

    enum CodingKeys: String, CodingKey {
        case account
        case acquisition
        case freshness
        case stale
        case fetchedAt = "fetched_at"
        case expiresAt = "expires_at"
        case outcome
        case usage
        case details
    }
}

struct WireAccountRef: Decodable, Sendable {
    let id: String
    let provider: String
    let label: String
    let email: String?
    let emailSource: String?

    enum CodingKeys: String, CodingKey {
        case id
        case provider
        case label
        case email
        case emailSource = "email_source"
    }
}

struct WireOutcome: Decodable, Sendable {
    let state: String
    let kind: String?
    let message: String?
    let retryAt: Double?
    let recovery: String?
    let reason: String?

    enum CodingKeys: String, CodingKey {
        case state
        case kind
        case message
        case retryAt = "retry_at"
        case recovery
        case reason
    }
}

struct WireExtraUsageCap: Decodable, Sendable {
    let limit: WireNumber
    let unit: String?
}

struct WireResetGrant: Decodable, Sendable {
    let number: Int?
    let kind: String?
    let expiresAt: Double?
    let usable: Bool?
    let remaining: Int?
    let clears: [String]?
    let givesBackWeekly: Bool?
}

struct WirePeriodSpend: Decodable, Sendable {
    let today: [String: WireNumber]?
    let thisWeek: [String: WireNumber]?
    let thisMonth: [String: WireNumber]?
}

struct WireHistory: Decodable, Sendable {
    struct WindowCounts: Decodable, Sendable {
        let days: [String: DayEntry]?
    }

    struct RangeEntry: Decodable, Sendable {
        let observedDays: Int?
        let expectedDays: Int?
        let totals: [String: WireNumber]?
        let byModel: [String: [String: WireNumber]]?

        enum CodingKeys: String, CodingKey {
            case observedDays
            case expectedDays
            case totals
            case byModel = "by_model"
        }
    }

    struct Ranges: Decodable, Sendable {
        let today: RangeEntry?
        let yesterday: RangeEntry?
        let last30: RangeEntry?
    }

    struct DayEntry: Decodable, Sendable {
        let totals: [String: WireNumber]?
        let byModel: [String: [String: WireNumber]]?

        enum CodingKeys: String, CodingKey {
            case totals
            case byModel = "by_model"
        }
    }

    let counts: WindowCounts?
    let ranges: Ranges?
}

struct WireActivity: Decodable, Sendable {
    let expectedDays: Int?
    let observedDays: Int?
    let asOf: String?
    let days: [String: WireHistory.RangeEntry]?
    let yesterday: WireHistory.RangeEntry?
    let prior30Days: [String: WireNumber]?

    enum CodingKeys: String, CodingKey {
        case expectedDays = "expected_days"
        case observedDays = "observed_days"
        case asOf = "as_of"
        case days
        case yesterday
        case prior30Days
    }
}

struct WireUsage: Decodable, Sendable {
    let plan: String?
    let notice: String?
    let extraUsageCap: WireExtraUsageCap?
    let keyType: String?
    let resources: [String: WireResource]
    let resets: [WireResetGrant]?
    let periodSpend: WirePeriodSpend?
    let history: WireHistory?
    let activity: WireActivity?

    enum CodingKeys: String, CodingKey {
        case plan
        case notice
        case extraUsageCap
        case keyType = "key_type"
        case resources
        case resets
        case periodSpend = "period_spend"
        case history
        case activity
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        plan = try c.decodeIfPresent(String.self, forKey: .plan)
        notice = try c.decodeIfPresent(String.self, forKey: .notice)
        extraUsageCap = try c.decodeIfPresent(WireExtraUsageCap.self, forKey: .extraUsageCap)
        keyType = try c.decodeIfPresent(String.self, forKey: .keyType)
        resources = try c.decodeIfPresent([String: WireResource].self, forKey: .resources) ?? [:]
        resets = try c.decodeIfPresent([WireResetGrant].self, forKey: .resets)
        periodSpend = try c.decodeIfPresent(WirePeriodSpend.self, forKey: .periodSpend)
        history = try c.decodeIfPresent(WireHistory.self, forKey: .history)
        activity = try c.decodeIfPresent(WireActivity.self, forKey: .activity)
    }
}

struct WireResource: Decodable, Sendable {
    let kind: String
    let unit: String?
    let used: WireNumber?
    let limit: WireNumber?
    let utilization: Double?
    let remainingPercent: Double?
    let remainingFraction: Double?
    let boostPermille: Int?
    let status: String?
    let rolledOver: Bool?
    let startsAt: Double?
    let resetsAt: Double?
    let windowSeconds: Double?
    let available: WireNumber?
    let amount: WireNumber?
    let remaining: WireNumber?
    let value: WireNumber?
    let usd: WireNumber?
    let exponent: Int?
    let currency: String?
    let expiresAt: [Double]?
    let label: String?
    let state: String?
    let detail: String?
    let creditSource: String?

    enum CodingKeys: String, CodingKey {
        case kind
        case unit
        case used
        case limit
        case utilization
        case remainingPercent = "remaining_percent"
        case remainingFraction = "remaining_fraction"
        case boostPermille = "boost_permille"
        case status
        case rolledOver = "rolled_over"
        case startsAt = "starts_at"
        case resetsAt = "resets_at"
        case windowSeconds = "window_seconds"
        case available
        case amount
        case remaining
        case value
        case usd
        case exponent
        case currency
        case expiresAt = "expires_at"
        case label
        case state
        case detail
        case creditSource = "credit_source"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        kind = try c.decode(String.self, forKey: .kind)
        unit = try c.decodeIfPresent(String.self, forKey: .unit)
        used = try c.decodeIfPresent(WireNumber.self, forKey: .used)
        limit = try c.decodeIfPresent(WireNumber.self, forKey: .limit)
        utilization = try c.decodeIfPresent(Double.self, forKey: .utilization)
        remainingPercent = try c.decodeIfPresent(Double.self, forKey: .remainingPercent)
        remainingFraction = try c.decodeIfPresent(Double.self, forKey: .remainingFraction)
        boostPermille = try c.decodeIfPresent(Int.self, forKey: .boostPermille)
        status = try c.decodeIfPresent(String.self, forKey: .status)
        rolledOver = try c.decodeIfPresent(Bool.self, forKey: .rolledOver)
        startsAt = try c.decodeIfPresent(Double.self, forKey: .startsAt)
        resetsAt = try c.decodeIfPresent(Double.self, forKey: .resetsAt)
        windowSeconds = try c.decodeIfPresent(Double.self, forKey: .windowSeconds)
        available = try c.decodeIfPresent(WireNumber.self, forKey: .available)
        amount = try c.decodeIfPresent(WireNumber.self, forKey: .amount)
        remaining = try c.decodeIfPresent(WireNumber.self, forKey: .remaining)
        value = try c.decodeIfPresent(WireNumber.self, forKey: .value)
        usd = try c.decodeIfPresent(WireNumber.self, forKey: .usd)
        exponent = try c.decodeIfPresent(Int.self, forKey: .exponent)
        currency = try c.decodeIfPresent(String.self, forKey: .currency)
        expiresAt = try c.decodeIfPresent(WireTimestampList.self, forKey: .expiresAt)?.values
        label = try c.decodeIfPresent(String.self, forKey: .label)
        state = try c.decodeIfPresent(String.self, forKey: .state)
        detail = try c.decodeIfPresent(String.self, forKey: .detail)
        creditSource = try c.decodeIfPresent(String.self, forKey: .creditSource)
    }
}

struct WireSpendPriority: Decodable, Sendable {
    struct Step: Decodable, Sendable {
        let spendable: String
        let deadline: String
        let deadlineAt: Double
        let recommendation: String

        enum CodingKeys: String, CodingKey {
            case spendable
            case deadline
            case deadlineAt = "deadline_at"
            case recommendation
        }
    }

    struct ExpectedReset: Decodable, Sendable {
        let at: Double
        let until: Double?

        func sets(deadlineAt: Double) -> Bool {
            deadlineAt == at || deadlineAt == until
        }
    }

    let rank: Int
    let parallelCount: Int
    let accountId: String
    let kind: String
    let provider: String
    let account: String
    let spendable: String
    let deadline: String
    let deadlineAt: Double
    let run: String
    let start: String
    let startBy: Double
    let availableAt: Double
    let recommendation: String
    let spare: Bool?
    let steps: [Step]?
    let expectedReset: ExpectedReset?

    enum CodingKeys: String, CodingKey {
        case rank
        case parallelCount = "parallel_count"
        case accountId = "account_id"
        case kind
        case provider
        case account
        case spendable
        case deadline
        case deadlineAt = "deadline_at"
        case run
        case start
        case startBy = "start_by"
        case availableAt = "available_at"
        case recommendation
        case spare
        case steps
        case expectedReset = "expected_reset"
    }
}
