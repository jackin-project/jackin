// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage::accounts::AccountRegistry;
use jackin_usage::onboarding::{RefreshPath, browser_refresh_paths};
use jackin_usage::profile_capture::profile_ready;
use jackin_usage::view::text;
use jackin_usage::view::{
    AccountQuota, Attention, Ctx, Line, ProviderGroup, Span, Tone, UsageView, build,
};
use jackin_usage::{AcquisitionMode, FreshnessState, LastOutcome, RecoveryAction};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use uuid::Uuid;

use super::overview::context;
use super::{database, failure, organization_filter};
use crate::app::App;
use crate::cli::UsageLsArgs;
use crate::error::CommandError;

const HEADERS: [&str; 5] = ["PROVIDER", "ACCOUNT", "PLAN", "STATUS", "FLAGS"];
const WIDE_HEADERS: [&str; 3] = ["FETCHED", "ID", "LAST ERROR"];
const GAP: usize = 2;
const NONE: &str = "-";
const FLAG_INDENT: usize = 2;
const NOTE_LEAD: &str = "  ";
const NOTE_INDENT: usize = 4;

pub(super) async fn show(app: &mut App, args: &UsageLsArgs) -> Result<(), CommandError> {
    let filter = organization_filter(app, args.org.as_ref()).await?;
    let now = app.deps.host.clock.now();
    let offset = app.deps.host.clock.utc_offset_secs();
    let database = database(app)?;
    let registry =
        AccountRegistry::open_read_only_with_vault(&database, Arc::clone(&app.deps.usage_vault))
            .map_err(failure)?;
    let Some(db) = registry else {
        if filter.narrows() {
            return Err(CommandError::Argument("no matching usage account".into()));
        }
        return if args.json {
            app.io.json(&Vec::<Value>::new())
        } else {
            app.io.lines(&none_connected())
        };
    };
    let view = build(&db, &filter, now, offset).map_err(failure)?;
    if filter.narrows() && view.account_count() == 0 {
        return Err(CommandError::Argument("no matching usage account".into()));
    }
    if args.json {
        let rows = db.list().map_err(failure)?;
        let rows: Vec<Value> = rows
            .iter()
            .filter(|row| filter.admits(row))
            .map(|row| {
                let mut value = serde_json::to_value(row).map_err(failure)?;
                if let (Some(object), Some((group, quota))) =
                    (value.as_object_mut(), view.account(row.id))
                {
                    object.insert("provider_name".into(), json!(group.name));
                    if quota.concealed {
                        object.insert("email".into(), Value::Null);
                        object.remove("email_source");
                        object.insert("label".into(), json!(quota.label));
                    }
                    object.insert("plan".into(), json!(quota.plan));
                    object.insert(
                        "fetched_at".into(),
                        json!(quota.fetched_at().map(|at| at.0)),
                    );
                    object.insert("status".into(), json!(status_word(quota)));
                    object.insert("last_error".into(), json!(last_error(quota)));
                    object.insert("duplicate_of".into(), json!(quota.duplicates));
                }
                Ok(value)
            })
            .collect::<Result<_, CommandError>>()?;
        return app.io.json(&rows);
    }
    let accounts = db.list().map_err(failure)?;
    let routes = routes(
        &database,
        browser_refresh_paths(&db, &database, &accounts).map_err(failure)?,
    );
    app.io
        .lines(&table(&view, &routes, args.wide, context(app)))
}

#[derive(Clone, Copy)]
struct Route {
    path: RefreshPath,
    signed_in: bool,
}

fn routes(database: &std::path::Path, paths: BTreeMap<Uuid, RefreshPath>) -> BTreeMap<Uuid, Route> {
    paths
        .into_iter()
        .map(|(id, path)| {
            let signed_in = path != RefreshPath::Profile || profile_ready(database, id);
            (id, Route { path, signed_in })
        })
        .collect()
}

fn none_connected() -> Vec<Line> {
    vec![
        Line::of(vec![Span::plain("No usage accounts connected.")]),
        Line::of(vec![Span::dim(
            "Connect one: jackin account usage connect <provider>",
        )]),
    ]
}

fn status_word(quota: &AccountQuota) -> &'static str {
    if matches!(quota.outcome, LastOutcome::Failed { .. }) {
        return "failing";
    }
    match quota.freshness {
        FreshnessState::NeverRead => "waiting",
        FreshnessState::Fresh { .. } => "fresh",
        FreshnessState::Stale { .. } | FreshnessState::PastReset { .. } => "stale",
    }
}

