// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::Check;
use crate::ci::CiStep;
use crate::lex::{Cursor, Lexed, lex_rust, lex_swift};
use crate::repo::{FileKind, Repo};
use crate::violation::{Violation, sorted};

#[derive(Clone, Copy, Debug, Default)]
pub struct CommentsCheck;

impl Check for CommentsCheck {
    fn step(&self) -> CiStep {
        CiStep::Comments
    }

    fn run(&self, repo: &Repo) -> Vec<Violation> {
        let mut violations = Vec::new();
        for file in repo.files() {
            if file.is_third_party_source() || file.is_generated() {
                continue;
            }
            if file.kind() == FileKind::UnsupportedShebang {
                violations.push(Violation::at_line(
                    self.step(),
                    file.path(),
                    1,
                    if file.path().extension().is_some_and(|ext| ext == "sh") {
                        UNSUPPORTED_SH_SHEBANG_MESSAGE
                    } else {
                        UNSUPPORTED_SHEBANG_MESSAGE
                    },
                ));
            }
            let (found, uncertain, bare_slash) = match file.kind() {
                FileKind::Rust => lexed_comments(lex_rust(file.text())),
                FileKind::Swift => lexed_comments(lex_swift(file.text())),
                FileKind::Toml => (toml_comments(file.text()), Vec::new(), Vec::new()),
                FileKind::Shell => (shell_comments(file.text()), Vec::new(), Vec::new()),
                FileKind::Dockerfile => (dockerfile_comments(file.text()), Vec::new(), Vec::new()),
                FileKind::UnsupportedShebang => (Vec::new(), Vec::new(), Vec::new()),
            };
            let swift_shebang = file.kind() == FileKind::Swift && file.text().starts_with("#!");
            violations.extend(uncertain.into_iter().map(|line| {
                let message = if swift_shebang && line == 1 {
                    SWIFT_SHEBANG_MESSAGE
                } else {
                    UNCERTAIN_MESSAGE
                };
                Violation::at_line(self.step(), file.path(), line, message)
            }));
            violations.extend(bare_slash.into_iter().map(|line| {
                Violation::at_line(self.step(), file.path(), line, BARE_SLASH_MESSAGE)
            }));
            let mut next_directive = 1;
            for comment in found {
                if !is_allowed(file.kind(), &comment, &mut next_directive) {
                    violations.push(Violation::at_line(
                        self.step(),
                        file.path(),
                        comment.line,
                        "comments are not allowed (D17); only SPDX headers, a shebang, and parser directives are",
                    ));
                }
            }
        }
        sorted(violations)
    }
}

const UNCERTAIN_MESSAGE: &str =
    "cannot lex Swift with certainty; rewrite the line so no comment can hide on it (D17)";

const SWIFT_SHEBANG_MESSAGE: &str = "Swift files carry no shebang: delete line 1";

const BARE_SLASH_MESSAGE: &str =
    "Swift: put spaces around / (division) or write a regex literal as #/…/#";

const UNSUPPORTED_SHEBANG_MESSAGE: &str = "unsupported shebang: give the file a known extension";

const UNSUPPORTED_SH_SHEBANG_MESSAGE: &str =
    "unsupported shebang: use one of the six allowed shell shebangs or delete line 1";

const COPYRIGHT_HOLDERS: [&str; 2] = ["Alexey Zhokhov", "Robin Ebers"];

const LICENSE_TAG: &str = concat!("SPDX-License", "-Identifier:");
const COPYRIGHT_TAG: &str = "SPDX-FileCopyrightText:";

struct Found {
    line: u32,
    text: String,
    after_content: bool,
}

fn is_allowed(kind: FileKind, comment: &Found, next_directive: &mut u32) -> bool {
    let header = !comment.after_content && is_spdx_header(kind, &comment.text);
    match kind {
        FileKind::Shell => header || (comment.line == 1 && comment.text.starts_with("#!")),
        FileKind::Dockerfile => {
            if comment.line == *next_directive && is_directive(&comment.text) {
                *next_directive += 1;
                true
            } else {
                header
            }
        }
        FileKind::Swift => {
            header
                || (comment.line == 1
                    && !comment.after_content
                    && is_swift_tools_version(&comment.text))
        }
        FileKind::Rust | FileKind::Toml => header,
        FileKind::UnsupportedShebang => false,
    }
}

