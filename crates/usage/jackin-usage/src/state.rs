// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::accounts::{ConnectionError, FailureKind, RefreshFailure, UsageProvider};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionMode {
    PolledApi,
    PushStatusLine,
    BrowserSession,
    ManualBrowserCapture,
}

impl AcquisitionMode {
    pub const POLLED_TTL_SECS: i64 = 600;
    pub const BROWSER_SESSION_TTL_SECS: i64 = 3600;
    pub const BROWSER_CAPTURE_TTL_SECS: i64 = 86_400;

    pub fn from_account_kind(kind: &str) -> Result<Self, ConnectionError> {
        match kind {
            "oauth" | "key" | "hub" => Ok(Self::PolledApi),
            "statusline" => Ok(Self::PushStatusLine),
            "browser-session" => Ok(Self::BrowserSession),
            "browser-snapshot" => Ok(Self::ManualBrowserCapture),
            _ => Err(ConnectionError::Invalid),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PolledApi => "polled_api",
            Self::PushStatusLine => "push_status_line",
            Self::BrowserSession => "browser_session",
            Self::ManualBrowserCapture => "manual_browser_capture",
        }
    }

    pub const fn supports_active_refresh(self) -> bool {
        matches!(self, Self::PolledApi | Self::BrowserSession)
    }

    pub const fn freshness_ttl_secs(self) -> i64 {
        match self {
            Self::PolledApi | Self::PushStatusLine => Self::POLLED_TTL_SECS,
            Self::BrowserSession => Self::BROWSER_SESSION_TTL_SECS,
            Self::ManualBrowserCapture => Self::BROWSER_CAPTURE_TTL_SECS,
        }
    }

    pub const fn skip_reason(self) -> Option<SkipReason> {
        match self {
            Self::PolledApi | Self::BrowserSession => None,
            Self::PushStatusLine => Some(SkipReason::PushFeedOnly),
            Self::ManualBrowserCapture => Some(SkipReason::CaptureRequired),
        }
    }

    pub const fn tracking_label(self) -> &'static str {
        match self {
            Self::PolledApi => "live",
            Self::BrowserSession => "live (web)",
            Self::ManualBrowserCapture => "manual",
            Self::PushStatusLine => "hook",
        }
    }

    pub const fn source_description(self) -> &'static str {
        match self {
            Self::PolledApi => "live API",
            Self::BrowserSession => "live browser session",
            Self::ManualBrowserCapture => "manual browser snapshot (not auto-refreshed)",
            Self::PushStatusLine => "Antigravity status-line hook",
        }
    }

    pub const fn recovery_action(self, kind: FailureKind) -> RecoveryAction {
        match (self, kind) {
            (Self::PolledApi, FailureKind::Authentication) => RecoveryAction::Reconnect,
            (
                Self::BrowserSession | Self::ManualBrowserCapture,
                FailureKind::Parse | FailureKind::Authentication,
            ) => RecoveryAction::Recapture,
            (Self::PushStatusLine, _) => RecoveryAction::WaitForStatusLine,
            _ => RecoveryAction::RetryOrWait,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreshnessState {
    NeverRead,
    Fresh {
        fetched_at: i64,
    },
    Stale {
        fetched_at: i64,
    },
    PastReset {
        fetched_at: i64,
        oldest_reset_at: i64,
    },
}

pub const fn is_rolled_over(fetched_at: Option<i64>, resets_at: Option<i64>, now: i64) -> bool {
    matches!(
        (fetched_at, resets_at),
        (Some(fetched), Some(reset)) if reset > 0 && fetched < reset && reset <= now
    )
}

impl FreshnessState {
    pub fn evaluate(
        mode: AcquisitionMode,
        provider: UsageProvider,
        fetched_at: Option<i64>,
        snapshot: Option<&Value>,
        hidden: Option<&BTreeSet<String>>,
        now: i64,
    ) -> Self {
        let Some(fetched_at) = fetched_at else {
            return Self::NeverRead;
        };
        if let Some(resources) = snapshot.and_then(|v| v["resources"].as_object()) {
            let mut min_reset: Option<i64> = None;
            for (key, resource) in resources {
                if hidden.is_some_and(|set| set.contains(key)) {
                    continue;
                }
                if !matches!(resource["kind"].as_str(), Some("consumption" | "quota")) {
                    continue;
                }
                if matches!(
                    resource["status"].as_str(),
                    Some("unlimited" | "not_in_plan")
                ) {
                    continue;
                }
                let reset = crate::dashboard::visible_resource_reset(provider, key, resource, now);
                if is_rolled_over(Some(fetched_at), reset, now)
                    && let Some(r) = reset
                {
                    min_reset = Some(min_reset.map_or(r, |prev| prev.min(r)));
                }
            }
            if let Some(oldest_reset_at) = min_reset {
                return Self::PastReset {
                    fetched_at,
                    oldest_reset_at,
                };
            }
        }
        if now.saturating_sub(fetched_at) >= mode.freshness_ttl_secs() {
            Self::Stale { fetched_at }
        } else {
            Self::Fresh { fetched_at }
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NeverRead => "never_read",
            Self::Fresh { .. } => "fresh",
            Self::Stale { .. } => "stale",
            Self::PastReset { .. } => "past_reset",
        }
    }

    pub const fn fetched_at(self) -> Option<i64> {
        match self {
            Self::NeverRead => None,
            Self::Fresh { fetched_at }
            | Self::Stale { fetched_at }
            | Self::PastReset { fetched_at, .. } => Some(fetched_at),
        }
    }

    pub const fn oldest_reset_at(self) -> Option<i64> {
        match self {
            Self::PastReset {
                oldest_reset_at, ..
            } => Some(oldest_reset_at),
            Self::NeverRead | Self::Fresh { .. } | Self::Stale { .. } => None,
        }
    }

    pub const fn age(self, now: i64) -> Option<i64> {
        match self.fetched_at() {
            Some(at) => Some(now.saturating_sub(at)),
            None => None,
        }
    }

    pub const fn is_stale_with(self, outcome: &LastOutcome) -> bool {
        !matches!(self, Self::Fresh { .. }) || matches!(outcome, LastOutcome::Failed { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LastOutcome {
    Ok,
    Failed {
        kind: FailureKind,
        message: String,
        retry_at: Option<i64>,
        failed_at: Option<i64>,
    },
    CaptureRequired,
    RefreshSkipped {
        reason: SkipReason,
    },
}

impl LastOutcome {
    pub fn from_stored(
        failure: Option<&RefreshFailure>,
        snapshot: Option<&Value>,
        conceal_message: Option<&str>,
    ) -> Self {
        if let Some(f) = failure {
            return Self::Failed {
                kind: f.kind,
                message: conceal_message
                    .map_or_else(|| jackin_core::plain(&f.message), str::to_owned),
                retry_at: Some(f.retry_at),
                failed_at: f.failed_at,
            };
        }
        if let Some(notice) = snapshot.and_then(|s| s["notice"].as_str()) {
            return Self::Failed {
                kind: FailureKind::Limitation,
                message: conceal_message.map_or_else(|| jackin_core::plain(notice), str::to_owned),
                retry_at: None,
                failed_at: None,
            };
        }
        Self::Ok
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    PushFeedOnly,
    CaptureRequired,
    WithinPollCooldown,
    RateLimitHold { retry_at: i64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryAction {
    Reconnect,
    Recapture,
    WaitForStatusLine,
    RetryOrWait,
}
