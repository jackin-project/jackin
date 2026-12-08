// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::text;

pub const WIDE: u16 = 80;
pub const MINIMUM: u16 = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Strong,
    Dim,
    Ok,
    Warn,
    Crit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub tone: Tone,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line(pub Vec<Span>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ctx {
    pub width: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    Summary,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    Usage,
    Snapshot,
    Details,
}

impl Span {
    pub fn new(text: impl Into<String>, tone: Tone) -> Span {
        Span {
            text: text.into(),
            tone,
        }
    }

    pub fn plain(text: impl Into<String>) -> Span {
        Span::new(text, Tone::Plain)
    }

    pub fn dim(text: impl Into<String>) -> Span {
        Span::new(text, Tone::Dim)
    }

    pub fn strong(text: impl Into<String>) -> Span {
        Span::new(text, Tone::Strong)
    }

    pub fn width(&self) -> usize {
        text::width(&self.text)
    }
}

impl Line {
    pub fn blank() -> Line {
        Line(Vec::new())
    }

    pub fn of(spans: Vec<Span>) -> Line {
        Line(
            spans
                .into_iter()
                .filter(|span| !span.text.is_empty())
                .collect(),
        )
    }

    pub fn width(&self) -> usize {
        self.0.iter().map(Span::width).sum()
    }

    pub fn text(&self) -> String {
        self.0.iter().map(|span| span.text.as_str()).collect()
    }
}

impl Ctx {
    pub fn new(width: u16) -> Ctx {
        Ctx { width }
    }

    pub fn columns(&self) -> usize {
        usize::from(self.width.max(MINIMUM))
    }

    pub fn narrow(&self) -> bool {
        self.width < WIDE
    }
}

fn join(lines: &[Line], tag: impl Fn(&Span) -> String) -> String {
    let mut out = String::new();
    for line in lines {
        for span in &line.0 {
            out.push_str(&tag(span));
        }
        out.push('\n');
    }
    out
}

pub fn plain(lines: &[Line]) -> String {
    join(lines, |span| span.text.clone())
}

pub fn ansi(lines: &[Line]) -> String {
    join(lines, |span| match span.tone {
        Tone::Plain => span.text.clone(),
        Tone::Strong => format!("\u{1b}[1m{}\u{1b}[0m", span.text),
        Tone::Dim => format!("\u{1b}[2m{}\u{1b}[0m", span.text),
        Tone::Ok => format!("\u{1b}[32m{}\u{1b}[0m", span.text),
        Tone::Warn => format!("\u{1b}[33m{}\u{1b}[0m", span.text),
        Tone::Crit => format!("\u{1b}[31m{}\u{1b}[0m", span.text),
    })
}

pub fn markup(lines: &[Line]) -> String {
    join(lines, |span| match span.tone {
        Tone::Plain => span.text.clone(),
        Tone::Strong => format!("[bold]{}[/]", span.text),
        Tone::Dim => format!("[dim]{}[/]", span.text),
        Tone::Ok => format!("[green]{}[/]", span.text),
        Tone::Warn => format!("[yellow]{}[/]", span.text),
        Tone::Crit => format!("[red]{}[/]", span.text),
    })
}

pub(super) fn table<const N: usize>(
    headers: [&str; N],
    rows: &[[(&str, Tone); N]],
    shrink: impl FnOnce(&mut [usize; N]),
) -> Vec<Line> {
    table_aligned(headers, [Align::Left; N], rows, shrink)
}

pub(super) fn table_aligned<const N: usize>(
    headers: [&str; N],
    aligns: [Align; N],
    rows: &[[(&str, Tone); N]],
    shrink: impl FnOnce(&mut [usize; N]),
) -> Vec<Line> {
    let mut widths = headers.map(text::width);
    for row in rows {
        for (width, (cell, _)) in widths.iter_mut().zip(row) {
            *width = (*width).max(text::width(cell));
        }
    }
    shrink(&mut widths);
    let mut lines = vec![
        Line::of(vec![Span::plain(border(&widths, "┌", "┬", "┐"))]),
        Line::of(row_spans(
            &widths,
            &aligns,
            &headers.map(|header| (header, Tone::Strong)),
        )),
        Line::of(vec![Span::plain(border(&widths, "├", "┼", "┤"))]),
    ];
    lines.extend(
        rows.iter()
            .map(|row| Line::of(row_spans(&widths, &aligns, row))),
    );
    lines.push(Line::of(vec![Span::plain(border(&widths, "└", "┴", "┘"))]));
    lines
}

pub(super) fn table_width(widths: &[usize]) -> usize {
    widths.iter().map(|width| width + 3).sum::<usize>() + 1
}

pub(super) fn shrink_columns<const N: usize>(
    widths: &mut [usize; N],
    columns: usize,
    minimums: [usize; N],
) {
    let excess = table_width(widths).saturating_sub(columns);
    for _ in 0..excess {
        let Some((index, _)) = widths
            .iter()
            .zip(&minimums)
            .enumerate()
            .filter(|(_, (width, minimum))| width > minimum)
            .max_by_key(|(_, (width, minimum))| *width - *minimum)
        else {
            break;
        };
        widths[index] -= 1;
    }
}

fn border(widths: &[usize], left: &str, join: &str, right: &str) -> String {
    let mut out = left.to_owned();
    for (index, width) in widths.iter().enumerate() {
        if index > 0 {
            out.push_str(join);
        }
        out.push_str(&"─".repeat(width + 2));
    }
    out.push_str(right);
    out
}

fn row_spans(widths: &[usize], aligns: &[Align], cells: &[(&str, Tone)]) -> Vec<Span> {
    let mut spans = Vec::new();
    for ((&width, &align), &(cell, tone)) in widths.iter().zip(aligns).zip(cells) {
        spans.push(Span::plain("│ "));
        let shown = text::truncate(cell, width);
        let padded = match align {
            Align::Left => text::pad(&shown, width),
            Align::Right => format!(
                "{}{shown}",
                " ".repeat(width.saturating_sub(text::width(&shown)))
            ),
        };
        spans.push(Span::new(padded, tone));
        spans.push(Span::plain(" "));
    }
    spans.push(Span::plain("│"));
    spans
}