fn last_error(quota: &AccountQuota) -> Option<&str> {
    match &quota.outcome {
        LastOutcome::Failed { message, .. } => Some(message),
        _ => None,
    }
}

fn status_cell(quota: &AccountQuota, now: jackin_core::Timestamp) -> Vec<Span> {
    let tone = if matches!(quota.outcome, LastOutcome::Failed { .. }) {
        Tone::Crit
    } else {
        match quota.freshness {
            FreshnessState::NeverRead => Tone::Dim,
            FreshnessState::Fresh { .. } => Tone::Plain,
            FreshnessState::Stale { .. } | FreshnessState::PastReset { .. } => Tone::Warn,
        }
    };
    let mut cell = vec![Span::new(status_word(quota), tone)];
    if let Some(age) = quota.age(now) {
        cell.push(Span::plain(format!(" {}", text::rel(age))));
    }
    cell
}

fn cells(
    group: &ProviderGroup,
    quota: &AccountQuota,
    view: &UsageView,
    wide: bool,
) -> Vec<Vec<Span>> {
    let mut row = vec![
        vec![Span::plain(group.name)],
        text::account_identity_spans(group, quota),
        vec![Span::plain(quota.plan.as_deref().unwrap_or(NONE))],
        status_cell(quota, view.now),
        flags(quota),
    ];
    if wide {
        row.push(vec![Span::plain(quota.fetched_at().map_or_else(
            || NONE.to_owned(),
            |at| text::full_date(at, view.now, view.utc_offset_secs, false),
        ))]);
        row.push(vec![Span::plain(quota.id.hyphenated().to_string())]);
        row.push(vec![Span::plain(last_error(quota).unwrap_or(NONE))]);
    }
    row
}

fn flags(quota: &AccountQuota) -> Vec<Span> {
    let mut flags = Vec::new();
    if quota.is_duplicate() {
        flags.push(Span::new("duplicate", Tone::Warn));
    }
    match quota.acquisition {
        AcquisitionMode::PolledApi => {}
        AcquisitionMode::PushStatusLine => flags.push(Span::dim("status-line")),
        AcquisitionMode::BrowserCapture => flags.push(Span::dim("browser-capture")),
    }
    let mut cell = Vec::new();
    for flag in flags {
        if !cell.is_empty() {
            cell.push(Span::plain(", "));
        }
        cell.push(flag);
    }
    cell
}

fn needs_sign_in(quota: &AccountQuota) -> bool {
    quota.recovery_action() == Some(RecoveryAction::Reconnect)
}

fn needs_capture(quota: &AccountQuota) -> bool {
    quota.recovery_action() == Some(RecoveryAction::Recapture)
}

fn width(cell: &[Span]) -> usize {
    cell.iter().map(Span::width).sum()
}

fn grid(header: Vec<Vec<Span>>, body: Vec<Vec<Vec<Span>>>) -> Vec<Line> {
    let rows: Vec<Vec<Vec<Span>>> = std::iter::once(header).chain(body).collect();
    let columns = rows.first().map_or(0, Vec::len);
    let widths: Vec<usize> = (0..columns)
        .map(|column| {
            rows.iter()
                .filter_map(|row| row.get(column))
                .map(|cell| width(cell))
                .max()
                .unwrap_or(0)
        })
        .collect();
    rows.into_iter()
        .map(|row| {
            let last = row.iter().rposition(|cell| !cell.is_empty()).unwrap_or(0);
            let mut spans = Vec::new();
            for (column, cell) in row.into_iter().enumerate().take(last + 1) {
                let pad = widths.get(column).copied().unwrap_or(0) - width(&cell) + GAP;
                spans.extend(cell);
                if column < last {
                    spans.push(Span::plain(" ".repeat(pad)));
                }
            }
            Line::of(spans)
        })
        .collect()
}

const RECONNECT_HINT: &str = "jackin account usage reconnect <id>";
const CAPTURE_HINT: &str = "jackin usage capture <id>";
const LOGIN_HINT: &str = "jackin usage login <id>";
const REFRESH_COMMAND: &str = "jackin usage refresh";
const LS_WIDE: &str = "jackin account usage ls --wide";
const RM_HINT: &str = "jackin account usage rm <id>";

fn flagged(text: &str, atoms: &[String], tone: Tone, ctx: Ctx) -> Vec<Line> {
    text::wrap(
        Vec::new(),
        FLAG_INDENT,
        &text::split_atomic(text, tone, atoms),
        ctx.columns(),
    )
}

