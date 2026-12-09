// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use jackin_core::Timestamp;
use uuid::Uuid;

use super::render::{Ctx, Line, Span, Tone};
use super::text::{self, Part};
use crate::accounts::UsageProvider;
use crate::local::{LocalInventory, LocalProfile, LocalTool};

const FOOT_INDENT: usize = 4;
const ROW_INDENT: usize = 2;
const COL_GAP: usize = 2;
const DORMANT_PREVIEW_LIMIT: usize = 3;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalReportFilter {
    pub tool: Option<LocalTool>,
    pub provider: Option<UsageProvider>,
    pub all: bool,
    pub utc_offset_secs: i32,
}

pub fn overview_rollup_lines(inventory: &LocalInventory, ctx: &Ctx) -> Vec<Line> {
    if inventory.profiles.is_empty() {
        return Vec::new();
    }
    let total = inventory.profiles.len();
    let active_30d = inventory
        .profiles
        .iter()
        .filter(|p| is_active_30d(p, inventory.generated_at))
        .count();
    let matched = inventory
        .profiles
        .iter()
        .filter(|p| p.linked.is_some())
        .count();
    let total_tokens: u64 = inventory
        .profiles
        .iter()
        .filter_map(|p| p.metrics.tokens_30d.or(p.metrics.tokens_total))
        .fold(0u64, u64::saturating_add);
    let mut parts = vec![
        Part::new(format!("{total} discovered"), Tone::Plain),
        Part::new(format!("{active_30d} active (30d)"), Tone::Plain),
    ];
    if matched > 0 {
        parts.push(Part::new(format!("{matched} matched"), Tone::Plain));
    }
    if total_tokens > 0 {
        parts.push(Part::new(
            format!("{} local tokens", text::number(total_tokens as f64)),
            Tone::Plain,
        ));
    }
    parts.push(Part::new("jackin usage local", Tone::Dim).atom("jackin usage local"));
    text::wrap(
        vec![Span::strong("Local profiles"), Span::plain("  ")],
        16,
        &parts,
        ctx.columns(),
    )
}

pub fn linked_profiles_footer_lines(
    inventory: &LocalInventory,
    account_id: Uuid,
    ctx: &Ctx,
) -> Vec<Line> {
    let linked: Vec<&LocalProfile> = inventory
        .profiles
        .iter()
        .filter(|p| {
            p.linked
                .as_ref()
                .is_some_and(|l| l.account_id == account_id)
        })
        .collect();
    if linked.is_empty() {
        return Vec::new();
    }
    let names: Vec<String> = linked
        .iter()
        .map(|p| match p.aliases.first() {
            Some(alias) => format!("{} ({alias})", p.display_path),
            None => p.display_path.clone(),
        })
        .collect();
    let sessions: u64 = linked
        .iter()
        .filter_map(|p| p.metrics.sessions_total)
        .fold(0u64, u64::saturating_add);
    let tokens_30d: u64 = linked
        .iter()
        .filter_map(|p| p.metrics.tokens_30d.or(p.metrics.tokens_total))
        .fold(0u64, u64::saturating_add);
    let mut summary = format!("local profiles {}", names.join(", "));
    if sessions > 0 {
        summary.push_str(&format!(" · {sessions} sessions"));
    }
    if tokens_30d > 0 {
        summary.push_str(&format!(
            " · {} tokens (30d)",
            text::number(tokens_30d as f64)
        ));
    }
    text::wrap(
        vec![Span::plain(" ".repeat(FOOT_INDENT))],
        FOOT_INDENT,
        &[Part::new(summary, Tone::Dim)],
        ctx.columns(),
    )
}

