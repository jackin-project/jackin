// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_testkit::{assert_golden, is_unsplittable_command};
use jackin_usage::accounts::FailureKind;
use jackin_usage::view::render::{self, Ctx, Span, Tone};
use jackin_usage::view::text::Part;
use jackin_usage::view::{
    Currency, Note, OfferState, Report, Unit, UsageView, ViewFilter, report, text as view_text,
};
use jackin_usage::{AcquisitionMode, FreshnessState, LastOutcome};
use unicode_width::UnicodeWidthStr;

use super::{NOW, Result, Seeded};

const REPORTS: [Report; 3] = [Report::Usage, Report::Snapshot, Report::Details];
const WIDTHS: [u16; 2] = [60, 80];

fn text(view: &UsageView, width: u16, kind: Report) -> String {
    render::plain(&report(view, &Ctx::new(width), kind))
}

fn assert_fits(text: &str, width: u16) {
    let wide: Vec<String> = text
        .lines()
        .filter(|line| !is_unsplittable_command(line, usize::from(width)))
        .filter(|line| line.width() > usize::from(width))
        .map(|line| format!("{:>3}  {line}", line.width()))
        .collect();
    assert!(
        wide.is_empty(),
        "lines wider than {width} columns:\n{}",
        wide.join("\n")
    );
}

fn needing_sign_in(seeded: &Seeded) -> Result<UsageView> {
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    for group in &mut view.groups {
        for account in &mut group.accounts {
            match (&mut account.outcome, account.freshness) {
                (
                    LastOutcome::Failed {
                        kind,
                        message,
                        retry_at,
                        ..
                    },
                    _,
                ) => {
                    *kind = FailureKind::Authentication;
                    *message = "the credential is missing; sign in again".to_owned();
                    *retry_at = Some(NOW.0 + 600);
                    account.acquisition = AcquisitionMode::PolledApi;
                }
                (
                    LastOutcome::Ok,
                    FreshnessState::Stale { .. } | FreshnessState::PastReset { .. },
                ) if account.email.as_deref() == Some("personal@example.com") => {
                    account.acquisition = AcquisitionMode::PushStatusLine;
                }
                _ => {}
            }
        }
    }
    Ok(view)
}

#[test]
fn every_report_line_fits_the_width_it_was_laid_out_for() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    for width in WIDTHS {
        for kind in REPORTS {
            assert_fits(&text(&view, width, kind), width);
        }
    }
    Ok(())
}

#[test]
fn sign_in_and_status_line_lines_wrap_instead_of_running_past_the_width() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = needing_sign_in(&seeded)?;
    for width in WIDTHS {
        for kind in REPORTS {
            assert_fits(&text(&view, width, kind), width);
        }
    }
    Ok(())
}

#[test]
fn the_details_report_matches_the_golden_at_60_columns() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    assert_golden(
        "tests/golden/view/details-60.txt",
        &text(&view, 60, Report::Details),
        &seeded.ids(),
    )
}

#[test]
fn the_sign_in_view_matches_the_goldens_at_60_and_80_columns() -> Result<()> {
    let seeded = Seeded::new()?;
    let mut view = needing_sign_in(&seeded)?;
    assert_golden(
        "tests/golden/view/usage-sign-in-60.txt",
        &text(&view, 60, Report::Usage),
        &seeded.ids(),
    )?;
    assert_golden(
        "tests/golden/view/usage-sign-in-80.txt",
        &text(&view, 80, Report::Usage),
        &seeded.ids(),
    )?;
    assert_golden(
        "tests/golden/view/details-sign-in-60.txt",
        &text(&view, 60, Report::Details),
        &seeded.ids(),
    )?;
    let failed = view
        .groups
        .iter_mut()
        .flat_map(|group| &mut group.accounts)
        .find(|account| matches!(account.outcome, LastOutcome::Failed { .. }))
        .ok_or("failed credential fixture")?;
    failed.acquisition = AcquisitionMode::BrowserCapture;
    let id = failed.id;
    for (kind, held) in [
        (FailureKind::Timeout, false),
        (FailureKind::RateLimited, true),
    ] {
        let account = view
            .groups
            .iter_mut()
            .flat_map(|group| &mut group.accounts)
            .find(|account| account.id == id)
            .ok_or("browser account")?;
        if let LastOutcome::Failed { kind: failure, .. } = &mut account.outcome {
            *failure = kind;
        }
        let shown = text(&view, 80, Report::Usage);
        let (_, failure) = shown.split_once("FAILING").ok_or("browser failure")?;
        let failure = failure.split("\n\n").next().ok_or("failure body")?;
        let failure = failure.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            failure.contains(&format!("jackin usage capture {id}")),
            "{failure}"
        );
        assert_eq!(
            failure.contains("capture held until Today 22:47"),
            held,
            "{failure}"
        );
        assert!(
            !failure.contains("next retry") && !failure.contains("retry due since"),
            "{failure}"
        );
    }
    Ok(())
}

