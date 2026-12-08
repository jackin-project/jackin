// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::time::Duration;

use jackin_core::TerminalText;
use jackin_usage::SkipReason;
use jackin_usage::view::{Ctx, Line, Span, Tone, text};
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at};
use uuid::Uuid;

use super::overview;
use crate::error::CommandError;
use crate::output::Io;
use crate::terminal::Terminal;

const SPINNERS: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const GRACE: Duration = Duration::from_millis(80);
const TICK: Duration = Duration::from_millis(100);
const MAX_COLUMNS: usize = 100;
const MAX_ACTIVITY_CHARS: usize = MAX_COLUMNS * 4;

#[derive(Debug)]
pub(super) enum Status<'a> {
    Ok,
    Skipped {
        reason: SkipReason,
        text: &'a str,
        recovery: Option<(Uuid, &'a str)>,
    },
    Failed {
        error: &'a str,
        recovery: Option<(Uuid, &'a str)>,
    },
}

#[derive(Debug)]
struct Cursor<'a> {
    io: &'a mut Io,
    footer_lines: Vec<String>,
    columns: usize,
    hidden: bool,
}

impl<'a> Cursor<'a> {
    fn hide(io: &'a mut Io, columns: usize) -> Result<Self, CommandError> {
        let cursor = Self {
            io,
            footer_lines: Vec::new(),
            columns: columns.max(1),
            hidden: true,
        };
        cursor.io.data("\x1b[?25l")?;
        Ok(cursor)
    }

    fn has_footer(&self) -> bool {
        !self.footer_lines.is_empty()
    }

    fn erase(&mut self, columns: usize) -> Result<(), CommandError> {
        self.columns = columns.max(1);
        let lines: usize = std::mem::take(&mut self.footer_lines)
            .into_iter()
            .map(|line| wrapped_rows(&line, self.columns))
            .sum();
        if lines > 0 {
            self.io.data(&format!("\r\x1b[{lines}A\x1b[0J"))?;
        }
        Ok(())
    }

    fn footer(&mut self, lines: &[Line], columns: usize) -> Result<(), CommandError> {
        self.columns = columns.max(1);
        let rendered: Vec<String> = lines.iter().map(Line::text).collect();
        self.footer_lines.clear();
        if !lines.is_empty() {
            self.io.lines(lines)?;
        }
        self.footer_lines = rendered;
        Ok(())
    }

    fn show(&mut self) -> Result<(), CommandError> {
        if self.hidden {
            self.io.data("\x1b[?25h")?;
            self.hidden = false;
        }
        Ok(())
    }

    fn close(&mut self, columns: usize) -> Result<(), CommandError> {
        let erased = self.erase(columns);
        erased.and(self.show())
    }
}

impl Drop for Cursor<'_> {
    fn drop(&mut self) {
        drop(self.close(self.columns));
    }
}

#[derive(Debug)]
struct Activity {
    label: String,
    started: Instant,
}

impl Activity {
    fn new(label: String) -> Self {
        let end = label
            .char_indices()
            .nth(MAX_ACTIVITY_CHARS)
            .map_or(label.len(), |(index, _)| index);
        Self {
            label: one_line(&label[..end]),
            started: Instant::now(),
        }
    }

    fn line(&self, spinner: &str, now: Instant, columns: usize) -> Line {
        let elapsed = format_elapsed(now.duration_since(self.started));
        active_line(spinner, &self.label, &elapsed, columns)
    }
}

#[derive(Debug, Default)]
enum Phase {
    #[default]
    Poll,
    Hub(Activity),
    Browser {
        activity: Activity,
        count: usize,
    },
}

#[derive(Debug, Default)]
struct Counts {
    total: usize,
    done: usize,
    skipped: usize,
    failed: usize,
}

#[derive(Debug)]
struct Progress {
    started: Instant,
    phase: Phase,
    workers: Vec<(Uuid, Activity)>,
    counts: Counts,
    frame: usize,
}

#[derive(Debug)]
pub(super) struct LiveRefresh<'a> {
    cursor: Cursor<'a>,
    terminal: &'a mut dyn Terminal,
    progress: Progress,
    ticks: Interval,
    accounts_announced: bool,
}