fn is_spdx_header(kind: FileKind, text: &str) -> bool {
    let (marker, strict) = if matches!(kind, FileKind::Rust | FileKind::Swift) {
        ("//", true)
    } else {
        ("#", false)
    };
    let Some(body) = text.strip_prefix(marker) else {
        return false;
    };
    let body = body.trim_start();
    if let Some(value) = body.strip_prefix(LICENSE_TAG) {
        let value = value.trim();
        !value.is_empty() && (!strict || is_license_expression(value))
    } else if let Some(value) = body.strip_prefix(COPYRIGHT_TAG) {
        let value = value.trim();
        !value.is_empty()
            && match kind {
                FileKind::Swift => is_swift_copyright(value),
                FileKind::Rust => is_plain_copyright(value),
                _ => true,
            }
    } else {
        false
    }
}

fn is_swift_copyright(value: &str) -> bool {
    let Some((years, holder)) = value.split_once(' ') else {
        return false;
    };
    let is_year = |year: &str| year.len() == 4 && year.bytes().all(|byte| byte.is_ascii_digit());
    let years_ok = match years.split_once('-') {
        Some((from, to)) => is_year(from) && is_year(to),
        None => is_year(years),
    };
    years_ok && COPYRIGHT_HOLDERS.contains(&holder)
}

fn is_plain_copyright(value: &str) -> bool {
    !value.contains("/*")
        && value
            .match_indices("//")
            .all(|(at, _)| value[..at].ends_with(':'))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Expect {
    Operand,
    Operator,
    Exception,
}

fn is_license_id(word: &str) -> bool {
    !word.is_empty()
        && !matches!(word, "AND" | "OR" | "WITH")
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'))
}

fn is_license_expression(value: &str) -> bool {
    let mut expect = Expect::Operand;
    let mut depth = 0usize;
    for segment in value.split(' ') {
        let word = segment.trim_start_matches('(');
        let core = word.trim_end_matches(')');
        let opens = segment.len() - word.len();
        let closes = word.len() - core.len();
        let tokens = std::iter::repeat_n("(", opens)
            .chain((!core.is_empty()).then_some(core))
            .chain(std::iter::repeat_n(")", closes));
        let mut seen = false;
        for token in tokens {
            seen = true;
            expect = match (expect, token) {
                (Expect::Operand, "(") => {
                    depth += 1;
                    Expect::Operand
                }
                (Expect::Operator, ")") if depth > 0 => {
                    depth -= 1;
                    Expect::Operator
                }
                (Expect::Operator, "AND" | "OR") => Expect::Operand,
                (Expect::Operator, "WITH") => Expect::Exception,
                (Expect::Operand | Expect::Exception, id) if is_license_id(id) => Expect::Operator,
                _ => return false,
            };
        }
        if !seen {
            return false;
        }
    }
    depth == 0 && expect == Expect::Operator
}

fn is_swift_tools_version(text: &str) -> bool {
    text.strip_prefix("//")
        .map(str::trim_start)
        .and_then(|body| body.strip_prefix("swift-tools-version:"))
        .map(str::trim)
        .is_some_and(|version| {
            !version.is_empty()
                && version
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        })
}

fn is_directive(text: &str) -> bool {
    let body = text.trim_start_matches('#').trim_start();
    ["syntax", "escape", "check"].iter().any(|name| {
        body.strip_prefix(name)
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    })
}

fn lexed_comments(lexed: Lexed) -> (Vec<Found>, Vec<u32>, Vec<u32>) {
    let found = lexed
        .comments
        .into_iter()
        .map(|comment| Found {
            line: comment.line,
            text: comment.text,
            after_content: comment.tokens_before > 0,
        })
        .collect();
    (found, lexed.uncertain, lexed.bare_slash)
}

fn hash_comment(cursor: &mut Cursor, after_content: bool) -> Found {
    let line = cursor.line();
    Found {
        line,
        text: cursor.rest_of_line(),
        after_content,
    }
}

fn toml_comments(text: &str) -> Vec<Found> {
    let mut cursor = Cursor::new(text);
    let mut found = Vec::new();
    let mut content = false;
    while let Some(c) = cursor.peek(0) {
        match c {
            '#' => found.push(hash_comment(&mut cursor, content)),
            '"' | '\'' => {
                content = true;
                toml_string(&mut cursor, c);
            }
            c if c.is_whitespace() => {
                cursor.bump();
            }
            _ => {
                content = true;
                cursor.bump();
            }
        }
    }
    found
}

fn toml_string(cursor: &mut Cursor, quote: char) {
    if cursor.run_of(quote) >= 3 {
        toml_multiline(cursor, quote);
    } else {
        toml_single_line(cursor, quote);
    }
}

fn toml_multiline(cursor: &mut Cursor, quote: char) {
    let escapes = quote == '"';
    cursor.skip(3);
    loop {
        match cursor.peek(0) {
            None => return,
            Some('\\') if escapes => cursor.skip(2),
            Some(c) if c == quote && cursor.run_of(quote) >= 3 => {
                let run = cursor.run_of(quote);
                cursor.skip(run.min(5));
                return;
            }
            Some(_) => {
                cursor.bump();
            }
        }
    }
}

fn toml_single_line(cursor: &mut Cursor, quote: char) {
    let escapes = quote == '"';
    cursor.bump();
    loop {
        match cursor.peek(0) {
            None | Some('\n') => return,
            Some('\\') if escapes => {
                cursor.bump();
                if cursor.peek(0) != Some('\n') {
                    cursor.bump();
                }
            }
            Some(c) if c == quote => {
                cursor.bump();
                return;
            }
            Some(_) => {
                cursor.bump();
            }
        }
    }
}

struct Heredoc {
    delimiter: String,
    strip_tabs: bool,
}

fn is_shell_boundary(c: char) -> bool {
    c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')' | '`' | '<' | '>')
}