fn indented(text: &str, atoms: &[String], tone: Tone, ctx: Ctx) -> Vec<Line> {
    text::wrap(
        vec![Span::plain(NOTE_LEAD)],
        NOTE_INDENT,
        &text::split_atomic(text, tone, atoms),
        ctx.columns(),
    )
}

fn summary(view: &UsageView, ctx: Ctx) -> Vec<Line> {
    let accounts = view.account_count();
    let mut parts = vec![
        text::plural(accounts, "account"),
        text::plural(view.groups.len(), "provider"),
    ];
    let failing = view
        .accounts()
        .filter(|(_, quota)| matches!(quota.outcome, LastOutcome::Failed { .. }))
        .count();
    if failing > 0 {
        parts.push(format!("{failing} failing"));
    }
    let duplicates = view
        .attention
        .iter()
        .filter(|entry| matches!(entry, Attention::Duplicate { .. }))
        .count();
    if duplicates > 0 {
        parts.push(format!("{duplicates} duplicate"));
    }
    let stale = view.stale_ages().len();
    if stale == accounts {
        parts.push("all stale".to_owned());
    } else if stale > 0 {
        parts.push(format!("{stale} of {accounts} stale"));
    }
    text::wrap(
        Vec::new(),
        0,
        &parts
            .into_iter()
            .map(|part| text::Part::new(part, Tone::Dim))
            .collect::<Vec<_>>(),
        ctx.columns(),
    )
}

fn capture_footnote(
    view: &UsageView,
    routes: &BTreeMap<Uuid, Route>,
    ctx: Ctx,
) -> Option<Vec<Line>> {
    let waiting: Vec<Route> = view
        .accounts()
        .filter(|(_, quota)| {
            !matches!(quota.freshness, FreshnessState::Fresh { .. })
                && matches!(quota.outcome, LastOutcome::Ok)
        })
        .filter_map(|(_, quota)| routes.get(&quota.id).copied())
        .collect();
    let paths: BTreeSet<RefreshPath> = waiting.iter().map(|route| route.path).collect();
    if paths.is_empty() {
        return None;
    }
    if paths.iter().all(|path| *path == RefreshPath::Extension) {
        return Some(indented(
            &format!(
                "browser-capture accounts refresh while the browser extension is connected; capture with {CAPTURE_HINT}"
            ),
            &[CAPTURE_HINT.to_owned()],
            Tone::Dim,
            ctx,
        ));
    }
    let means: Vec<&str> = paths
        .iter()
        .map(|path| match path {
            RefreshPath::AdminApi => "the Admin API",
            RefreshPath::Profile => "the isolated browser profile",
            RefreshPath::Extension => "the connected browser extension",
        })
        .collect();
    let mut note = format!(
        "browser-capture accounts refresh with {REFRESH_COMMAND} through {}; capture with {CAPTURE_HINT}",
        means.join(" or ")
    );
    if waiting.iter().any(|route| !route.signed_in) {
        note.push_str("; sign in to the profile first with ");
        note.push_str(LOGIN_HINT);
    }
    Some(indented(
        &note,
        &[
            REFRESH_COMMAND.to_owned(),
            CAPTURE_HINT.to_owned(),
            LOGIN_HINT.to_owned(),
        ],
        Tone::Dim,
        ctx,
    ))
}