impl<'a> LiveRefresh<'a> {
    pub(super) fn new(
        io: &'a mut Io,
        terminal: &'a mut dyn Terminal,
    ) -> Result<Self, CommandError> {
        let started = Instant::now();
        let mut ticks = interval_at(started + GRACE, TICK);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let columns = usize::from(terminal.size().cols.get()).max(1);
        Ok(Self {
            cursor: Cursor::hide(io, columns)?,
            terminal,
            progress: Progress {
                started,
                phase: Phase::default(),
                workers: Vec::new(),
                counts: Counts::default(),
                frame: 0,
            },
            ticks,
            accounts_announced: false,
        })
    }

    pub(super) fn begin_accounts(&mut self, total: usize) -> Result<(), CommandError> {
        self.progress.counts.total = total;
        if total == 0 || self.accounts_announced {
            return Ok(());
        }
        let cols = self.terminal_columns();
        self.cursor.erase(cols)?;
        self.accounts_announced = true;
        let header = format!("Refreshing {}…", text::plural(total, "account"));
        self.print(header, Tone::Strong)
    }

    pub(super) fn dismiss(mut self) -> Result<(), CommandError> {
        let cols = self.terminal_columns();
        self.cursor.close(cols)
    }

    pub(super) fn start_worker(&mut self, id: Uuid, label: String) {
        self.progress.workers.push((id, Activity::new(label)));
    }

    pub(super) fn worker_elapsed(&mut self, id: Uuid) -> Duration {
        self.progress
            .workers
            .iter()
            .position(|(worker, _)| *worker == id)
            .map_or(Duration::ZERO, |index| {
                self.progress.workers.remove(index).1.started.elapsed()
            })
    }

    pub(super) fn start_hub(&mut self, index: usize, total: usize) {
        self.progress.phase = Phase::Hub(Activity::new(format!("Syncing hub {index}/{total}")));
    }

    pub(super) fn finish_hub(&mut self, id: Uuid, error: Option<&str>) -> Result<(), CommandError> {
        let Phase::Hub(activity) = std::mem::take(&mut self.progress.phase) else {
            return Ok(());
        };
        let cols = self.terminal_columns();
        self.cursor.erase(cols)?;
        if let Some(error) = error {
            let name = format!("hub {id}: {}", one_line(error));
            let mut lines = text::wrap(
                vec![Span::new("  failed  ", Tone::Crit)],
                overview::ENTRY_INDENT,
                &[text::Part::new(name, Tone::Plain).atom(id.to_string())],
                self.columns(),
            );
            let elapsed = format_elapsed(activity.started.elapsed());
            if !time_row(&mut lines, &elapsed, self.live_columns()) {
                lines.push(Line::of(vec![
                    Span::plain(" ".repeat(overview::ENTRY_INDENT)),
                    Span::dim(elapsed),
                ]));
            }
            self.cursor.io.lines(&lines)?;
        }
        Ok(())
    }

    pub(super) fn start_browser(&mut self, count: usize) {
        let label = format!("Browser capture · waiting on extension ({count} accounts)");
        self.progress.phase = Phase::Browser {
            activity: Activity::new(label),
            count,
        };
    }

    pub(super) fn finish_browser(&mut self) -> Duration {
        match std::mem::take(&mut self.progress.phase) {
            Phase::Browser { activity, .. } => activity.started.elapsed(),
            _ => Duration::ZERO,
        }
    }

