// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI
import XCTest
@testable import JackinUsage

@MainActor
final class UsageBreakdownDetailTests: QuietWindowTestCase {
    private static let provider = Provider(id: "codex", kind: .codex)

    private func breakdown(_ values: [UsageMeasure: Double]) throws -> UsageBreakdown {
        var history = UsageHistory(calendar: .current, asOf: Date())
        history.days[Calendar.current.startOfDay(for: Date())] = UsageDay(totals: UsageTotals(values: values))
        return try XCTUnwrap(UsageBreakdown(.today, in: history))
    }

    func testTheWidestTokenLegendFitsInsideThePopover() throws {
        let wide = try breakdown([
            .spend: 857.56, .tokens: 991.9e6 * 5, .inputTokens: 824.2e6, .cacheReadTokens: 999.9e6,
            .cacheWriteTokens: 891.9e6, .outputTokens: 793.6e6, .reasoningTokens: 693.6e6,
        ])
        let content = UsageBreakdownContent(breakdown: wide, provider: Self.provider, figure: .cost).fixedSize()
        let needed = NSHostingView(rootView: content).fittingSize.width
        XCTAssertLessThanOrEqual(needed, UsageBreakdownDetail.width - 2 * UsageBreakdownDetail.padding)
    }

    func testTheEmptyMessageWrapsOntoBalancedLines() throws {
        let provider = Provider(id: "openrouter", kind: .openrouter)
        let detail = UsageBreakdownDetail(
            content: .reported(try breakdown([.credits: 0])), provider: provider, onCopy: { _, _ in false }
        )
        .environment(\.reduceAnimations, true)
        .background(Color.white)
        .environment(\.colorScheme, .light)
        let renderer = ImageRenderer(content: detail)
        renderer.scale = 2
        let rep = NSBitmapImageRep(cgImage: try XCTUnwrap(renderer.cgImage))
        let leading = Int((UsageBreakdownDetail.padding + 4) * renderer.scale)
        let widest = (0..<rep.pixelsHigh).compactMap { y -> Int? in
            let inked = (0..<rep.pixelsWide).filter { x in rep.colorAt(x: x, y: y)!.usingColorSpace(.deviceRGB)!.brightnessComponent < 0.5 }
            guard let first = inked.first, let last = inked.last, first > leading else { return nil }
            return last - first
        }.max() ?? 0

        let message = "\(provider.displayName) didn't report any data for this range."
        let oneLine = NSHostingView(rootView: Text(message).font(.system(size: 13, weight: .semibold)).fixedSize()).fittingSize.width
        XCTAssertGreaterThan(oneLine, UsageBreakdownDetail.width - 2 * UsageBreakdownDetail.padding, "the message needs two lines")
        XCTAssertLessThan(CGFloat(widest) / renderer.scale, oneLine / 2 + 24, "its longest line is about half the message")
    }

    func testOnlyARangeOfZerosIsEmpty() throws {
        let zeros = try breakdown([.credits: 0, .tokens: 0])
        XCTAssertTrue(zeros.isEmpty)

        let spendOnly = try breakdown([.spend: 0, .byokSpend: 0])
        XCTAssertTrue(spendOnly.isEmpty, "a zero charge and nothing else leaves nothing to show")

        let totals = try breakdown([.credits: 0, .tokens: 766_600_000])
        XCTAssertFalse(totals.isEmpty, "tokens without a charge are still usage")
    }

