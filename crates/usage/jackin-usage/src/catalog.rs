// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use crate::accounts::UsageProvider;

#[derive(Debug, Clone, Copy)]
pub struct UsageProduct {
    pub id: &'static str,
    pub name: &'static str,
    pub provider: UsageProvider,
}

impl UsageProvider {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::AnthropicPlatform => "Anthropic API",
            Self::ChatGpt => "OpenAI",
            Self::OpenAiPlatform => "OpenAI API",
            Self::Antigravity => "Google AI",
            Self::GoogleCloudBilling => "Google Cloud",
            Self::Muse => "Muse",
            Self::Grok => "Grok",
            Self::Kimi => "Kimi",
            Self::Zai => "Z.AI",
            Self::MiniMax => "MiniMax",
            Self::Mimo => "MiMo",
            Self::OpenCode => "OpenCode",
            Self::OpenRouter => "OpenRouter",
            Self::Boundless => "Boundless",
        }
    }

    pub fn is_generic_placeholder_label(self, label: &str) -> bool {
        let trimmed = label.trim();
        if trimmed.is_empty() {
            return true;
        }
        let lower = trimmed.to_ascii_lowercase();
        let display_lower = self.display_name().to_ascii_lowercase();
        if lower == "default"
            || lower == display_lower
            || lower == self.as_str().to_ascii_lowercase()
            || lower == format!("{display_lower} account")
        {
            return true;
        }
        match self {
            Self::Mimo => matches!(lower.as_str(), "mimo token plan" | "mimo balance"),
            Self::Kimi => lower == "kimi code",
            Self::MiniMax => matches!(lower.as_str(), "minimax token plan" | "minimax balance"),
            Self::Muse => lower == "muse code account",
            Self::ChatGpt => lower == "chatgpt account",
            Self::Antigravity => matches!(lower.as_str(), "google account" | "antigravity account"),
            Self::AnthropicPlatform
            | Self::OpenAiPlatform
            | Self::GoogleCloudBilling
            | Self::Claude
            | Self::Grok
            | Self::Zai
            | Self::OpenCode
            | Self::OpenRouter
            | Self::Boundless => false,
        }
    }
}

pub fn providers() -> impl Iterator<Item = UsageProduct> {
    UsageProvider::ALL.into_iter().map(|provider| UsageProduct {
        id: provider.as_str(),
        name: provider.display_name(),
        provider,
    })
}

#[derive(Debug, Clone, Copy)]
pub struct InfoProduct {
    pub id: &'static str,
    pub name: &'static str,
    pub reason: &'static str,
    pub hint: &'static str,
}

pub fn info_only() -> impl Iterator<Item = InfoProduct> {
    [InfoProduct {
        id: "gemini-app",
        name: "Gemini app (web)",
        reason: "chat limits are not tracked; there is no usage source",
        hint: "Google AI plan quotas appear under Google AI.",
    }]
    .into_iter()
}