    pub(super) fn complete(
        &mut self,
        name: &str,
        elapsed: Duration,
        status: Status<'_>,
    ) -> Result<(), CommandError> {
        let cols = self.terminal_columns();
        self.cursor.erase(cols)?;
        if let Phase::Browser { count, .. } = &mut self.progress.phase {
            *count = count.saturating_sub(1);
        }
        self.progress.counts.done += 1;
        let name = one_line(name);
        let (tag, tone, body, timed, recovery) = match status {
            Status::Ok => ("  ok      ", Tone::Ok, name, true, None),
            Status::Skipped {
                reason,
                text,
                recovery,
            } => {
                self.progress.counts.skipped += 1;
                let timed = elapsed.as_millis() > 0
                    && !matches!(
                        reason,
                        SkipReason::PushFeedOnly
                            | SkipReason::WithinPollCooldown
                            | SkipReason::BrowserNotConnected
                    );
                (
                    "  skipped ",
                    Tone::Warn,
                    format!("{name}: {}", one_line(text)),
                    timed,
                    recovery,
                )
            }
            Status::Failed { error, recovery } => {
                self.progress.counts.failed += 1;
                (
                    "  failed  ",
                    Tone::Crit,
                    format!("{name}: {}", one_line(error)),
                    true,
                    recovery,
                )
            }
        };
        let columns = self.columns();
        let mut lines = overview::entry(tag, tone, &body, columns);
        if timed {
            time_row(&mut lines, &format_elapsed(elapsed), self.live_columns());
        }
        if let Some((id, command)) = recovery {
            lines.extend(overview::recovery_row(id, command, columns));
        }
        self.cursor.io.lines(&lines)
    }

    pub(super) async fn tick(&mut self) -> Result<(), CommandError> {
        self.ticks.tick().await;
        if self.cursor.has_footer() {
            self.progress.frame = (self.progress.frame + 1) % SPINNERS.len();
        }
        self.redraw()
    }

    pub(super) fn redraw(&mut self) -> Result<(), CommandError> {
        let now = Instant::now();
        if now.duration_since(self.progress.started) < GRACE || !self.progress.has_activity() {
            return Ok(());
        }
        let lines = self
            .progress
            .footer(now, self.live_columns(), self.max_footer_rows());
        let cols = self.terminal_columns();
        self.cursor.erase(cols)?;
        self.cursor.footer(&lines, cols)
    }

    pub(super) fn browser_elapsed(&self) -> Duration {
        match &self.progress.phase {
            Phase::Browser { activity, .. } => activity.started.elapsed(),
            _ => Duration::ZERO,
        }
    }

    pub(super) fn settle(&mut self) -> Result<(), CommandError> {
        let cols = self.terminal_columns();
        self.cursor.close(cols)?;
        let columns = self.columns();
        let mut lines = vec![Line::blank()];
        lines.extend(
            self.progress
                .counts
                .settled(self.progress.started.elapsed(), columns),
        );
        lines.extend(overview::view_commands(columns));
        self.cursor.io.lines(&lines)
    }

    pub(super) fn cancel(&mut self) -> Result<(), CommandError> {
        let cols = self.terminal_columns();
        self.cursor.erase(cols)?;
        let message = if self.accounts_announced {
            format!(
                "Cancelled after {} of {} accounts ({} interrupted) · {}",
                self.progress.counts.done,
                self.progress.counts.total,
                self.progress.in_flight(),
                format_elapsed(self.progress.started.elapsed())
            )
        } else {
            format!(
                "Cancelled hub sync · {}",
                format_elapsed(self.progress.started.elapsed())
            )
        };
        self.print(message, Tone::Warn)?;
        self.cursor.show()
    }

    fn columns(&self) -> usize {
        Ctx::new(self.terminal.size().cols.get()).columns()
    }

    fn terminal_columns(&self) -> usize {
        usize::from(self.terminal.size().cols.get()).max(1)
    }

    fn terminal_rows(&self) -> usize {
        usize::from(self.terminal.size().rows.get())
    }

    fn max_footer_rows(&self) -> usize {
        if self.terminal_columns() < 2 {
            0
        } else {
            self.terminal_rows().saturating_sub(1)
        }
    }

    fn live_columns(&self) -> usize {
        self.terminal_columns()
            .saturating_sub(1)
            .clamp(1, MAX_COLUMNS)
    }

    fn print(&mut self, message: String, tone: Tone) -> Result<(), CommandError> {
        let columns = self.columns();
        self.cursor.io.lines(&text::wrap(
            Vec::new(),
            0,
            &[text::Part::new(message, tone)],
            columns,
        ))
    }
}

