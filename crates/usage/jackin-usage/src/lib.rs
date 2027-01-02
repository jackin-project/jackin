// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

pub mod accounts;
pub mod admin_api;
mod antigravity_quota;
pub mod antigravity_statusline;
pub mod browser;
pub mod browser_bridge;
pub mod browser_capture;
mod cache;
pub mod catalog;
pub mod connected;
mod credential;
mod credits;
pub mod dashboard;
mod deps;
pub mod device_login;
mod dispatch;
pub mod export;
pub mod fx;
pub mod grants;
mod host;
pub mod local;
mod model;
pub mod onboarding;
pub mod presentation;
pub mod profile_capture;
pub mod quota;
mod request;
pub mod resets;
pub mod snapshot;
pub mod state;
mod text;
pub mod view;
mod window;

pub use accounts::claude_inter_account_delay;
pub use deps::*;
pub use host::*;
pub use model::*;
pub use request::*;
pub use state::{AcquisitionMode, FreshnessState, LastOutcome, RecoveryAction, SkipReason};

fn current_activity(activity: &serde_json::Value, now: i64) -> bool {
    time::OffsetDateTime::from_unix_timestamp(now)
        .is_ok_and(|date| activity["as_of"].as_str() == Some(date.date().to_string().as_str()))
}