pub fn local_report(
    inventory: &LocalInventory,
    filter: &LocalReportFilter,
    ctx: &Ctx,
) -> Vec<Line> {
    let filtered: Vec<&LocalProfile> = inventory
        .profiles
        .iter()
        .filter(|p| filter.tool.is_none_or(|t| p.tool == t))
        .filter(|p| {
            filter.provider.is_none_or(|prov| {
                p.linked.as_ref().is_some_and(|l| l.provider == prov)
                    || p.routing.inferred_provider == Some(prov)
            })
        })
        .collect();

    let mut lines = Vec::new();
    let offset = text::offset_label(filter.utc_offset_secs);
    let stamp = format!(
        "{} {} ({offset})",
        text::date(
            inventory.generated_at,
            inventory.generated_at,
            filter.utc_offset_secs
        ),
        text::clock(
            inventory.generated_at,
            inventory.generated_at,
            filter.utc_offset_secs
        ),
    );
    lines.push(Line::of(vec![
        Span::strong("Local profiles"),
        Span::plain("  "),
        Span::plain(stamp),
        Span::plain(" · "),
        Span::plain(text::plural(filtered.len(), "profile")),
    ]));

    if filtered.is_empty() {
        lines.push(Line::blank());
        lines.push(Line::of(vec![Span::dim(
            "No local agent profiles matched.",
        )]));
        return lines;
    }

    let mut groups: BTreeMap<LocalTool, Vec<&LocalProfile>> = BTreeMap::new();
    for profile in filtered {
        groups.entry(profile.tool).or_default().push(profile);
    }

    for (tool, group) in groups {
        lines.push(Line::blank());
        lines.push(group_heading(tool, group.len(), *ctx));

        let (active, dormant): (Vec<&LocalProfile>, Vec<&LocalProfile>) = if filter.all {
            (group, Vec::new())
        } else {
            group.into_iter().partition(|p| !is_dormant(p))
        };

        if !active.is_empty() {
            lines.extend(render_table(&active, inventory.generated_at, *ctx));
        }
        if !dormant.is_empty() {
            lines.push(dormant_summary_line(&dormant, *ctx));
        }
    }

    lines
}

fn group_heading(tool: LocalTool, count: usize, ctx: Ctx) -> Line {
    let title = tool.display_name();
    let right = text::plural(count, "profile");
    let gap = ctx
        .columns()
        .saturating_sub(text::width(title) + text::width(&right))
        .max(2);
    Line::of(vec![
        Span::strong(title),
        Span::plain(" ".repeat(gap)),
        Span::dim(right),
    ])
}

fn render_table(profiles: &[&LocalProfile], now: Timestamp, ctx: Ctx) -> Vec<Line> {
    let mut rows: Vec<[String; 6]> = Vec::with_capacity(profiles.len());
    for p in profiles {
        let profile_col = if p.aliases.is_empty() {
            p.display_path.clone()
        } else {
            format!("{} · {}", p.display_path, p.aliases.join(", "))
        };
        let provider_col = format_provider_linked(p);
        let sessions_col = p
            .metrics
            .sessions_total
            .map_or_else(|| "-".to_owned(), |s| s.to_string());
        let tokens_col = p
            .metrics
            .tokens_30d
            .or(p.metrics.tokens_total)
            .map_or_else(|| "-".to_owned(), |t| text::number(t as f64));
        let model_col = p
            .metrics
            .top_models
            .first()
            .map(|(m, _)| m.clone())
            .or_else(|| p.routing.default_model.clone())
            .unwrap_or_else(|| "-".to_owned());
        let last_col = p.metrics.last_active.map_or_else(
            || "-".to_owned(),
            |ts| format!("{} ago", text::rel(now.0.saturating_sub(ts.0).max(0))),
        );
        rows.push([
            profile_col,
            provider_col,
            sessions_col,
            tokens_col,
            model_col,
            last_col,
        ]);
    }

    let headers = [
        "Profile / Alias",
        "Provider / Linked",
        "Sessions",
        "30d Tokens",
        "Top Model",
        "Last Active",
    ];
    let mut widths = [0usize; 6];
    for (col, header) in headers.iter().enumerate() {
        widths[col] = text::width(header);
    }
    for row in &rows {
        for (col, cell) in row.iter().enumerate() {
            widths[col] = widths[col].max(text::width(cell));
        }
    }

    let mut out = Vec::with_capacity(rows.len() + 1);
    if ctx.columns() >= 88 {
        out.push(format_row(&headers, &widths, true));
        for row in &rows {
            let cells = [
                row[0].as_str(),
                row[1].as_str(),
                row[2].as_str(),
                row[3].as_str(),
                row[4].as_str(),
                row[5].as_str(),
            ];
            out.push(format_row(&cells, &widths, false));
        }
    } else {
        for row in &rows {
            let line = format!(
                "{} · {} · {} sess · {} tok · {}",
                row[0], row[1], row[2], row[3], row[5]
            );
            out.extend(text::wrap(
                vec![Span::plain(" ".repeat(ROW_INDENT))],
                ROW_INDENT,
                &[Part::new(line, Tone::Plain)],
                ctx.columns(),
            ));
        }
    }
    out
}