impl Drop for LiveRefresh<'_> {
    fn drop(&mut self) {
        let cols = self.terminal_columns();
        drop(self.cursor.close(cols));
    }
}

impl Progress {
    fn footer(&self, now: Instant, columns: usize, max_rows: usize) -> Vec<Line> {
        if max_rows == 0 {
            return Vec::new();
        }
        let spinner = SPINNERS[self.frame];
        let blank = usize::from(max_rows >= 3);
        let detail_budget = max_rows.saturating_sub(1 + blank);
        let mut lines = Vec::with_capacity(max_rows);
        if blank > 0 {
            lines.push(Line::blank());
        }
        match &self.phase {
            Phase::Poll => lines.extend(
                self.workers
                    .iter()
                    .take(detail_budget)
                    .map(|(_, activity)| activity.line(spinner, now, columns)),
            ),
            Phase::Hub(activity) | Phase::Browser { activity, .. } => {
                if detail_budget > 0 {
                    lines.push(activity.line(spinner, now, columns));
                }
            }
        }
        lines.push(self.counts.progress(
            spinner,
            self.in_flight(),
            &format_elapsed(now.duration_since(self.started)),
            columns,
        ));
        lines
    }

    fn has_activity(&self) -> bool {
        !matches!(self.phase, Phase::Poll) || !self.workers.is_empty()
    }

    fn in_flight(&self) -> usize {
        match self.phase {
            Phase::Poll => self.workers.len(),
            Phase::Hub(_) => 0,
            Phase::Browser { count, .. } => count,
        }
    }
}

impl Counts {
    fn progress(&self, spinner: &str, active: usize, elapsed: &str, columns: usize) -> Line {
        let mut counters = vec![Span::strong(format!("{}/{}", self.done, self.total))];
        let (active_label, separator, failed, skipped, tail) = match columns {
            70.. => (" · ", " · ", "failed", "skipped", ""),
            50..=69 => (" · ", " · ", "fail", "skip", ""),
            _ => (" (", ", ", "fail", "skip", ")"),
        };
        counters.push(Span::dim(format!("{active_label}{active} active")));
        if self.failed > 0 {
            counters.push(Span::dim(separator));
            counters.push(Span::new(format!("{} {failed}", self.failed), Tone::Crit));
        }
        if self.skipped > 0 {
            counters.push(Span::dim(separator));
            counters.push(Span::new(format!("{} {skipped}", self.skipped), Tone::Warn));
        }
        counters.push(Span::dim(tail));

        let elapsed = Span::dim(format!(" · {elapsed}"));
        let budget = columns.saturating_sub(elapsed.width());
        let cells = if columns >= 70 { 20 } else { 10 };
        let bar_room = budget.saturating_sub(counters.iter().map(Span::width).sum::<usize>() + 2);
        let mut spans = if columns >= 50 && bar_room > 0 {
            self.bar(cells.min(bar_room))
        } else if columns < 50 {
            vec![Span::strong(spinner), Span::plain(" ")]
        } else {
            Vec::new()
        };
        spans.extend(counters);
        let mut clipped = clip(spans, budget);
        clipped.push(elapsed);
        Line::of(clip(clipped, columns))
    }

    fn bar(&self, cells: usize) -> Vec<Span> {
        let filled = self
            .done
            .min(self.total)
            .saturating_mul(cells)
            .checked_div(self.total)
            .unwrap_or_default();
        let tone = if self.failed == 0 {
            Tone::Ok
        } else {
            Tone::Warn
        };
        vec![
            Span::new("█".repeat(filled), tone),
            Span::dim("░".repeat(cells - filled)),
            Span::plain("  "),
        ]
    }

    fn settled(&self, elapsed: Duration, columns: usize) -> Vec<Line> {
        let ok = self.done - self.failed - self.skipped;
        let accounts = text::plural(self.total, "account");
        let mut parts = vec![text::Part::new(
            format!("Refreshed {ok} of {accounts}"),
            Tone::Strong,
        )];
        if self.skipped > 0 {
            parts.push(text::Part::new(
                format!("{} skipped", self.skipped),
                Tone::Warn,
            ));
        }
        if self.failed > 0 {
            parts.push(text::Part::new(
                format!("{} failed", self.failed),
                Tone::Crit,
            ));
        }
        parts.push(text::Part::new(format_elapsed(elapsed), Tone::Dim));
        text::wrap(Vec::new(), 0, &parts, columns)
    }
}

