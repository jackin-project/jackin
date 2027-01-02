// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jackin_core::Secret;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::ConnectionError;
use crate::state::AcquisitionMode;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct Email(String);

impl Email {
    pub fn parse(value: &str) -> Option<Self> {
        jackin_core::AccountEmail::parse(value).map(|email| Self(email.as_str().to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Email {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for Email {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for Email {
    type Err = ConnectionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or(ConnectionError::InvalidEmail)
    }
}

impl<'de> Deserialize<'de> for Email {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).ok_or_else(|| serde::de::Error::custom("invalid account email address"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EmailSource {
    Provider,
    User,
}

impl EmailSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::User => "user",
        }
    }
}

impl fmt::Display for EmailSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for EmailSource {
    type Err = ConnectionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "provider" => Ok(Self::Provider),
            "user" => Ok(Self::User),
            _ => Err(ConnectionError::Invalid),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageProvider {
    Claude,
    #[serde(rename = "codex")]
    ChatGpt,
    Muse,
    Grok,
    Kimi,
    Zai,
    MiniMax,
    Mimo,
    Antigravity,
    OpenCode,
    OpenRouter,
    #[serde(rename = "anthropic-platform")]
    AnthropicPlatform,
    #[serde(rename = "openai-platform")]
    OpenAiPlatform,
    #[serde(rename = "google-cloud-billing")]
    GoogleCloudBilling,
    Boundless,
}

impl UsageProvider {
    pub const ALL: [Self; 15] = [
        Self::Claude,
        Self::ChatGpt,
        Self::Muse,
        Self::Grok,
        Self::Kimi,
        Self::Zai,
        Self::MiniMax,
        Self::Mimo,
        Self::Antigravity,
        Self::OpenCode,
        Self::OpenRouter,
        Self::AnthropicPlatform,
        Self::OpenAiPlatform,
        Self::GoogleCloudBilling,
        Self::Boundless,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::ChatGpt => "codex",
            Self::Muse => "muse",
            Self::Grok => "grok",
            Self::Kimi => "kimi",
            Self::Zai => "zai",
            Self::MiniMax => "minimax",
            Self::Mimo => "mimo",
            Self::Antigravity => "antigravity",
            Self::OpenCode => "opencode",
            Self::OpenRouter => "openrouter",
            Self::AnthropicPlatform => "anthropic-platform",
            Self::OpenAiPlatform => "openai-platform",
            Self::GoogleCloudBilling => "google-cloud-billing",
            Self::Boundless => "boundless",
        }
    }

    pub const fn is_provider_email_sourced(self) -> bool {
        matches!(
            self,
            Self::Claude
                | Self::ChatGpt
                | Self::Muse
                | Self::Grok
                | Self::OpenCode
                | Self::Antigravity
        )
    }

    pub const fn default_acquisition(self) -> AcquisitionMode {
        match self {
            Self::AnthropicPlatform | Self::OpenAiPlatform | Self::GoogleCloudBilling => {
                AcquisitionMode::BrowserCapture
            }
            Self::Claude
            | Self::ChatGpt
            | Self::Muse
            | Self::Grok
            | Self::Kimi
            | Self::Zai
            | Self::MiniMax
            | Self::Mimo
            | Self::Antigravity
            | Self::OpenCode
            | Self::OpenRouter
            | Self::Boundless => AcquisitionMode::PolledApi,
        }
    }
}

impl fmt::Display for UsageProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for UsageProvider {
    type Err = ConnectionError;
    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|p| p.as_str() == name)
            .ok_or(ConnectionError::Provider)
    }
}

#[derive(Clone)]
pub enum CandidateIdentity {
    OAuth(Option<String>),
    ApiKey(KeyFingerprint),
    BrowserSnapshot(String),
}

#[derive(Clone)]
pub struct KeyFingerprint(String);

impl fmt::Debug for KeyFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KeyFingerprint(<redacted>)")
    }
}