fn shell_comments(text: &str) -> Vec<Found> {
    let mut cursor = Cursor::new(text);
    let mut found = Vec::new();
    let mut content = false;
    let mut word_start = true;
    let mut pending: Vec<Heredoc> = Vec::new();
    while let Some(c) = cursor.peek(0) {
        match c {
            '#' if word_start => found.push(hash_comment(&mut cursor, content)),
            '\\' => {
                content = true;
                cursor.bump();
                word_start = cursor.bump() == Some('\n');
            }
            '\'' => {
                content = true;
                word_start = false;
                cursor.bump();
                while cursor.bump().is_some_and(|inner| inner != '\'') {}
            }
            '"' => {
                content = true;
                word_start = false;
                cursor.bump();
                shell_double_quoted(&mut cursor);
            }
            '$' if cursor.peek(1) == Some('(') && cursor.peek(2) == Some('(') => {
                content = true;
                word_start = false;
                skip_arithmetic(&mut cursor);
            }
            '<' if cursor.run_of('<') >= 3 => {
                content = true;
                word_start = true;
                cursor.skip(3);
            }
            '<' if cursor.run_of('<') == 2 => {
                content = true;
                cursor.skip(2);
                pending.extend(heredoc_delimiter(&mut cursor));
                word_start = false;
            }
            '\n' => {
                cursor.bump();
                skip_heredoc_bodies(&mut cursor, &mut pending);
                word_start = true;
            }
            c if is_shell_boundary(c) => {
                if !c.is_whitespace() {
                    content = true;
                }
                word_start = true;
                cursor.bump();
            }
            _ => {
                content = true;
                word_start = false;
                cursor.bump();
            }
        }
    }
    found
}

fn skip_arithmetic(cursor: &mut Cursor) {
    cursor.skip(3);
    let mut depth = 2usize;
    while depth > 0 {
        match cursor.bump() {
            None => break,
            Some('(') => depth += 1,
            Some(')') => depth -= 1,
            Some(_) => {}
        }
    }
}

fn shell_double_quoted(cursor: &mut Cursor) {
    loop {
        match cursor.bump() {
            None | Some('"') => break,
            Some('\\') => {
                cursor.bump();
            }
            Some(_) => {}
        }
    }
}

fn heredoc_delimiter(cursor: &mut Cursor) -> Option<Heredoc> {
    let strip_tabs = cursor.peek(0) == Some('-');
    if strip_tabs {
        cursor.bump();
    }
    while matches!(cursor.peek(0), Some(' ' | '\t')) {
        cursor.bump();
    }
    let mut delimiter = String::new();
    while let Some(c) = cursor.peek(0) {
        match c {
            '\'' | '"' => {
                cursor.bump();
                while let Some(inner) = cursor.bump() {
                    if inner == c {
                        break;
                    }
                    delimiter.push(inner);
                }
            }
            '\\' => {
                cursor.bump();
                delimiter.extend(cursor.bump());
            }
            c if is_shell_boundary(c) => break,
            c => {
                delimiter.push(c);
                cursor.bump();
            }
        }
    }
    (!delimiter.is_empty()).then_some(Heredoc {
        delimiter,
        strip_tabs,
    })
}

fn skip_heredoc_bodies(cursor: &mut Cursor, pending: &mut Vec<Heredoc>) {
    for heredoc in pending.drain(..) {
        while cursor.peek(0).is_some() {
            let line = cursor.rest_of_line();
            cursor.bump();
            let line = line.trim_end_matches('\r');
            let line = if heredoc.strip_tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            if line == heredoc.delimiter {
                break;
            }
        }
    }
}

fn dockerfile_comments(text: &str) -> Vec<Found> {
    let mut found = Vec::new();
    let mut content = false;
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            found.push(Found {
                line: u32::try_from(index + 1).unwrap_or(u32::MAX),
                text: trimmed.to_owned(),
                after_content: content,
            });
        } else if !trimmed.is_empty() {
            content = true;
        }
    }
    found
}