fn active_line(spinner: &str, label: &str, elapsed: &str, columns: usize) -> Line {
    let mut spans = vec![Span::plain("  "), Span::strong(spinner), Span::plain("  ")];
    let used = spans.iter().map(Span::width).sum::<usize>();
    let room = columns.saturating_sub(used + 2 + text::width(elapsed));
    spans.push(Span::plain(text::truncate(label, room)));
    let mut line = Line::of(clip(spans, columns));
    align_elapsed(&mut line, elapsed, columns);
    line
}

fn clip(spans: Vec<Span>, columns: usize) -> Vec<Span> {
    let mut room = columns;
    let mut output = Vec::new();
    for mut span in spans {
        let width = span.width();
        if width > room {
            span.text = text::truncate(&span.text, room);
            output.push(span);
            break;
        }
        room -= width;
        output.push(span);
    }
    output
}

fn time_row(lines: &mut [Line], elapsed: &str, columns: usize) -> bool {
    let [line] = lines else { return false };
    align_elapsed(line, elapsed, columns)
}

fn align_elapsed(line: &mut Line, elapsed: &str, columns: usize) -> bool {
    let gap = columns.saturating_sub(line.width() + text::width(elapsed));
    if gap == 0 {
        return false;
    }
    line.0.push(Span::plain(" ".repeat(gap)));
    line.0.push(Span::dim(elapsed));
    true
}

fn format_elapsed(elapsed: Duration) -> String {
    let millis = elapsed.as_millis();
    if millis < 1000 {
        return format!("{millis}ms");
    }
    let tenths = (millis + 50) / 100;
    format!("{}.{}s", tenths / 10, tenths % 10)
}

fn one_line(text: &str) -> String {
    TerminalText::sanitize(text.as_bytes())
        .as_str()
        .replace(['\n', '\t'], " ")
}

fn next_unit_end(value: &str) -> usize {
    let mut chars = value.char_indices();
    let Some((_, first)) = chars.next() else {
        return 0;
    };
    let mut in_zwj = first == '\u{200d}';
    let mut can_modify = !first.is_ascii();
    let mut ri_count = usize::from(('\u{1f1e6}'..='\u{1f1ff}').contains(&first));
    let mut encoded = [0_u8; 4];
    for (index, ch) in chars {
        if in_zwj {
            in_zwj = ch == '\u{200d}';
            can_modify = !ch.is_ascii();
            ri_count = 0;
            continue;
        }
        if ch == '\u{200d}' {
            in_zwj = true;
            ri_count = 0;
            continue;
        }
        if ('\u{1f1e6}'..='\u{1f1ff}').contains(&ch) && ri_count % 2 == 1 {
            ri_count += 1;
            can_modify = false;
            continue;
        }
        if ('\u{1f3fb}'..='\u{1f3ff}').contains(&ch) && can_modify {
            can_modify = false;
            ri_count = 0;
            continue;
        }
        let zero_or_tag = matches!(ch, '\u{fe0e}' | '\u{fe0f}' | '\u{20e3}')
            || ('\u{e0020}'..='\u{e007f}').contains(&ch)
            || text::width(ch.encode_utf8(&mut encoded)) == 0;
        if zero_or_tag {
            ri_count = 0;
            continue;
        }
        return index;
    }
    value.len()
}

fn wrapped_rows(line: &str, columns: usize) -> usize {
    let columns = columns.max(1);
    let mut rows = 1_usize;
    let mut col = 0_usize;
    let mut rest = line;
    while !rest.is_empty() {
        let end = next_unit_end(rest);
        let width = text::width(&rest[..end]);
        if width > 0 && col + width > columns && col > 0 {
            rows += 1;
            col = 0;
        }
        col += width;
        rest = &rest[end..];
    }
    rows
}