fn with_long_model_names(seeded: &Seeded, names: &[&str]) -> Result<UsageView> {
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    for group in &mut view.groups {
        for account in &mut group.accounts {
            for note in &mut account.notes {
                if let Note::Tokens {
                    last30: Some(activity),
                    ..
                } = note
                {
                    activity.models = names
                        .iter()
                        .zip(1u64..)
                        .map(|(name, turns)| ((*name).to_owned(), turns * 1_111))
                        .collect();
                }
            }
        }
    }
    Ok(view)
}

#[test]
fn long_model_names_wrap_every_continuation_line_inside_the_width() -> Result<()> {
    let seeded = Seeded::new()?;
    let sets: [&[&str]; 3] = [
        &["gpt-6.1-sol-extended-reasoning", "gpt-5.6-sol", "o"],
        &[
            "anthropic/claude-opus-5-5-thinking-high-effort-2026-11-25",
            "gpt-5.6-sol-2026-11-25",
        ],
        &["gpt-6.1-sol", "gpt-5.6-sol", "gpt-6-luna", "gpt-6.1-terra"],
    ];
    for names in sets {
        let view = with_long_model_names(&seeded, names)?;
        for width in WIDTHS {
            assert_fits(&text(&view, width, Report::Details), width);
        }
    }
    Ok(())
}

const CJK_LABEL: &str = "日本語の長いアカウント名前🙂テスト用";

fn relabelled(seeded: &Seeded) -> Result<UsageView> {
    let mut view = needing_sign_in(seeded)?;
    for group in &mut view.groups {
        for account in &mut group.accounts {
            account.label = CJK_LABEL.to_owned();
        }
    }
    Ok(view)
}

#[test]
fn cjk_and_emoji_labels_keep_every_line_inside_the_width() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = relabelled(&seeded)?;
    for width in WIDTHS {
        for kind in REPORTS {
            assert_fits(&text(&view, width, kind), width);
        }
    }
    Ok(())
}

#[test]
fn terminal_width_drives_layout_with_a_40_column_floor() {
    assert_eq!(Ctx::new(20).columns(), 40);
    assert_eq!(Ctx::new(40).columns(), 40);
    assert_eq!(Ctx::new(80).columns(), 80);
    assert_eq!(Ctx::new(120).columns(), 120);
}

#[test]
fn detail_card_provider_and_account_headers_stop_at_140_columns() -> Result<()> {
    let view = Seeded::new()?.view(&ViewFilter::default(), NOW)?;
    for (columns, expected) in [(139, 139), (140, 140), (200, 140)] {
        let shown = text(&view, columns, Report::Details);
        let heading = shown
            .lines()
            .find(|line| line.starts_with("Claude "))
            .ok_or("Claude heading")?;
        let header = shown
            .lines()
            .find(|line| line.starts_with("  work@example.com ") && line.contains("fetched"))
            .ok_or("Claude account header")?;
        assert_eq!(heading.width(), expected, "{heading}");
        assert_eq!(header.width(), expected, "{header}");
    }
    Ok(())
}

