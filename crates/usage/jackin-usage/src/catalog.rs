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
        }
    }

    pub fn metric_group(self) -> &'static str {
        self.display_name()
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