fn format_row(cells: &[&str; 6], widths: &[usize; 6], header: bool) -> Line {
    let mut spans = vec![Span::plain(" ".repeat(ROW_INDENT))];
    for (idx, cell) in cells.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::plain(" ".repeat(COL_GAP)));
        }
        let pad = widths[idx].saturating_sub(text::width(cell));
        let text = if idx == 2 || idx == 3 {
            format!("{}{cell}", " ".repeat(pad))
        } else if idx < 5 {
            format!("{cell}{}", " ".repeat(pad))
        } else {
            (*cell).to_owned()
        };
        spans.push(if header {
            Span::dim(text)
        } else {
            Span::plain(text)
        });
    }
    Line::of(spans)
}

fn dormant_summary_line(dormant: &[&LocalProfile], ctx: Ctx) -> Line {
    let preview: Vec<&str> = dormant
        .iter()
        .take(DORMANT_PREVIEW_LIMIT)
        .map(|p| p.display_path.as_str())
        .collect();
    let suffix = if dormant.len() > DORMANT_PREVIEW_LIMIT {
        ", …"
    } else {
        ""
    };
    let text = format!(
        "+{} dormant {}: {}{} · --all to expand",
        dormant.len(),
        if dormant.len() == 1 {
            "profile"
        } else {
            "profiles"
        },
        preview.join(", "),
        suffix
    );
    let max_cols = ctx.columns().saturating_sub(ROW_INDENT);
    let clipped = if text::width(&text) > max_cols {
        format!("+{} dormant profiles · --all to expand", dormant.len())
    } else {
        text
    };
    Line::of(vec![
        Span::plain(" ".repeat(ROW_INDENT)),
        Span::dim(clipped),
    ])
}

pub(crate) fn format_provider_linked(profile: &LocalProfile) -> String {
    if let Some(linked) = &profile.linked {
        let pname = linked.provider.display_name();
        return format!("{pname} · {}", jackin_core::plain(&linked.label));
    }
    if let Some(provider) = profile.routing.inferred_provider {
        let pname = provider.display_name();
        if let Some(host) = &profile.routing.endpoint_host {
            return format!("{pname} · {}", jackin_core::plain(host));
        }
        return pname.to_owned();
    }
    if let Some(host) = &profile.routing.endpoint_host {
        return jackin_core::plain(host);
    }
    "-".to_owned()
}

fn is_active_30d(profile: &LocalProfile, now: Timestamp) -> bool {
    const MONTH_SECS: i64 = 30 * 86_400;
    profile.active_in_env
        || profile.metrics.tokens_30d.is_some_and(|t| t > 0)
        || profile
            .metrics
            .last_active
            .is_some_and(|ts| now.0.saturating_sub(ts.0) <= MONTH_SECS)
}

fn is_dormant(profile: &LocalProfile) -> bool {
    !profile.active_in_env
        && profile.metrics.sessions_total.unwrap_or(0) == 0
        && profile.metrics.messages_total.unwrap_or(0) == 0
        && profile.metrics.tokens_total.unwrap_or(0) == 0
        && profile.metrics.tokens_30d.unwrap_or(0) == 0
}