    func testOpenRouterBreakdownWithCostTokensToggleBYOKAndLongModelNamesFitsPopover() async throws {
        useAccessibilityTree()
        var history = UsageHistory(calendar: .utc, asOf: Date())
        history.reported[.priorDays(30)] = UsageTotals(values: [
            .spend: 12.34, .byokSpend: 1.50, .tokens: 73_000,
            .inputTokens: 42_000, .cacheReadTokens: 20_000, .outputTokens: 9_000, .reasoningTokens: 2_000,
        ])
        history.reportedModels[.priorDays(30)] = [
            "anthropic/claude-sonnet-4.5-very-long-model-name": UsageTotals(values: [.spend: 8.10, .tokens: 45_000]),
            "openai/gpt-5.4-preview-extended-name": UsageTotals(values: [.spend: 4.24, .tokens: 28_000]),
        ]
        let prior = UsageBreakdown(.priorDays(30), in: history)
        XCTAssertEqual(prior.modelFigures, [.cost, .tokens])

        let nonTruncating = UsageBreakdown(
            .priorDays(30),
            in: UsageHistory(
                calendar: .utc,
                asOf: Date(),
                reported: [
                    .priorDays(30): UsageTotals(values: [
                        .spend: 857.56, .byokSpend: 12.50, .tokens: 4_959_500_000,
                        .inputTokens: 824.2e6, .cacheReadTokens: 999.9e6, .cacheWriteTokens: 891.9e6,
                        .outputTokens: 793.6e6, .reasoningTokens: 693.6e6,
                    ]),
                ],
                reportedModels: [
                    .priorDays(30): [
                        "claude": UsageTotals(values: [.spend: 500, .tokens: 3_000_000_000]),
                        "gpt": UsageTotals(values: [.spend: 357.56, .tokens: 1_959_500_000]),
                    ],
                ]
            )
        )
        let chromeContent = UsageBreakdownContent(
            breakdown: nonTruncating, provider: Provider(id: "openrouter", kind: .openrouter), figure: .cost, onPickFigure: { _ in }
        ).fixedSize()
        let chromeNeeded = NSHostingView(rootView: chromeContent).fittingSize.width
        XCTAssertLessThanOrEqual(chromeNeeded, UsageBreakdownDetail.width - 2 * UsageBreakdownDetail.padding)

        let defaults = isolatedDefaults()
        let openrouter = Provider(id: "openrouter", kind: .openrouter)
        func texts(for figure: ModelFigure) async throws -> (width: CGFloat, labels: [String]) {
            defaults.set(figure.rawValue, forKey: ModelFigure.key)
            let detail = UsageBreakdownDetail(content: .reported(prior), provider: openrouter, onCopy: { _, _ in false })
                .defaultAppStorage(defaults)
                .environment(\.reduceAnimations, true)
            let (window, host) = show(detail)
            defer { window.close() }
            try await waitUntil {
                accessibilityNodes(in: host).contains { node in
                    let text = node.value(forKey: "accessibilityValue") as? String ?? node.value(forKey: "accessibilityLabel") as? String
                    return text == "Prior 30 Days"
                }
            }
            let labels = accessibilityNodes(in: host).compactMap { node in
                node.value(forKey: "accessibilityValue") as? String ?? node.value(forKey: "accessibilityLabel") as? String
            }
            return (host.fittingSize.width, labels)
        }

        let costView = try await texts(for: .cost)
        XCTAssertLessThanOrEqual(costView.width, UsageBreakdownDetail.width)
        XCTAssertTrue(costView.labels.contains { $0.contains("$1.50 BYOK") }, "\(costView.labels)")
        XCTAssertTrue(costView.labels.contains { $0.contains("$8.10") }, "\(costView.labels)")
        XCTAssertTrue(costView.labels.contains("Cost") && costView.labels.contains("Tokens"), "\(costView.labels)")

        let tokensView = try await texts(for: .tokens)
        XCTAssertLessThanOrEqual(tokensView.width, UsageBreakdownDetail.width)
        XCTAssertTrue(tokensView.labels.contains { $0.contains("45K") }, "\(tokensView.labels)")
        XCTAssertFalse(tokensView.labels.contains { $0.contains("$8.10") }, "\(tokensView.labels)")

        let noByokTokensOnly = UsageBreakdown(
            .priorDays(30),
            in: UsageHistory(
                calendar: .utc,
                asOf: Date(),
                reported: [.priorDays(30): UsageTotals(values: [.spend: 4.0, .byokSpend: 0, .tokens: 10_000])],
                reportedModels: [.priorDays(30): ["openai/gpt-5.4": UsageTotals(values: [.tokens: 10_000])]]
            )
        )
        let (singleWindow, singleHost) = show(
            UsageBreakdownDetail(content: .reported(noByokTokensOnly), provider: openrouter, onCopy: { _, _ in false })
                .defaultAppStorage(defaults)
                .environment(\.reduceAnimations, true)
        )
        defer { singleWindow.close() }
        try await waitUntil {
            accessibilityNodes(in: singleHost).contains { node in
                let text = node.value(forKey: "accessibilityValue") as? String ?? node.value(forKey: "accessibilityLabel") as? String
                return text == "Prior 30 Days"
            }
        }
        let singleLabels = accessibilityNodes(in: singleHost).compactMap { node in
            node.value(forKey: "accessibilityValue") as? String ?? node.value(forKey: "accessibilityLabel") as? String
        }
        XCTAssertFalse(singleLabels.contains { $0.contains("BYOK") }, "\(singleLabels)")
        XCTAssertFalse(singleLabels.contains("Cost"), "\(singleLabels)")
    }
}
