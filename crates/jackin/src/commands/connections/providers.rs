// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;
use std::{collections::BTreeMap, fmt};

use jackin_usage::accounts::{AccountRegistry, UsageProvider, ViewFilter};
use jackin_usage::catalog::{InfoProduct, UsageProduct, info_only, providers};
use jackin_usage::view::{Ctx, Line, Span, Tone, text};
use serde::Serialize;

use super::overview::context;
use super::{database, failure};
use crate::{app::App, error::CommandError};

const INFO_TAG: &str = "Info";
const INFO_INDENT: usize = 6;

#[derive(Serialize)]
pub(super) struct ProviderRow {
    id: &'static str,
    name: &'static str,
    status: &'static str,
    pub(super) account_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    unavailable_reason: Option<&'static str>,
}

impl fmt::Display for ProviderRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} · {} · ", self.name, self.id)?;
        if let Some(reason) = self.unavailable_reason {
            write!(f, "{reason}")
        } else {
            match self.account_count {
                0 => f.write_str("Not connected"),
                1 => f.write_str("1 connected account"),
                n => write!(f, "{n} connected accounts"),
            }
        }
    }
}

fn product(id: &str) -> Result<UsageProduct, CommandError> {
    providers().find(|p| p.id == id).ok_or_else(|| {
        CommandError::Argument(
            "unknown usage provider; run jackin usage providers for available IDs".into(),
        )
    })
}

pub(super) fn connector(id: &str) -> Result<UsageProvider, CommandError> {
    let p = product(id)?;
    p.connector.ok_or_else(|| {
        CommandError::Argument(format!(
            "{}: {}",
            p.name,
            p.unavailable_reason.unwrap_or("Usage tracking unavailable")
        ))
    })
}

pub(super) fn catalog(accounts: impl Iterator<Item = UsageProvider> + Clone) -> Vec<ProviderRow> {
    providers()
        .map(|p| {
            let account_count = accounts
                .clone()
                .filter(|provider| Some(*provider) == p.connector)
                .count();
            ProviderRow {
                id: p.id,
                name: p.name,
                status: if p.connector.is_none() {
                    "unavailable"
                } else if account_count == 0 {
                    "not_connected"
                } else {
                    "connected"
                },
                account_count,
                unavailable_reason: p.unavailable_reason,
            }
        })
        .collect()
}

#[derive(Serialize)]
struct InfoRow {
    id: &'static str,
    name: &'static str,
    tracked: bool,
    reason: &'static str,
}

impl From<InfoProduct> for InfoRow {
    fn from(product: InfoProduct) -> Self {
        InfoRow {
            id: product.id,
            name: product.name,
            tracked: false,
            reason: product.reason,
        }
    }
}

fn duplicate_note(
    identities: &[(UsageProvider, String)],
    connector: Option<UsageProvider>,
) -> Option<String> {
    let mut shared: BTreeMap<&str, usize> = BTreeMap::new();
    for identity in identities
        .iter()
        .filter_map(|(provider, identity)| (Some(*provider) == connector).then_some(identity))
    {
        *shared.entry(identity.as_str()).or_default() += 1;
    }
    match shared.into_values().max().unwrap_or(0) {
        0 | 1 => None,
        2 => Some("same account connected twice".to_owned()),
        n => Some(format!("same account connected {n} times")),
    }
}

struct Cells {
    name: &'static str,
    id: &'static str,
    count: String,
    connected: bool,
    note: Option<(String, Tone)>,
}

fn cells(row: &ProviderRow, identities: &[(UsageProvider, String)]) -> Cells {
    let connector = providers()
        .find(|p| p.id == row.id)
        .and_then(|p| p.connector);
    let (count, note) = if let Some(reason) = row.unavailable_reason {
        ("-".to_owned(), Some((reason.to_owned(), Tone::Plain)))
    } else if row.account_count == 0 {
        ("not connected".to_owned(), None)
    } else {
        (
            row.account_count.to_string(),
            duplicate_note(identities, connector).map(|note| (note, Tone::Warn)),
        )
    };
    Cells {
        name: row.name,
        id: row.id,
        count,
        connected: row.account_count > 0,
        note,
    }
}

fn widest(cells: &[Cells], column: fn(&Cells) -> &str, header: &str) -> usize {
    cells
        .iter()
        .map(|c| text::width(column(c)))
        .max()
        .unwrap_or(0)
        .max(header.len())
}

