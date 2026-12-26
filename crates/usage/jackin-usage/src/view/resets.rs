// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use jackin_core::Timestamp;

use super::model::{AccountQuota, Note, ResetCredit, ResetStatus};

pub(super) fn reset_credits(account: &AccountQuota) -> impl Iterator<Item = &ResetCredit> {
    account
        .notes
        .iter()
        .filter_map(|note| match note {
            Note::Resets(credits) => Some(credits),
            _ => None,
        })
        .flatten()
}

pub(super) fn reset_buckets(
    account: &AccountQuota,
    now: Timestamp,
) -> Vec<((&str, bool, Timestamp), u128)> {
    let mut buckets = BTreeMap::new();
    for credit in reset_credits(account) {
        if credit.remaining == 0 || credit.expires_at <= now {
            continue;
        }
        let queued = match credit.status {
            ResetStatus::Ready => false,
            ResetStatus::Queued => true,
            ResetStatus::Unavailable | ResetStatus::Unverified => continue,
        };
        *buckets
            .entry((credit.kind.as_str(), queued, credit.expires_at))
            .or_default() += u128::from(credit.remaining);
    }
    let mut sorted: Vec<_> = buckets.into_iter().collect();
    sorted.sort_by(|((ak, aq, ae), _), ((bk, bq, be), _)| (ae, aq, ak).cmp(&(be, bq, bk)));
    sorted
}

pub(super) fn kind_label(kind: &str) -> String {
    if kind == "reset" {
        return "Limit".to_owned();
    }
    let mut chars = kind.chars();
    chars
        .next()
        .into_iter()
        .flat_map(char::to_uppercase)
        .chain(chars)
        .collect()
}