#[test]
fn long_note_labels_are_never_ellipsis_truncated_in_cards() -> Result<()> {
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    let account = &mut view.groups[0].accounts[0];
    account.notes.push(Note::Balance {
        amount_at_risk_verified: true,
        next_expires_at: None,
        credit_wallet: None,
        parts: Vec::new(),
        observed: None,
        key: "prepaid".to_owned(),
        label: "Prepaid · Acme Labs International".to_owned(),
        amount: 12.0,
        unit: Unit::Money(Currency::USD),
        approx: None,
        expires_at: None,
    });
    account.notes.push(Note::Offer {
        key: "dataSharing".to_owned(),
        label: "Data-sharing free tokens".to_owned(),
        state: OfferState::Eligible,
        amount: None,
        unit: None,
        expires_at: None,
        detail: None,
    });
    account.notes.push(Note::Daily {
        key: "daily".to_owned(),
        label: "API credit balance".to_owned(),
        records: Some(1),
        lines: Vec::new(),
    });
    for (width, kind) in [(80, Report::Usage), (120, Report::Details)] {
        let shown = text(&view, width, kind);
        for label in [
            "Prepaid · Acme Labs International",
            "Data-sharing free tokens",
            "API credit balance",
        ] {
            assert!(shown.contains(label), "{width}: {shown}");
        }
        assert!(!shown.contains("Prepaid · Acme…"), "{shown}");
        assert_fits(&shown, width);
    }
    Ok(())
}

#[test]
fn header_plan_and_gauge_resets_survive_narrow_widths() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    for width in [40u16, 50, 60, 80, 119] {
        let shown = text(&view, width, Report::Usage);
        assert_fits(&shown, width);
        for plan in ["Google AI Ultra", "Muse Code Max", "SuperGrok Heavy"] {
            assert!(
                shown.contains(plan),
                "{width}: missing plan {plan}\n{shown}"
            );
        }
        assert!(!shown.contains("Google AI …"), "{width}: {shown}");
        assert!(!shown.contains("Muse Code Max…"), "{width}: {shown}");
        assert!(shown.contains("2d 15h"), "{width}: {shown}");
        assert!(shown.contains("reset 11h 26m ago"), "{width}: {shown}");
    }
    Ok(())
}

#[test]
fn snapshot_banner_and_failed_footer_survive_narrow_widths() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    for width in [40u16, 50, 60, 80, 120] {
        let snapshot = text(&view, width, Report::Snapshot);
        assert_fits(&snapshot, width);
        let joined = snapshot.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            joined.contains("Saved readings only; no provider or credential access."),
            "{width}: {snapshot}"
        );
        let stale = snapshot
            .lines()
            .any(|line| line.starts_with("Stale") || line.contains("jackin usage refresh"));
        assert!(stale, "{width}: {snapshot}");
        let details = text(&view, width, Report::Details);
        assert_fits(&details, width);
        assert!(!details.contains("fresh until"), "{width}: {details}");
        assert!(
            details.contains("fetched Mon 23 Nov 17:06 · stale"),
            "{width}: {details}"
        );
    }
    Ok(())
}

#[test]
fn long_account_labels_wrap_instead_of_truncating_at_narrow_widths() -> Result<()> {
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    view.groups[0].accounts[0].label = "Work Account With A Very Long Display Name".to_owned();
    for width in [40u16, 50, 60] {
        let shown = text(&view, width, Report::Usage);
        assert_fits(&shown, width);
        for word in [
            "Work", "Account", "With", "A", "Very", "Long", "Display", "Name",
        ] {
            assert!(shown.contains(word), "{width}: {word}\n{shown}");
        }
        assert!(!shown.contains("Work Account With A…"), "{width}: {shown}");
    }
    Ok(())
}