fn footnotes(view: &UsageView, routes: &BTreeMap<Uuid, Route>, wide: bool, ctx: Ctx) -> Vec<Line> {
    let ls_wide = text::scoped_command(LS_WIDE, view.organization.as_deref());
    let mut lines = Vec::new();
    let mut duplicated = false;
    for entry in &view.attention {
        let Attention::Duplicate { accounts, remove } = entry else {
            continue;
        };
        let Some((group, quota)) = accounts.first().and_then(|id| view.account(*id)) else {
            continue;
        };
        duplicated = true;
        let times = if accounts.len() == 2 {
            "twice".to_owned()
        } else {
            format!("{} times", accounts.len())
        };
        lines.extend(flagged(
            &format!(
                "! {}: {} is connected {times}.",
                group.name,
                quota.display_name()
            ),
            &[],
            Tone::Warn,
            ctx,
        ));
        if wide {
            let which = if view
                .account(*remove)
                .is_some_and(|(_, found)| matches!(found.outcome, LastOutcome::Failed { .. }))
            {
                "Remove the failing one"
            } else {
                "Remove one"
            };
            let command = text::remove_command(*remove, text::IdForm::Hyphenated);
            lines.extend(indented(
                &format!("{which}: {command}"),
                &[command],
                Tone::Plain,
                ctx,
            ));
        }
    }
    let signing_in: Vec<&AccountQuota> = view
        .accounts()
        .map(|(_, quota)| quota)
        .filter(|quota| needs_sign_in(quota))
        .collect();
    if wide {
        for quota in &signing_in {
            let command = text::reconnect_command(quota.id, text::IdForm::Hyphenated);
            lines.extend(flagged(
                &format!("! {} needs sign-in: {command}", quota.display_name()),
                &[command],
                Tone::Warn,
                ctx,
            ));
        }
    } else if !signing_in.is_empty() {
        lines.extend(flagged(
            &format!(
                "! {} to sign in again: {RECONNECT_HINT} (IDs: {ls_wide})",
                text::plural(signing_in.len(), "account")
            ),
            &[RECONNECT_HINT.to_owned(), ls_wide.clone()],
            Tone::Warn,
            ctx,
        ));
    }
    let recapturing: Vec<&AccountQuota> = view
        .accounts()
        .map(|(_, quota)| quota)
        .filter(|quota| needs_capture(quota))
        .collect();
    if wide {
        for quota in &recapturing {
            let command = text::capture_command(quota.id, text::IdForm::Hyphenated);
            lines.extend(flagged(
                &format!("! {} needs capture: {command}", quota.display_name()),
                &[command],
                Tone::Warn,
                ctx,
            ));
        }
    } else if !recapturing.is_empty() {
        lines.extend(flagged(
            &format!(
                "! {} to re-capture: {CAPTURE_HINT} (IDs: {ls_wide})",
                text::plural(recapturing.len(), "account")
            ),
            &[CAPTURE_HINT.to_owned(), ls_wide.clone()],
            Tone::Warn,
            ctx,
        ));
    }
    let hooked = view.accounts().any(|(_, quota)| {
        quota.acquisition == AcquisitionMode::PushStatusLine
            && matches!(
                quota.freshness,
                FreshnessState::Stale { .. } | FreshnessState::PastReset { .. }
            )
    });
    if hooked {
        lines.extend(indented(
            "status-line accounts update when the Antigravity status-line hook runs; refresh cannot read them",
            &[],
            Tone::Dim,
            ctx,
        ));
    }
    lines.extend(capture_footnote(view, routes, ctx).into_iter().flatten());
    if duplicated && !wide {
        lines.extend(indented(
            &format!("IDs: {ls_wide} · remove one: {RM_HINT}"),
            &[ls_wide.clone(), RM_HINT.to_owned()],
            Tone::Plain,
            ctx,
        ));
    }
    missing_email_footnotes(view, wide, &ls_wide, ctx, &mut lines);
    lines
}

fn missing_email_footnotes(
    view: &UsageView,
    wide: bool,
    ls_wide: &str,
    ctx: Ctx,
    lines: &mut Vec<Line>,
) {
    let missing_email: Vec<(&ProviderGroup, &AccountQuota)> = view
        .accounts()
        .filter(|(_, quota)| quota.has_missing_email())
        .collect();
    if wide {
        for (group, quota) in &missing_email {
            let command = text::set_email_command(quota.id, text::IdForm::Hyphenated);
            let subject = text::missing_email_subject(group.provider, group.name, quota);
            lines.extend(flagged(
                &format!("! {subject} has no email: {command}"),
                &[quota.id.hyphenated().to_string()],
                Tone::Warn,
                ctx,
            ));
        }
    } else if !missing_email.is_empty() {
        let hint = "jackin account usage set-email <id> <email>";
        let subject = if missing_email.len() == 1 {
            "1 account has no email".to_owned()
        } else {
            format!("{} accounts have no email", missing_email.len())
        };
        lines.extend(flagged(
            &format!("! {subject}: {hint} (IDs: {ls_wide})"),
            &[
                "jackin account usage set-email".to_owned(),
                ls_wide.to_owned(),
            ],
            Tone::Warn,
            ctx,
        ));
    }
}

fn table(view: &UsageView, routes: &BTreeMap<Uuid, Route>, wide: bool, ctx: Ctx) -> Vec<Line> {
    if view.account_count() == 0 {
        return none_connected();
    }
    let header = HEADERS
        .iter()
        .chain(WIDE_HEADERS.iter().filter(|_| wide))
        .map(|name| vec![Span::dim(*name)])
        .collect();
    let body = view
        .accounts()
        .map(|(group, quota)| cells(group, quota, view, wide))
        .collect();
    let mut lines = grid(header, body);
    lines.push(Line::blank());
    lines.extend(summary(view, ctx));
    lines.extend(footnotes(view, routes, wide, ctx));
    lines
}
