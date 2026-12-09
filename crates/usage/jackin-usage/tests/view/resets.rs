// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_usage::LastOutcome;
use jackin_usage::accounts::FailureKind;
use jackin_usage::view::render;
use jackin_usage::view::{
    Ctx, Note, RESETS_MIN_WIDTH, Report, ResetCredit, ResetStatus, Role, Tone, report, resets_lines,
};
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
fn limit_resets_group_and_sort_ready_and_queued_credits_for_canonical_accounts() {
    use ResetStatus::{Queued, Ready, Unavailable};

    let now = at(0);
    let soon = at(HOUR);
    let mut primary = account(
        1,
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
    primary.duplicates = vec![Uuid::from_u128(2)];
    let mut duplicate = account(
        2,
        "work",
        vec![Note::Resets(vec![bucket("weekly", Ready, 100, soon)])],
        Vec::new(),
    );
    duplicate.duplicates = vec![primary.id];
    let mut failed = account(
        3,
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
    let lines = resets_lines(&view, &Ctx::new(120));
    assert_eq!(lines[0].text(), "Limit resets (4)");
    assert!(lines.iter().all(|line| line.width() <= 120));
    let cell = |row: usize, column: usize| &lines[row + 4].0[column * 3 + 1];
    assert_eq!(lines[2].0[13].text, "   In");
    assert_eq!(cell(0, 2).text.trim(), "Fable");
    assert_eq!(cell(0, 3).text.trim(), "4 ready");
    assert_eq!(cell(1, 3).text.trim(), "5 ready");
    assert_eq!(cell(1, 3).tone, Tone::Plain);
    assert_eq!(cell(1, 4).text, "1h 0m");
    assert_eq!(cell(1, 4).tone, Tone::Crit);
    assert_eq!(cell(1, 5).text.trim(), "Today 23:37");
    assert_eq!(cell(1, 5).tone, Tone::Plain);
    assert_eq!(
        cell(1, 6).text.trim(),
        "Burn 70% weekly & claim by Today 23:37"
    );
    assert_eq!(cell(1, 6).tone, Tone::Crit);
    assert_eq!(cell(2, 3).text.trim(), "7 queued");
    assert_eq!(cell(2, 6).text.trim(), "Queued behind active");
    for column in 3..=6 {
        assert_eq!(cell(2, column).tone, Tone::Dim);
    }
    assert_eq!(cell(3, 4).tone, Tone::Plain);
    assert_eq!(cell(3, 6).text.trim(), "Hold; weekly 30% used");
    assert_eq!(cell(3, 6).tone, Tone::Dim);

    assert_eq!(RESETS_MIN_WIDTH, 120);
    for kind in [Report::Usage, Report::Snapshot] {
        let wide = render::plain(&report(&view, &Ctx::new(120), kind));
        let narrow = render::plain(&report(&view, &Ctx::new(119), kind));
        assert!(!wide.contains("Limit resets ("), "{wide}");
        assert!(wide.contains("Fable reset"), "{wide}");
        assert!(wide.contains("4 ready"), "{wide}");
        assert!(wide.contains("7 queued"), "{wide}");
        assert!(!narrow.contains("Limit resets ("), "{narrow}");
    }
    let details = render::plain(&report(&view, &Ctx::new(120), Report::Details));
    assert!(!details.contains("Limit resets ("), "{details}");
}

#[test]
fn limit_resets_explain_session_collisions_and_later_reserves() {
    use ResetStatus::Ready;

    let view = view(vec![
        account(
            1,
            "session",
            vec![Note::Resets(vec![bucket("session", Ready, 1, at(2 * DAY))])],
            vec![meter("Session", Role::Overall, 0.45, Some(at(2 * DAY)))],
        ),
        account(
            2,
            "cap",
            vec![Note::Resets(vec![bucket("full", Ready, 1, at(5 * DAY))])],
            vec![meter("Weekly", Role::Overall, 0.50, Some(at(DAY)))],
        ),
        account(
            3,
            "reserve",
            vec![Note::Resets(vec![bucket("reset", Ready, 1, at(40 * DAY))])],
            vec![meter("Weekly", Role::Overall, 0.25, Some(at(2 * DAY)))],
        ),
    ]);
    let lines = resets_lines(&view, &Ctx::new(120));
    let rows = &lines[4..7];
    assert_eq!(rows[0].0[13].tone, Tone::Warn);
    assert_eq!(
        rows[0].0[19].text.trim(),
        "Burn 55% session before Thu 22:37"
    );
    assert_eq!(rows[0].0[19].tone, Tone::Warn);
    assert_eq!(rows[1].0[19].text.trim(), "Ready; claim at cap");
    assert_eq!(rows[1].0[19].tone, Tone::Plain);
    assert_eq!(rows[2].0[7].text.trim(), "Limit");
    assert_eq!(rows[2].0[16].text.trim(), "3 Jan 2027");
    assert_eq!(rows[2].0[16].tone, Tone::Dim);
    assert_eq!(rows[2].0[19].text.trim(), "Reserve; 25% used");
    assert_eq!(rows[2].0[19].tone, Tone::Dim);
}