#[test]
fn daily_detail_lines_wrap_instead_of_truncating_at_narrow_widths() -> Result<()> {
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    view.groups[0].accounts[0].notes.push(Note::Daily {
        key: "daily".to_owned(),
        label: "Daily usage".to_owned(),
        records: Some(2),
        lines: vec![
            "per-day counts:".to_owned(),
            "Monday counted a great many tokens across every model in the whole day".to_owned(),
        ],
    });
    for width in [40u16, 60] {
        let shown = text(&view, width, Report::Details);
        assert_fits(&shown, width);
        let joined = shown.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            joined
                .contains("Monday counted a great many tokens across every model in the whole day"),
            "{width}: {shown}"
        );
    }
    Ok(())
}

#[test]
fn truncate_cuts_by_display_width() {
    let cut = view_text::truncate("日本語日本語", 7);
    assert_eq!(cut, "日本語…");
    assert!(cut.width() <= 7);
    let cut = view_text::truncate("ab🙂🙂🙂", 4);
    assert!(cut.width() <= 4, "{cut}");
    assert_eq!(view_text::truncate("日本", 4), "日本");
}

#[test]
fn zero_width_and_combining_characters_take_no_columns() {
    let accented = "e\u{301}e\u{301}e\u{301}";
    assert_eq!(view_text::truncate(accented, 3), accented);
    assert_eq!(Span::plain("a\u{200b}b\u{301}").width(), 2);
    let cut = view_text::truncate("abcde\u{301}f", 5);
    assert_eq!(cut, "abcd…");
}

#[test]
fn wrap_measures_display_width_for_wide_words() {
    let parts = [Part::new("日本語日本語日本語", Tone::Plain)];
    let lines = view_text::wrap(vec![Span::plain("  ")], 2, &parts, 12);
    for line in &lines {
        let shown = render::plain(std::slice::from_ref(line));
        assert!(shown.width() <= 12, "{shown}");
    }
}

#[test]
fn spans_pad_to_the_same_column_whatever_their_script() {
    let padded = |text: &str| view_text::pad(text, 10).width();
    assert_eq!(padded("ascii"), 10);
    assert_eq!(padded("日本語"), 10);
    assert_eq!(padded("🙂ab"), 10);
}

const COMMAND_PREFIX: &str = "jackin account usage reconnect ";

#[test]
fn the_reconnect_command_stays_on_one_line_at_60_columns() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = needing_sign_in(&seeded)?;
    for kind in REPORTS {
        let shown = text(&view, 60, kind);
        let commands: Vec<&str> = shown
            .lines()
            .filter(|line| line.contains("usage reconnect"))
            .collect();
        assert!(!commands.is_empty(), "{shown}");
        for line in commands {
            let id = line
                .trim()
                .strip_prefix(COMMAND_PREFIX)
                .ok_or_else(|| format!("command is broken across lines: {line:?}\n{shown}"))?;
            assert!(
                uuid::Uuid::parse_str(id).is_ok(),
                "id is cut or broken: {line:?}\n{shown}"
            );
        }
    }
    Ok(())
}

#[test]
fn a_full_uuid_at_the_deepest_indent_is_never_cut() {
    let id = "6a4619d1-df83-42e0-bebc-20647a3e559d";
    for columns in [60, 50, 40] {
        let parts = [Part::new(format!("id {id}"), Tone::Dim).atom(id)];
        let lines = view_text::wrap(vec![Span::plain(" ".repeat(23))], 23, &parts, columns);
        let shown = render::plain(&lines);
        assert!(shown.contains(id), "{columns}: {shown}");
        assert!(!shown.contains('…'), "{columns}: {shown}");
    }
}

#[test]
fn an_atomic_command_overflows_instead_of_breaking_or_being_cut() {
    let command = "jackin account usage reconnect 6a4619d1-df83-42e0-bebc-20647a3e559d";
    let parts = [Part::new(format!("run: {command}"), Tone::Plain).atom(command)];
    let lines = view_text::wrap(vec![Span::plain(" ".repeat(14))], 14, &parts, 60);
    let shown = render::plain(&lines);
    assert_eq!(shown.lines().count(), 2, "{shown}");
    assert_eq!(
        shown.lines().nth(1).map(str::trim),
        Some(command),
        "{shown}"
    );
}

