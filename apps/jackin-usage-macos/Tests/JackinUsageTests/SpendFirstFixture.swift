// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation
@testable import JackinUsage

enum SpendFirstFixture {
    static let generatedAt = Date(timeIntervalSince1970: 1796871752)

    static let rows: [SpendFirstRow] = [
        SpendFirstRow(rank: 1, parallelCount: 1, account: UUID(uuidString: "00000000-0000-4000-8000-000000000019")!, providerName: "Claude", accountLabel: "user6@example.com", spendable: "Weekly 53% used", deadline: "in 13h 57m · 23:59", deadlineAt: Date(timeIntervalSince1970: 1796921999), run: "now", recommendation: "1. Burn weekly first", steps: [.init(spendable: "Weekly 53% used", deadline: "in 13h 57m · 23:59", deadlineAt: Date(timeIntervalSince1970: 1796921999), recommendation: "1. Burn weekly first"), .init(spendable: "200 USD · Prepaid · person-1", deadline: "15 Dec (in 4d 13h)", deadlineAt: Date(timeIntervalSince1970: 1797267600), recommendation: "2. Spend 200 USD before Tue 00:00")]),
        SpendFirstRow(rank: 2, parallelCount: 2, account: UUID(uuidString: "00000000-0000-4000-8000-000000000004")!, providerName: "Claude", accountLabel: "user2@example.com", spendable: "Weekly 99% used", deadline: "in 18h 57m · Fri 05:00", deadlineAt: Date(timeIntervalSince1970: 1796940000), run: "parallel (2)", recommendation: "1. Burn weekly before Fri 05:00", steps: [.init(spendable: "Weekly 99% used", deadline: "in 3d 15h · Mon 02:00", deadlineAt: Date(timeIntervalSince1970: 1797188400), recommendation: "1. Burn weekly before Fri 05:00"), .init(spendable: "1 ready weekly reset", deadline: "in 18h 57m · Fri 05:00", deadlineAt: Date(timeIntervalSince1970: 1796940000), recommendation: "2. Claim & burn before expiry"), .init(spendable: "200 USD · Prepaid · person-2", deadline: "6 Jan 2027 (in 26d 13h)", deadlineAt: Date(timeIntervalSince1970: 1799168400), recommendation: "3. Spend 200 USD before 6 Jan 2027")]),
        SpendFirstRow(rank: 2, parallelCount: 2, account: UUID(uuidString: "00000000-0000-4000-8000-000000000002")!, providerName: "Claude", accountLabel: "user1@example.com", spendable: "Weekly 66% used", deadline: "in 18h 57m · Fri 05:00", deadlineAt: Date(timeIntervalSince1970: 1796940000), run: "parallel (2)", recommendation: "1. Burn weekly before Fri 05:00", steps: [.init(spendable: "Weekly 66% used", deadline: "in 1d 3h · Fri 14:00", deadlineAt: Date(timeIntervalSince1970: 1796972400), recommendation: "1. Burn weekly before Fri 05:00"), .init(spendable: "1 ready weekly reset", deadline: "in 18h 57m · Fri 05:00", deadlineAt: Date(timeIntervalSince1970: 1796940000), recommendation: "2. Claim & burn before expiry"), .init(spendable: "200 USD · Prepaid · person-3", deadline: "5 Jan 2027 (in 25d 13h)", deadlineAt: Date(timeIntervalSince1970: 1799082000), recommendation: "3. Spend 200 USD before 5 Jan 2027")]),
        SpendFirstRow(rank: 3, parallelCount: 3, account: UUID(uuidString: "00000000-0000-4000-8000-000000000013")!, providerName: "MiMo", accountLabel: "default", spendable: "Token Plan 54% used", deadline: "in 1d 20h · Sat 06:59", deadlineAt: Date(timeIntervalSince1970: 1797033599), run: "parallel (3)", recommendation: "Behind pace; shift work here"),
        SpendFirstRow(rank: 3, parallelCount: 3, account: UUID(uuidString: "00000000-0000-4000-8000-000000000001")!, providerName: "OpenAI", accountLabel: "user1@example.com", spendable: "1 ready full reset", deadline: "13 Dec (in 2d 19h)", deadlineAt: Date(timeIntervalSince1970: 1797113965), run: "parallel (3)", recommendation: "Redeem before expiry"),
        SpendFirstRow(rank: 3, parallelCount: 3, account: UUID(uuidString: "00000000-0000-4000-8000-000000000018")!, providerName: "OpenAI", accountLabel: "user2@example.com", spendable: "1 ready full reset", deadline: "13 Dec (in 2d 19h)", deadlineAt: Date(timeIntervalSince1970: 1797115427), run: "parallel (3)", recommendation: "Redeem before expiry"),
        SpendFirstRow(rank: 4, parallelCount: 5, account: UUID(uuidString: "00000000-0000-4000-8000-000000000011")!, providerName: "Z.AI", accountLabel: "default", spendable: "Weekly 17% used", deadline: "in 3d 12h · Sun 22:49", deadlineAt: Date(timeIntervalSince1970: 1797176991), run: "parallel (5)", recommendation: "1. Burn weekly first", steps: [.init(spendable: "Weekly 17% used", deadline: "in 3d 12h · Sun 22:49", deadlineAt: Date(timeIntervalSince1970: 1797176991), recommendation: "1. Burn weekly first"), .init(spendable: "1 ready weekly reset", deadline: "22 Dec (in 12d 12h)", deadlineAt: Date(timeIntervalSince1970: 1797955199), recommendation: "2. Reset buffer; claim at cap")]),
        SpendFirstRow(rank: 4, parallelCount: 5, account: UUID(uuidString: "00000000-0000-4000-8000-000000000015")!, providerName: "Google AI", accountLabel: "user4@example.com", spendable: "Weekly 21% used", deadline: "in 3d 17h · Mon 03:10", deadlineAt: Date(timeIntervalSince1970: 1797192631), run: "parallel (5)", recommendation: "Behind pace; shift work here", steps: [.init(spendable: "Weekly 21% used", deadline: "in 3d 17h · Mon 03:10", deadlineAt: Date(timeIntervalSince1970: 1797192631), recommendation: "Behind pace; shift work here"), .init(spendable: "Claude Weekly 26% used", deadline: "in 6d 17h · 17 Dec 03:53", deadlineAt: Date(timeIntervalSince1970: 1797454423), recommendation: "On pace; keep steady")]),
        SpendFirstRow(rank: 4, parallelCount: 5, account: UUID(uuidString: "00000000-0000-4000-8000-000000000008")!, providerName: "OpenCode", accountLabel: "user1@example.com", spendable: "Weekly 12% used", deadline: "in 3d 20h · Mon 07:00", deadlineAt: Date(timeIntervalSince1970: 1797206400), run: "parallel (5)", recommendation: "Behind pace; shift work here"),
        SpendFirstRow(rank: 4, parallelCount: 5, account: UUID(uuidString: "00000000-0000-4000-8000-000000000007")!, providerName: "Muse", accountLabel: "user1@example.com", spendable: "Weekly 13% used", deadline: "in 3d 20h · Mon 07:00", deadlineAt: Date(timeIntervalSince1970: 1797206400), run: "parallel (5)", recommendation: "Behind pace; shift work here"),
        SpendFirstRow(rank: 4, parallelCount: 5, account: UUID(uuidString: "00000000-0000-4000-8000-000000000010")!, providerName: "Kimi", accountLabel: "default", spendable: "Weekly <1% used", deadline: "in 4d 11h · Mon 21:33", deadlineAt: Date(timeIntervalSince1970: 1797258804), run: "parallel (5)", recommendation: "Untouched; route work here"),
        SpendFirstRow(rank: 5, parallelCount: 2, account: UUID(uuidString: "00000000-0000-4000-8000-000000000016")!, providerName: "Claude", accountLabel: "user5@example.com", spendable: "200 USD · Prepaid · person-4", deadline: "15 Dec (in 4d 13h)", deadlineAt: Date(timeIntervalSince1970: 1797267600), run: "parallel (2)", recommendation: "1. Spend prepaid first", steps: [.init(spendable: "200 USD · Prepaid · person-4", deadline: "15 Dec (in 4d 13h)", deadlineAt: Date(timeIntervalSince1970: 1797267600), recommendation: "1. Spend prepaid first"), .init(spendable: "Weekly 14% used", deadline: "in 6d 9h · Wed 19:59", deadlineAt: Date(timeIntervalSince1970: 1797425999), recommendation: "2. Burn weekly next")]),
        SpendFirstRow(rank: 5, parallelCount: 2, account: UUID(uuidString: "00000000-0000-4000-8000-000000000009")!, providerName: "Grok", accountLabel: "default", spendable: "Weekly 1% used", deadline: "in 5d 10h · Tue 20:47", deadlineAt: Date(timeIntervalSince1970: 1797342424), run: "parallel (2)", recommendation: "Untouched; route work here"),
        SpendFirstRow(rank: 6, parallelCount: 2, account: UUID(uuidString: "00000000-0000-4000-8000-000000000012")!, providerName: "MiniMax", accountLabel: "default", spendable: "Weekly 1% used", deadline: "in 6d 16h · 17 Dec 02:29", deadlineAt: Date(timeIntervalSince1970: 1797449394), run: "parallel (2)", recommendation: "On pace; keep steady"),
        SpendFirstRow(rank: 6, parallelCount: 2, account: UUID(uuidString: "00000000-0000-4000-8000-000000000021")!, providerName: "OpenAI API", accountLabel: "person-5", spendable: "200 USD · API credit", deadline: "17 Dec (in 7d 3h)", deadlineAt: Date(timeIntervalSince1970: 1797489688), run: "parallel (2)", recommendation: "Spend before 17 Dec; route API"),
        SpendFirstRow(rank: 7, parallelCount: 1, account: UUID(uuidString: "00000000-0000-4000-8000-000000000022")!, providerName: "OpenAI API", accountLabel: "person-6", spendable: "200 USD · API credit", deadline: "4 Jan 2027 (in 25d 12h)", deadlineAt: Date(timeIntervalSince1970: 1799075035), run: "next", recommendation: "Spend before 4 Jan 2027; route API"),
        SpendFirstRow(rank: 8, parallelCount: 1, account: UUID(uuidString: "00000000-0000-4000-8000-000000000024")!, providerName: "OpenAI API", accountLabel: "person-2", spendable: "136.09 USD · API credit", deadline: "8 Jan 2027 (in 29d 2h)", deadlineAt: Date(timeIntervalSince1970: 1799386149), run: "next", recommendation: "Spend before 8 Jan 2027; route API"),
    ]

    static let recommendations: [String] = [
        "1. Burn weekly first",
        "1. Burn weekly before Fri 05:00",
        "1. Burn weekly before Fri 05:00",
        "Behind pace; shift work here",
        "Redeem before expiry",
        "Redeem before expiry",
        "1. Burn weekly first",
        "Behind pace; shift work here",
        "Behind pace; shift work here",
        "Behind pace; shift work here",
        "Untouched; route work here",
        "1. Spend prepaid first",
        "Untouched; route work here",
        "On pace; keep steady",
        "Spend before 17 Dec; route API",
        "Spend before 4 Jan 2027; route API",
        "Spend before 8 Jan 2027; route API",
    ]
}