fn table(
    rows: &[&ProviderRow],
    totals: &[ProviderRow],
    identities: &[(UsageProvider, String)],
    ctx: Ctx,
) -> Vec<Line> {
    let tracked = totals.iter().filter(|r| r.status != "unavailable").count();
    let connected = totals.iter().filter(|r| r.account_count > 0).count();
    let total: usize = totals.iter().map(|r| r.account_count).sum();
    let cells: Vec<Cells> = rows.iter().map(|row| cells(row, identities)).collect();
    let name_width = widest(&cells, |c| c.name, "PROVIDER");
    let id_width = widest(&cells, |c| c.id, "ID");
    let count_width = widest(&cells, |c| &c.count, "ACCOUNTS");
    let mut lines = text::wrap(
        Vec::new(),
        0,
        &text::split_parts(
            &format!(
                "Providers · {tracked} tracked · {connected} connected · {}",
                text::plural(total, "account")
            ),
            Tone::Strong,
        ),
        ctx.columns(),
    );
    lines.extend([
        Line::blank(),
        Line::of(vec![Span::dim(format!(
            "{}  {}  {:>count_width$}  NOTE",
            text::pad("PROVIDER", name_width),
            text::pad("ID", id_width),
            "ACCOUNTS"
        ))]),
    ]);
    for cell in cells {
        let figure = format!("{:>count_width$}", cell.count);
        let mut spans = vec![
            Span::strong(text::pad(cell.name, name_width)),
            Span::plain(format!("  {}  ", text::pad(cell.id, id_width))),
            if cell.connected {
                Span::plain(figure)
            } else {
                Span::dim(figure)
            },
        ];
        if let Some((text, tone)) = cell.note {
            spans.push(Span::plain("  "));
            spans.push(Span::new(text, tone));
        }
        lines.push(Line::of(spans));
    }
    lines
}

fn info_lines(ctx: Ctx) -> Vec<Line> {
    let mut lines = Vec::new();
    for info in info_only() {
        lines.push(Line::blank());
        lines.extend(text::wrap(
            vec![Span::strong(INFO_TAG), Span::plain("  ")],
            INFO_INDENT,
            &[text::Part::new(
                format!("{}: {}.", info.name, info.reason),
                Tone::Plain,
            )],
            ctx.columns(),
        ));
        lines.extend(text::wrap(
            vec![Span::plain(" ".repeat(INFO_INDENT))],
            INFO_INDENT,
            &[text::Part::new(info.hint, Tone::Plain)],
            ctx.columns(),
        ));
    }
    lines
}

fn footer() -> Vec<Line> {
    vec![
        Line::blank(),
        Line::of(vec![Span::plain(
            "Connect: jackin account usage connect <id>",
        )]),
        Line::of(vec![Span::plain(
            "Filter:  jackin usage details --provider <id>",
        )]),
    ]
}

pub(crate) fn show(app: &mut App, id: Option<&str>, json: bool) -> Result<(), CommandError> {
    let selected = id.map(product).transpose()?;
    let db = AccountRegistry::open_read_only_with_vault(
        &database(app)?,
        Arc::clone(&app.deps.usage_vault),
    )
    .map_err(failure)?;
    let accounts = db
        .as_ref()
        .map(AccountRegistry::account_providers)
        .transpose()
        .map_err(failure)?
        .unwrap_or_default();
    let totals = catalog(accounts.iter().copied());
    let rows: Vec<&ProviderRow> = totals
        .iter()
        .filter(|r| selected.as_ref().is_none_or(|p| r.id == p.id))
        .collect();
    if json {
        let info: Vec<InfoRow> = if selected.is_some() {
            Vec::new()
        } else {
            info_only().map(InfoRow::from).collect()
        };
        app.io
            .json(&serde_json::json!({"schema":1,"providers":rows,"info":info}))
    } else {
        let filter = match &selected {
            Some(product) => product.connector.map(|provider| ViewFilter {
                provider: Some(provider),
                account: None,
            }),
            None => Some(ViewFilter::default()),
        };
        let identities = db
            .as_ref()
            .zip(filter)
            .map(|(db, filter)| db.provider_identities(&filter))
            .transpose()
            .map_err(failure)?
            .unwrap_or_default();
        let ctx = context(app);
        let mut lines = table(&rows, &totals, &identities, ctx);
        if selected.is_none() {
            lines.extend(info_lines(ctx));
        }
        lines.extend(footer());
        app.io.lines(&lines)
    }
}