#[test]
fn punctuation_glued_to_an_atom_counts_toward_the_width() {
    let command = "jackin account usage ls --wide";
    for glue in [")", ".", ",", ").", ")."] {
        for columns in [32, 33, 34, 38, 39, 40, 44] {
            let text = format!("note (IDs: {command}{glue}");
            let parts = [Part::new(text, Tone::Plain).atom(command)];
            let lines = view_text::wrap(vec![Span::plain("  ")], 2, &parts, columns);
            let shown = render::plain(&lines);
            for line in shown.lines() {
                assert!(
                    line.width() <= columns || is_unsplittable_command(line, columns),
                    "{columns} columns, glue {glue:?}:\n{shown}"
                );
            }
            assert!(
                shown
                    .lines()
                    .any(|line| line.trim().ends_with(&format!("{command}{glue}"))),
                "{columns} columns, glue {glue:?}:\n{shown}"
            );
        }
    }
}

#[test]
fn leading_punctuation_travels_with_the_atom_it_is_glued_to() {
    let command = "jackin account usage ls --wide";
    for open in ["(", "\"", "'", "[", "(\""] {
        for columns in [34, 36, 38, 40] {
            let text = format!("see the list below {open}{command}) for more");
            let parts = [Part::new(text, Tone::Plain).atom(command)];
            let lines = view_text::wrap(vec![Span::plain("  ")], 2, &parts, columns);
            let shown = render::plain(&lines);
            assert!(
                shown.lines().all(|line| !line.trim_end().ends_with(open)),
                "{columns} columns, opening {open:?}:\n{shown}"
            );
            assert!(
                shown
                    .lines()
                    .any(|line| line.trim().starts_with(&format!("{open}{command})"))),
                "{columns} columns, opening {open:?}:\n{shown}"
            );
        }
    }
}

#[test]
fn only_a_command_wider_than_the_width_is_exempt_from_the_check() {
    assert!(is_unsplittable_command(
        "  jackin account usage ls --wide)",
        31
    ));
    assert!(!is_unsplittable_command(
        "  jackin account usage ls --wide)",
        32
    ));
    assert!(!is_unsplittable_command(
        "  jackin account usage ls --wide and more words",
        20
    ));
    assert!(!is_unsplittable_command("  jackin is a word", 10));
}

#[test]
fn a_long_prose_token_is_still_truncated() {
    let token = "x".repeat(70);
    let parts = [Part::new(format!("error {token}"), Tone::Plain)];
    let lines = view_text::wrap(vec![Span::plain(" ".repeat(14))], 14, &parts, 60);
    let shown = render::plain(&lines);
    assert!(shown.contains('…'), "{shown}");
    assert!(!shown.contains(&token), "{shown}");
    for line in shown.lines() {
        assert!(line.width() <= 60, "{line}");
    }
}

#[test]
fn wide_cards_keep_prepaid_and_api_credit_labels_on_one_line_and_show_capture_hints() -> Result<()>
{
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    let account = &mut view.groups[0].accounts[0];
    account.acquisition = AcquisitionMode::BrowserCapture;
    account.freshness = FreshnessState::Stale {
        fetched_at: NOW.0 - 50_000,
    };
    account.notes.push(Note::Balance {
        amount_at_risk_verified: true,
        next_expires_at: None,
        credit_wallet: None,
        parts: Vec::new(),
        observed: None,
        key: "prepaid".to_owned(),
        label: "API credit balance".to_owned(),
        amount: 11.83,
        unit: Unit::Money(Currency::USD),
        approx: None,
        expires_at: None,
    });
    let summary = text(&view, 110, Report::Usage);
    assert!(
        summary
            .lines()
            .any(|line| line.contains("API credit balance") && line.contains("11.83 USD")),
        "{summary}"
    );
    assert!(summary.contains("browser snapshot, captured"), "{summary}");
    assert!(summary.contains("run: jackin usage capture"), "{summary}");
    let details = text(&view, 110, Report::Details);
    assert!(details.contains("run: jackin usage capture"), "{details}");
    Ok(())
}

