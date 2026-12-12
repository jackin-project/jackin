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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Cell {
    pub spans: Vec<Span>,
    pub shrink_at: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Segment {
    pub span: usize,
    pub align: Align,
    pub cell: Cell,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RowKind {
    Data(Vec<Segment>),
    Divider,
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

impl Cell {
    pub(super) fn plain(text: impl Into<String>) -> Self {
        Self::styled(text, Tone::Plain)
    }

    pub(super) fn styled(text: impl Into<String>, tone: Tone) -> Self {
        Self::from_spans(vec![Span::new(text, tone)])
    }

    pub(super) fn from_spans(spans: Vec<Span>) -> Self {
        Self {
            spans,
            shrink_at: None,
        }
    }

    #[must_use]
    pub(super) fn shrink_at(mut self, index: usize) -> Self {
        self.shrink_at = Some(index);
        self
    }

    pub(super) fn width(&self) -> usize {
        self.spans.iter().map(Span::width).sum()
    }

    pub(super) fn truncate(&self, max_width: usize) -> Vec<Span> {
        let original_width = self.width();
        if original_width <= max_width {
            return self
                .spans
                .iter()
                .filter(|span| !span.text.is_empty())
                .cloned()
                .collect();
        }
        let mut spans = self.spans.clone();
        if let Some(span) = self.shrink_at.and_then(|index| spans.get_mut(index))
            && original_width - span.width() < max_width
        {
            let available = max_width - (original_width - span.width());
            let trimmed = span.text.trim_end();
            let trailing = &span.text[trimmed.len()..];
            span.text = format!(
                "{}{}",
                text::truncate(trimmed, available.saturating_sub(text::width(trailing))),
                trailing,
            );
        }
        truncate_spans(spans, max_width)
    }
}

pub(super) fn truncate_account_spans(
    spans: Vec<Span>,
    is_duplicate: bool,
    max_width: usize,
) -> Vec<Span> {
    let total_width: usize = spans.iter().map(Span::width).sum();
    if total_width <= max_width {
        return spans;
    }
    if is_duplicate
        && spans.len() > 1
        && let Some(short) = spans.last().cloned()
        && short.width() < max_width
    {
        let mut head = truncate_spans(
            spans[..spans.len() - 1].to_vec(),
            max_width.saturating_sub(short.width()),
        );
        head.push(short);
        return head;
    }
    truncate_spans(spans, max_width)
}

pub(super) fn truncate_spans(spans: Vec<Span>, columns: usize) -> Vec<Span> {
    if spans.iter().map(Span::width).sum::<usize>() <= columns {
        return spans;
    }
    let mut shown = Vec::new();
    let mut room = columns;
    for mut span in spans {
        let width = span.width();
        if width > room {
            if room > 0 {
                span.text = text::truncate(&span.text, room);
                shown.push(span);
            }
            break;
        }
        if !span.text.is_empty() {
            shown.push(span);
        }
        room -= width;
    }
    shown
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

fn single_columns<const N: usize>(aligns: [Align; N], cells: [(&str, Tone); N]) -> Vec<Segment> {
    aligns
        .into_iter()
        .zip(cells)
        .map(|(align, (text, tone))| Segment {
            span: 1,
            align,
            cell: Cell::styled(text, tone),
        })
        .collect()
}

pub(super) fn table_rich<const N: usize>(
    headers: [&str; N],
    aligns: [Align; N],
    rows: &[RowKind],
    shrink: impl FnOnce(&mut [usize; N]),
) -> Vec<Line> {
    let mut widths = column_widths(headers, rows);
    shrink(&mut widths);
    let divider = Line::of(vec![Span::plain(border(&widths, "├", "┼", "┤"))]);
    let mut lines = vec![
        Line::of(vec![Span::plain(border(&widths, "┌", "┬", "┐"))]),
        Line::of(row_spans(
            &widths,
            &single_columns(aligns, headers.map(|header| (header, Tone::Strong))),
        )),
        divider.clone(),
    ];
    lines.extend(rows.iter().map(|row| match row {
        RowKind::Data(segments) => Line::of(row_spans(&widths, segments)),
        RowKind::Divider => divider.clone(),
    }));
    lines.push(Line::of(vec![Span::plain(border(&widths, "└", "┴", "┘"))]));
    lines
}

pub(super) fn column_widths<const N: usize>(headers: [&str; N], rows: &[RowKind]) -> [usize; N] {
    let mut widths = headers.map(text::width);
    for row in rows {
        if let RowKind::Data(segments) = row {
            let mut column = 0;
            for segment in segments {
                if segment.span == 1 {
                    widths[column] = widths[column].max(segment.cell.width());
                }
                column += segment.span;
            }
        }
    }
    widths
}

pub(super) fn segment_width(widths: &[usize]) -> usize {
    widths.iter().sum::<usize>() + 3 * widths.len().saturating_sub(1)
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

fn row_spans(widths: &[usize], segments: &[Segment]) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut column = 0;
    for segment in segments {
        let end = column + segment.span;
        let width = segment_width(&widths[column..end]);
        column = end;
        spans.push(Span::plain("│ "));
        let mut shown = segment.cell.truncate(width);
        let padding = " ".repeat(width.saturating_sub(shown.iter().map(Span::width).sum()));
        if let [original] = segment.cell.spans.as_slice() {
            let text = shown.pop().map_or_else(String::new, |span| span.text);
            let padded = match segment.align {
                Align::Left => text + &padding,
                Align::Right => padding + &text,
            };
            spans.push(Span::new(padded, original.tone));
        } else {
            match segment.align {
                Align::Left => {
                    spans.extend(shown);
                    spans.push(Span::plain(padding));
                }
                Align::Right => {
                    spans.push(Span::plain(padding));
                    spans.extend(shown);
                }
            }
        }
        spans.push(Span::plain(" "));
    }
    spans.push(Span::plain("│"));
    spans
}
