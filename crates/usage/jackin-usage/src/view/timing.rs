// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use serde::Serialize;

const DAY: i64 = 86_400;
const MAX_WORK: i64 = 3_650 * DAY;
const WINDOW_PARTS: i64 = 7;
const GROUP_SECS: i64 = 7_200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StartState {
    Now,
    From,
    By,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Work {
    pub(super) secs: i64,
    pub(super) due: Timestamp,
}

impl Work {
    pub(super) fn claim(due: Timestamp) -> Self {
        Self { secs: 0, due }
    }

    pub(super) fn windows(count: u128, full: i64, due: Timestamp) -> Self {
        Self {
            secs: full
                .saturating_mul(i64::try_from(count).unwrap_or(i64::MAX))
                .min(MAX_WORK),
            due,
        }
    }

    pub(super) fn fraction(left: f64, full: i64, due: Timestamp) -> Self {
        Self {
            secs: ((left.max(0.0) * full as f64).round() as i64).min(MAX_WORK),
            due,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Timing {
    pub(super) available_at: Timestamp,
    pub(super) start_by: Timestamp,
}

impl Timing {
    pub(super) fn new(now: Timestamp, available_at: Timestamp, chain: &[Work]) -> Option<Self> {
        Some(Self {
            available_at: available_at.max(now),
            start_by: start_by(chain)?,
        })
    }

    pub(super) fn state(&self, now: Timestamp) -> StartState {
        if self.available_at.max(self.start_by) <= now {
            StartState::Now
        } else if self.available_at > now {
            StartState::From
        } else {
            StartState::By
        }
    }

    pub(super) fn key(&self, now: Timestamp) -> Timestamp {
        now.max(self.available_at).max(self.start_by)
    }
}

pub(super) fn window_secs(window_secs: Option<u32>) -> i64 {
    window_secs
        .filter(|&secs| secs > 0)
        .map_or(WINDOW_PARTS * DAY, i64::from)
}

pub(super) fn full_burn_secs(window: Option<u32>) -> i64 {
    (window_secs(window) / WINDOW_PARTS).max(1)
}

pub(super) fn refill(
    pool_resets_at: Timestamp,
    cover_resets_at: Option<Timestamp>,
    full: i64,
) -> f64 {
    cover_resets_at
        .filter(|&at| at < pool_resets_at)
        .map_or(0.0, |at| (pool_resets_at.0 - at.0) as f64 / full as f64)
}

pub(super) fn start_by(chain: &[Work]) -> Option<Timestamp> {
    chain
        .iter()
        .map(|item| {
            let total: i64 = chain
                .iter()
                .filter(|other| other.due <= item.due)
                .fold(0_i64, |sum, other| sum.saturating_add(other.secs));
            Timestamp(item.due.0.saturating_sub(total))
        })
        .min()
}

pub(super) fn same_group(leader: Timestamp, key: Timestamp) -> bool {
    key.0.abs_diff(leader.0) <= GROUP_SECS.unsigned_abs()
}

pub(super) fn span_text(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 3_600 {
        return format!("{}m", ((secs + 30) / 60).max(1));
    }
    let hours = secs.saturating_add(1_800) / 3_600;
    if hours >= 48 {
        format!("{}d {}h", hours / 24, hours % 24)
    } else {
        format!("{hours}h")
    }
}