#[test]
fn stale_browser_capture_command_stays_atomic_in_summary_at_60_columns() -> Result<()> {
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    let id = view.groups[0].accounts[0].id;
    view.groups[0].accounts[0].acquisition = AcquisitionMode::BrowserCapture;
    view.groups[0].accounts[0].freshness = FreshnessState::Stale {
        fetched_at: NOW.0 - 90_000,
    };
    let expected = format!("jackin usage capture {id}");
    let shown = text(&view, 60, Report::Usage);
    assert!(
        shown.lines().any(|line| line.trim() == expected),
        "capture command split across lines at 60 cols:\n{shown}"
    );
    Ok(())
}

#[test]
fn needs_attention_labels_overdue_retries_and_keeps_duplicate_commands_and_ids() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    let (dup_keep, dup_remove) = view
        .attention
        .iter()
        .find_map(|item| match item {
            jackin_usage::view::Attention::Duplicate { accounts, remove } => {
                let keep = accounts.iter().copied().find(|id| id != remove)?;
                Some((keep, *remove))
            }
            _ => None,
        })
        .ok_or("missing duplicate attention entry")?;
    let keep_short = jackin_usage::view::short_id(dup_keep);
    let rm_short = jackin_usage::view::short_id(dup_remove);
    let rm_cmd = format!("jackin account usage rm {dup_remove}");

    for width in [100u16, 112, 120, 130] {
        let rendered = text(&view, width, Report::Usage);
        assert_fits(&rendered, width);
        assert!(!rendered.contains("NEAR LIMIT"), "{width}:\n{rendered}");
        assert!(!rendered.contains("EXPIRING"), "{width}:\n{rendered}");
        let attention = rendered
            .split_once("\nNeeds attention")
            .ok_or("missing Needs attention section")?
            .1
            .split("\nStale")
            .next()
            .ok_or("missing attention rows")?;
        assert!(
            !attention.contains('┌'),
            "expected unboxed attention rows:\n{attention}"
        );
        let failure = attention
            .split_once("\nFAILING")
            .ok_or("missing failed reading")?
            .1
            .split("\n\n")
            .next()
            .ok_or("missing failure details")?;
        let failure = failure.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            failure.contains("retry due since 23 Nov")
                && !failure.contains("next retry")
                && !failure.contains("in 1d 0h"),
            "expected overdue retry at {width} cols: {failure}"
        );
        assert!(
            attention.lines().any(|line| line.contains(&rm_cmd)),
            "expected full rm command without ellipsis at {width} cols:\n{attention}"
        );
        assert!(
            attention.contains(&format!("#{rm_short}"))
                && attention.contains(&format!("Duplicate of #{keep_short}")),
            "expected DUPLICATE row to target #{rm_short} and name #{keep_short} at {width} cols:\n{attention}"
        );
        assert!(
            !attention.contains("DUPLICA…"),
            "expected untruncated DUPLICATE status tag at {width} cols:\n{attention}"
        );
    }
    Ok(())
}

