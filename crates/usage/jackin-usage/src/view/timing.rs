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
    pub(super) span: i64,
    pub(super) claims: i64,
}

impl Work {
    pub(super) fn claim(due: Timestamp) -> Self {
        Self {
            secs: 0,
            due,
            span: 0,
            claims: 1,
        }
    }

    pub(super) fn spanning(mut self, claims: i64, full: i64) -> Self {
        self.claims = claims.max(1);
        self.span = full.saturating_mul(self.claims - 1).clamp(0, MAX_WORK);
        self
    }

    pub(super) fn windows(count: u128, full: i64, due: Timestamp) -> Self {
        Self {
            secs: full
                .saturating_mul(i64::try_from(count).unwrap_or(i64::MAX))
                .min(MAX_WORK),
            due,
            span: full
                .saturating_mul(i64::try_from(count.saturating_sub(1)).unwrap_or(i64::MAX))
                .min(MAX_WORK),
            claims: i64::try_from(count).unwrap_or(i64::MAX).max(1),
        }
    }

    pub(super) fn fraction(left: f64, full: i64, due: Timestamp) -> Self {
        Self {
            secs: ((left.max(0.0) * full as f64).round() as i64).min(MAX_WORK),
            due,
            span: 0,
            claims: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Timing {
    pub(super) available_at: Timestamp,
    pub(super) start_by: Timestamp,
}

impl Timing {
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

#[derive(Clone, Copy, Debug)]
pub(super) struct Claims {
    pub(super) count: i64,
    pub(super) span: i64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Job {
    pub(super) secs: i64,
    pub(super) release: Timestamp,
    pub(super) due: Timestamp,
    pub(super) chained: bool,
    pub(super) claims: Option<Claims>,
    pub(super) refill: bool,
    pub(super) gate: Option<Timestamp>,
}

#[derive(Clone, Debug)]
pub(super) struct Timeline {
    pub(super) order: Vec<usize>,
    pub(super) start_by: Timestamp,
    pub(super) feasible: bool,
}

struct Run {
    order: Vec<usize>,
    met: bool,
}

fn run(start: i64, jobs: &[Job]) -> Run {
    let refill = jobs.iter().position(|job| job.refill);
    let chain: Vec<usize> = (0..jobs.len()).filter(|&i| jobs[i].chained).collect();
    let mut done = vec![false; jobs.len()];
    let mut head = 0;
    let mut order = Vec::with_capacity(jobs.len());
    let mut met = true;
    let mut now = start;
    while order.len() < jobs.len() {
        let candidates: Vec<usize> = chain
            .get(head)
            .copied()
            .into_iter()
            .chain((0..jobs.len()).filter(|&i| !jobs[i].chained && !done[i]))
            .collect();
        let blocked = |i: usize, at: i64| {
            jobs[i].gate.is_some_and(|gate| at >= gate.0)
                && refill.is_some_and(|r| r != i && !done[r])
        };
        let ready = candidates
            .iter()
            .copied()
            .filter(|&i| jobs[i].release.0 <= now && !blocked(i, now))
            .min_by_key(|&i| (jobs[i].due, !jobs[i].chained, i));
        let pick = if let Some(pick) = ready {
            pick
        } else {
            let wake = candidates
                .iter()
                .copied()
                .filter(|&i| jobs[i].release.0 > now && !blocked(i, jobs[i].release.0))
                .map(|i| jobs[i].release.0)
                .min();
            if let Some(wake) = wake {
                now = wake;
                continue;
            }
            let Some(pick) = candidates.iter().copied().min_by_key(|&i| (jobs[i].due, i)) else {
                break;
            };
            pick
        };
        now = now.max(jobs[pick].release.0);
        let job = jobs[pick];
        let mut inline = Vec::new();
        if let Some(claims) = job.claims {
            let windows = (claims.count - 1).max(0);
            let unit = if windows > 0 {
                claims.span / windows
            } else {
                0
            };
            let mut left = job.secs;
            let mut pending = refill.filter(|&r| r != pick && !done[r]);
            let mut k = 0;
            loop {
                if let (Some(r), Some(gate)) = (pending, job.gate)
                    && now >= gate.0
                {
                    now = now.saturating_add(jobs[r].secs);
                    done[r] = true;
                    inline.push(r);
                    pending = None;
                }
                let quiet = match (pending, job.gate) {
                    (Some(_), Some(gate)) => now.saturating_add(left) <= gate.0,
                    _ => true,
                };
                if quiet || unit == 0 || k == windows {
                    let last = unit.saturating_mul(windows - k);
                    met &= now.saturating_add(last) <= job.due.0;
                    now = now.saturating_add(left);
                    break;
                }
                met &= now <= job.due.0;
                let burn = unit.min(left);
                left -= burn;
                let mut end = now.saturating_add(burn);
                if let (Some(r), Some(gate)) = (pending, job.gate)
                    && now < gate.0
                    && end > gate.0
                {
                    end = gate.0.saturating_add(jobs[r].secs);
                    done[r] = true;
                    inline.push(r);
                    pending = None;
                }
                now = end;
                k += 1;
            }
        } else {
            now = now.saturating_add(job.secs);
            met &= now <= job.due.0;
        }
        done[pick] = true;
        order.push(pick);
        order.append(&mut inline);
        if jobs[pick].chained {
            head += 1;
        }
    }
    Run { order, met }
}

pub(super) fn timeline(now: Timestamp, jobs: &[Job]) -> Option<Timeline> {
    let latest = jobs.iter().map(|job| job.due).max()?.max(now);
    let first = run(now.0, jobs);
    if !first.met {
        return Some(Timeline {
            order: first.order,
            start_by: now,
            feasible: false,
        });
    }
    let (mut ok, mut late) = (now.0, latest.0);
    if run(late, jobs).met {
        ok = late;
    } else {
        while late - ok > 1 {
            let mid = ok + (late - ok) / 2;
            if run(mid, jobs).met {
                ok = mid;
            } else {
                late = mid;
            }
        }
    }
    Some(Timeline {
        order: run(ok, jobs).order,
        start_by: Timestamp(ok),
        feasible: true,
    })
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
