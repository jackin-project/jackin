// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_usage::LastOutcome;
use jackin_usage::accounts::FailureKind;
use jackin_usage::view::render;
use jackin_usage::view::{Ctx, Note, Report, ResetCredit, ResetStatus, Role, report};
use uuid::Uuid;

use super::NOW;
use super::priority::{account, at, meter, view};

const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;

fn bucket(kind: &str, status: ResetStatus, remaining: u64, expires_at: Timestamp) -> ResetCredit {
    ResetCredit {
        kind: kind.to_owned(),
        status,
        remaining,
        expires_at,
        index: 0,
    }
}

#[test]
fn limit_resets_group_and_sort_ready_and_queued_credits_inline_on_subscriptions() {
    use ResetStatus::{Queued, Ready, Unavailable};

    let now = at(0);
    let soon = at(HOUR);
    let mut primary = account(
        0x1000_0000_0000_0000_0000_0000_0000_0001,
        "work",
        vec![
            Note::Resets(vec![
                bucket("weekly", Queued, 7, soon),
                bucket("weekly", Ready, 2, soon),
                bucket("fable", Ready, 4, soon),
                bucket("weekly", Ready, 1, at(4 * DAY)),
                bucket("weekly", Ready, 0, soon),
                bucket("weekly", Ready, 100, now),
                bucket("weekly", Queued, 100, now),
                bucket("weekly", Unavailable, 100, soon),
            ]),
            Note::Resets(vec![bucket("weekly", Ready, 3, soon)]),
        ],
        vec![meter("Weekly", Role::Overall, 0.30, Some(at(3 * HOUR)))],
    );
    let dup_id = Uuid::from_u128(0x2000_0000_0000_0000_0000_0000_0000_0002);
    primary.duplicates = vec![dup_id];
    let mut duplicate = account(
        0x2000_0000_0000_0000_0000_0000_0000_0002,
        "work",
        vec![Note::Resets(vec![bucket("weekly", Ready, 100, soon)])],
        Vec::new(),
    );
    duplicate.duplicates = vec![primary.id];
    let mut failed = account(
        0x3000_0000_0000_0000_0000_0000_0000_0003,
        "failed",
        vec![Note::Resets(vec![bucket("weekly", Ready, 100, soon)])],
        Vec::new(),
    );
    failed.outcome = LastOutcome::Failed {
        kind: FailureKind::Authentication,
        message: "sign in again".to_owned(),
        failed_at: Some(NOW.0),
        retry_at: None,
    };
    let view = view(vec![primary, duplicate, failed]);
    for kind in [Report::Usage, Report::Snapshot] {
        let wide = render::plain(&report(&view, &Ctx::new(120), kind));
        let narrow = render::plain(&report(&view, &Ctx::new(119), kind));
        assert!(!wide.contains("Limit resets ("), "{wide}");
        assert!(wide.contains("Fable reset"), "{wide}");
        assert!(wide.contains("4 ready"), "{wide}");
        assert!(wide.contains("5 ready"), "{wide}");
        assert!(wide.contains("7 queued"), "{wide}");
        assert!(wide.contains("1 ready"), "{wide}");
        let subscriptions = wide
            .split("Subscriptions")
            .nth(1)
            .expect("Subscriptions section");
        let primary_block = subscriptions
            .split("work #20000000")
            .next()
            .expect("primary account block");
        assert!(!primary_block.contains("100 ready"), "{primary_block}");
        assert!(!narrow.contains("Limit resets ("), "{narrow}");
        let fable_pos = primary_block.find("Fable reset").unwrap_or(usize::MAX);
        let weekly_ready_pos = primary_block.find("5 ready").unwrap_or(usize::MAX);
        let weekly_queued_pos = primary_block.find("7 queued").unwrap_or(usize::MAX);
        let later_pos = primary_block.find("1 ready").unwrap_or(usize::MAX);
        assert!(fable_pos < weekly_ready_pos, "{primary_block}");
        assert!(weekly_ready_pos < weekly_queued_pos, "{primary_block}");
        assert!(weekly_queued_pos < later_pos, "{primary_block}");
    }
    let details = render::plain(&report(&view, &Ctx::new(120), Report::Details));
    assert!(!details.contains("Limit resets ("), "{details}");
    assert!(details.contains("Fable reset"), "{details}");
    assert!(details.contains("7 queued"), "{details}");
}