#[test]
fn attention_truncation_keeps_email_ahead_of_nickname_and_preserves_duplicate_short_id()
-> Result<()> {
    use std::collections::BTreeMap;

    use jackin_usage::accounts::{
        AccountPreferences, ConnectedAccount, Email, EmailSource, SnapshotBundle, UsageProvider,
    };
    use jackin_usage::view::build_from_bundle;
    use serde_json::json;
    use uuid::Uuid;

    let alpha_id = Uuid::from_u128(0x1111_0001_0000_4000_8000_0000_0000_0001);
    let beta_a_id = Uuid::from_u128(0x2222_0001_0000_4000_8000_0000_0000_0002);
    let beta_b_id = Uuid::from_u128(0x3333_0002_0000_4000_8000_0000_0000_0003);

    let alpha_email =
        Email::parse("alpha-long-address-one-two@example.com").ok_or("alpha email")?;
    let beta_email = Email::parse("beta-long-address@example.com").ok_or("beta email")?;

    let mut identities = BTreeMap::new();
    identities.insert(alpha_id, "org-alpha".to_owned());
    identities.insert(beta_a_id, "org-beta-dup".to_owned());
    identities.insert(beta_b_id, "org-beta-dup".to_owned());

    let account = |id, email: &Email, label: &str, position| ConnectedAccount {
        id,
        provider: UsageProvider::Claude,
        email: Some(email.clone()),
        email_source: Some(EmailSource::Provider),
        label: label.to_owned(),
        position,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::PolledApi,
    };
    let notice = || json!({"notice": "Usage limit reached"});
    let bundle = SnapshotBundle {
        identities,
        entries: vec![
            (
                (
                    account(alpha_id, &alpha_email, "Alpha", 0),
                    Some(NOW.0),
                    Some(notice()),
                ),
                None,
            ),
            (
                (
                    account(beta_a_id, &beta_email, "Beta", 1),
                    Some(NOW.0),
                    Some(notice()),
                ),
                None,
            ),
            (
                (
                    account(beta_b_id, &beta_email, "Beta", 2),
                    Some(NOW.0),
                    Some(notice()),
                ),
                None,
            ),
        ],
        ..SnapshotBundle::default()
    };

    let view = build_from_bundle(&bundle, &ViewFilter::default(), NOW, super::OFFSET);
    let beta_a_short = jackin_usage::view::short_id(beta_a_id);
    let beta_b_short = jackin_usage::view::short_id(beta_b_id);

    let wide = text(&view, 160, Report::Usage);
    assert_fits(&wide, 160);
    assert!(
        wide.contains("alpha-long-address-one-two@example.com · Alpha"),
        "{wide}"
    );
    assert!(
        wide.contains(&format!(
            "beta-long-address@example.com · Beta #{beta_b_short}"
        )),
        "{wide}"
    );

    let table = text(&view, 120, Report::Usage);
    assert_fits(&table, 120);
    let table_attention = table
        .split("Needs attention")
        .nth(1)
        .ok_or("missing attention")?
        .split("\nStale")
        .next()
        .ok_or("missing attention rows")?
        .split("\nSpend first")
        .next()
        .ok_or("missing attention rows")?
        .split("\nSubscriptions")
        .next()
        .ok_or("missing attention rows")?;
    assert!(!table_attention.contains('┌'), "{table_attention}");
    assert!(
        table_attention.contains("alpha-long-address-one-two@example.com · Alpha"),
        "{table_attention}"
    );
    let beta_table_rows: Vec<&str> = table_attention
        .lines()
        .filter(|line| line.contains("beta-long-address"))
        .collect();
    assert!(!beta_table_rows.is_empty(), "{table_attention}");
    for row in beta_table_rows {
        assert!(
            row.ends_with(&format!("#{beta_a_short}"))
                || row.ends_with(&format!("#{beta_b_short}")),
            "expected duplicate short id preserved on attention row:\n{row}"
        );
    }

    let narrow = text(&view, 60, Report::Usage);
    assert_fits(&narrow, 60);
    let narrow_attention = narrow
        .split("\nSubscriptions")
        .next()
        .and_then(|text| text.split("Needs attention").nth(1))
        .ok_or("missing narrow attention")?;
    assert!(
        !narrow_attention.contains("… · Alpha"),
        "expected email to take priority over nickname at 60 cols:\n{narrow_attention}"
    );
    assert!(
        narrow_attention.contains("alpha-long-address-one-two"),
        "expected leading email prefix at 60 cols:\n{narrow_attention}"
    );
    let beta_narrow_lines: Vec<&str> = narrow_attention
        .lines()
        .filter(|line| line.contains("beta-long-address"))
        .collect();
    assert!(!beta_narrow_lines.is_empty(), "{narrow_attention}");
    for line in beta_narrow_lines {
        assert!(
            line.ends_with(&format!("#{beta_a_short}"))
                || line.ends_with(&format!("#{beta_b_short}")),
            "expected duplicate short id preserved on narrow header `{line}`:\n{narrow_attention}"
        );
    }
    Ok(())
}