impl fmt::Debug for CandidateIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OAuth(_) => "OAuth(<redacted>)",
            Self::ApiKey(_) => "ApiKey(<redacted>)",
            Self::BrowserSnapshot(_) => "BrowserSnapshot(<non-secret>)",
        })
    }
}

impl CandidateIdentity {
    pub fn api_key(key: &Secret) -> Self {
        Self::ApiKey(KeyFingerprint(
            URL_SAFE_NO_PAD.encode(Sha256::digest(key.expose().as_bytes())),
        ))
    }

    pub(super) fn parts(
        &self,
        provider: UsageProvider,
    ) -> Result<(&'static str, Option<Cow<'_, str>>), ConnectionError> {
        use UsageProvider::{
            AnthropicPlatform, Antigravity, Boundless, ChatGpt, Claude, GoogleCloudBilling, Grok,
            Kimi, Mimo, MiniMax, Muse, OpenAiPlatform, OpenCode, OpenRouter, Zai,
        };
        match (self, provider) {
            (
                Self::OAuth(id),
                Claude | ChatGpt | Muse | Grok | OpenCode | Kimi | MiniMax | Antigravity,
            ) => Ok((
                "oauth",
                id.as_deref().filter(|id| !id.is_empty()).map(Cow::Borrowed),
            )),
            (Self::ApiKey(key), Zai | OpenRouter | Mimo | MiniMax | Kimi | Boundless) => {
                Ok(("key", Some(Cow::Borrowed(&key.0))))
            }
            (Self::BrowserSnapshot(id), AnthropicPlatform) => {
                let canonical = crate::browser_capture::canonical_anthropic_org(id)
                    .ok_or(ConnectionError::Invalid)?;
                Ok(("browser-snapshot", Some(Cow::Owned(canonical))))
            }
            (Self::BrowserSnapshot(id), OpenAiPlatform) => {
                let id = id.trim();
                let valid = id.strip_prefix("org-").is_some_and(|suffix| {
                    suffix
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphanumeric)
                        && suffix
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                });
                if id.len() > 128 || !valid {
                    return Err(ConnectionError::Invalid);
                }
                Ok(("browser-snapshot", Some(Cow::Borrowed(id))))
            }
            (Self::BrowserSnapshot(id), GoogleCloudBilling) => {
                let id = id.trim();
                let id = id.strip_prefix("billingAccounts/").unwrap_or(id);
                if id.len() != 20
                    || !id.bytes().enumerate().all(|(index, byte)| match index {
                        6 | 13 => byte == b'-',
                        _ => byte.is_ascii_digit() || matches!(byte, b'A'..=b'F'),
                    })
                {
                    return Err(ConnectionError::Invalid);
                }
                Ok(("browser-snapshot", Some(Cow::Borrowed(id))))
            }
            _ => Err(ConnectionError::CredentialKind),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountPreferences {
    pub pinned: BTreeSet<String>,
    pub hidden: BTreeSet<String>,
    pub metric_order: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConnectedAccount {
    pub id: Uuid,
    pub provider: UsageProvider,
    #[serde(default)]
    pub email: Option<Email>,
    #[serde(default)]
    pub email_source: Option<EmailSource>,
    pub label: String,
    pub position: i64,
    pub preferences: AccountPreferences,
    pub acquisition: AcquisitionMode,
}

impl ConnectedAccount {
    pub fn email_str(&self) -> Option<&str> {
        self.email.as_ref().map(Email::as_str)
    }

    pub fn display_name(&self) -> String {
        format_account_display(self.email.as_ref().map(Email::as_str), &self.label)
    }
}

pub fn format_account_display(email: Option<&str>, label: &str) -> String {
    match (email, label.trim()) {
        (Some(email), "") => email.to_owned(),
        (Some(email), nickname) if nickname.eq_ignore_ascii_case(email) => email.to_owned(),
        (Some(email), nickname) => format!("{email} · {nickname}"),
        (None, "") => "no email".to_owned(),
        (None, nickname) => format!("no email · {nickname}"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CredentialVersion(pub(super) Uuid);
