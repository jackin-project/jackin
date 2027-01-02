// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

enum ProviderKind: String, Codable, CaseIterable, Sendable {
    case claude
    case codex
    case muse
    case grok
    case kimi
    case zai
    case minimax
    case mimo
    case antigravity
    case opencode
    case openrouter
    case anthropicPlatform
    case openaiPlatform
    case googleCloudBilling
    case other

    var displayName: String {
        switch self {
        case .claude: "Claude"
        case .codex: "Codex"
        case .muse: "Muse Code"
        case .grok: "Grok"
        case .kimi: "Kimi"
        case .zai: "Z.ai"
        case .minimax: "MiniMax"
        case .mimo: "MiMo"
        case .antigravity: "Antigravity"
        case .opencode: "OpenCode"
        case .openrouter: "OpenRouter"
        case .anthropicPlatform: "Anthropic API"
        case .openaiPlatform: "OpenAI Platform"
        case .googleCloudBilling: "Google Cloud Billing"
        case .other: "Other"
        }
    }

    var jackinID: String? {
        switch self {
        case .anthropicPlatform: "anthropic-platform"
        case .openaiPlatform: "openai-platform"
        case .googleCloudBilling: "google-cloud-billing"
        case .other: nil
        default: rawValue
        }
    }

    static let connectable: [ProviderKind] = allCases.filter { $0.jackinID != nil }
}
