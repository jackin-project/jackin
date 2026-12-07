// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::{FileSystem, HostPath, RepoPath};

use super::LocalTool;

const MAX_ZSHRC_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ZshProfileHint {
    pub alias: String,
    pub tool: LocalTool,
    pub target: ZshTarget,
    pub shell_injected: bool,
    pub model: Option<String>,
    pub base_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ZshTarget {
    Path(HostPath),
    OmpProfile(String),
}

pub(super) async fn scan_zshrc(fs: &dyn FileSystem, home: &HostPath) -> Vec<ZshProfileHint> {
    let Ok(zshrc) = RepoPath::parse(".zshrc") else {
        return Vec::new();
    };
    let Ok(Ok(file)) = fs.read_regular(home, &zshrc, MAX_ZSHRC_BYTES).await else {
        return Vec::new();
    };
    if file.bytes.len() > MAX_ZSHRC_BYTES {
        return Vec::new();
    }
    let Ok(text) = String::from_utf8(file.bytes) else {
        return Vec::new();
    };
    parse_zshrc(&text, home)
}

pub(super) fn parse_zshrc(text: &str, home: &HostPath) -> Vec<ZshProfileHint> {
    let mut hints = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut idx = 0;
    while idx < lines.len() {
        let trimmed = strip_comment(lines[idx]).trim();
        if trimmed.is_empty() {
            idx += 1;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("alias ") {
            let mut body = rest.to_owned();
            while body.ends_with('\\') && idx + 1 < lines.len() {
                body.pop();
                idx += 1;
                body.push(' ');
                body.push_str(strip_comment(lines[idx]).trim());
            }
            if let Some((name, rhs)) = body.split_once('=') {
                let alias_name = name.trim().to_owned();
                let unquoted = unquote(rhs.trim());
                if let Some(hint) = extract_hint(&alias_name, &unquoted, home) {
                    hints.push(hint);
                }
            }
            idx += 1;
            continue;
        }
        if let Some((fn_name, first_body)) = parse_function_header(trimmed) {
            let mut body = String::from(first_body);
            let mut depth = brace_delta(trimmed);
            while depth > 0 && idx + 1 < lines.len() {
                idx += 1;
                let line = strip_comment(lines[idx]);
                depth += brace_delta(line);
                body.push(' ');
                body.push_str(line.trim());
            }
            if let Some(hint) = extract_hint(&fn_name, &body, home) {
                hints.push(hint);
            }
            idx += 1;
            continue;
        }
        idx += 1;
    }
    hints
}

fn strip_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if !in_single => escaped = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn parse_function_header(line: &str) -> Option<(String, &str)> {
    let candidate = line.strip_prefix("function ").map_or(line, str::trim_start);
    let (name_part, after_parens) = candidate.split_once("()")?;
    let name = name_part.trim();
    if name.is_empty() || !name.chars().all(is_ident_char) {
        return None;
    }
    let rest = after_parens.trim_start();
    let body = rest.strip_prefix('{').unwrap_or(rest);
    Some((name.to_owned(), body))
}

fn brace_delta(line: &str) -> isize {
    let mut delta: isize = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if !in_single => escaped = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '{' if !in_single && !in_double => delta += 1,
            '}' if !in_single && !in_double => delta -= 1,
            _ => {}
        }
    }
    delta
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'
}

fn unquote(raw: &str) -> String {
    let trimmed = raw.trim();
    let quoted = (trimmed.starts_with('\'') && trimmed.ends_with('\''))
        || (trimmed.starts_with('"') && trimmed.ends_with('"'));
    if quoted && trimmed.len() >= 2 {
        return trimmed[1..trimmed.len() - 1].to_owned();
    }
    trimmed.to_owned()
}

fn extract_hint(alias: &str, body: &str, home: &HostPath) -> Option<ZshProfileHint> {
    if alias.is_empty() || !alias.chars().all(is_ident_char) {
        return None;
    }
    let tokens = tokenize(body);
    let mut tool: Option<LocalTool> = None;
    let mut target: Option<ZshTarget> = None;
    let mut shell_injected = false;
    let mut model: Option<String> = None;
    let mut base_url: Option<String> = None;

    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i].as_str();
        if let Some((var, val)) = token.split_once('=') {
            let var_name = var.strip_prefix("export ").unwrap_or(var).trim();
            if is_secret_assignment(var_name, val) {
                shell_injected = true;
                i += 1;
                continue;
            }
            match var_name {
                "CLAUDE_CONFIG_DIR" => {
                    if let Some(path) = expand_home(val, home) {
                        tool = Some(LocalTool::ClaudeCode);
                        target = Some(ZshTarget::Path(path));
                    }
                }
                "CODEX_HOME" => {
                    if let Some(path) = expand_home(val, home) {
                        tool = Some(LocalTool::Codex);
                        target = Some(ZshTarget::Path(path));
                    }
                }
                "PI_CODING_AGENT_DIR" => {
                    if let Some(path) = expand_home(val, home) {
                        tool = Some(LocalTool::Pi);
                        target = Some(ZshTarget::Path(path));
                    }
                }
                "OMP_HOME" => {
                    if let Some(path) = expand_home(val, home) {
                        tool = Some(LocalTool::Omp);
                        target = Some(ZshTarget::Path(path));
                    }
                }
                "ANTHROPIC_MODEL" if !contains_secret_syntax(val) && !val.is_empty() => {
                    model = Some(val.to_owned());
                }
                "ANTHROPIC_BASE_URL" if !contains_secret_syntax(val) && !val.is_empty() => {
                    base_url = Some(val.to_owned());
                }
                _ => {}
            }
        } else if token == "omp" || token.ends_with("/omp") {
            let mut j = i + 1;
            while j < tokens.len() {
                let arg = tokens[j].as_str();
                if let Some(profile_name) = parse_omp_profile_arg(arg, tokens.get(j + 1)) {
                    tool = Some(LocalTool::Omp);
                    target = Some(ZshTarget::OmpProfile(profile_name));
                    break;
                }
                j += 1;
            }
        } else if contains_secret_syntax(token) {
            shell_injected = true;
        }
        i += 1;
    }

    Some(ZshProfileHint {
        alias: alias.to_owned(),
        tool: tool?,
        target: target?,
        shell_injected,
        model,
        base_url,
    })
}

fn parse_omp_profile_arg(arg: &str, next: Option<&String>) -> Option<String> {
    let raw = if arg == "--profile" {
        next?.as_str()
    } else {
        arg.strip_prefix("--profile=")?
    };
    if is_single_profile_segment(raw) {
        Some(raw.to_owned())
    } else {
        None
    }
}

fn is_single_profile_segment(name: &str) -> bool {
    if name.is_empty()
        || name.starts_with('-')
        || name.contains('\\')
        || contains_secret_syntax(name)
    {
        return false;
    }
    let mut components = std::path::Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

fn is_secret_assignment(var: &str, val: &str) -> bool {
    let upper = var.to_ascii_uppercase();
    upper.ends_with("_KEY")
        || upper.ends_with("_TOKEN")
        || upper.ends_with("_SECRET")
        || contains_secret_syntax(val)
}

fn contains_secret_syntax(val: &str) -> bool {
    val.contains("op://") || val.contains("$(")
}

fn expand_home(raw: &str, home: &HostPath) -> Option<HostPath> {
    let unquoted = unquote(raw);
    if unquoted.is_empty() || contains_secret_syntax(&unquoted) {
        return None;
    }
    if unquoted == "~" || unquoted == "$HOME" || unquoted == "${HOME}" {
        return Some(home.clone());
    }
    if let Some(rest) = unquoted
        .strip_prefix("~/")
        .or_else(|| unquoted.strip_prefix("$HOME/"))
        .or_else(|| unquoted.strip_prefix("${HOME}/"))
    {
        return HostPath::parse(&home.as_path().join(rest)).ok();
    }
    HostPath::parse(std::path::Path::new(&unquoted)).ok()
}

fn tokenize(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut brace_var_depth: usize = 0;

    for ch in input.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' if !in_single => escaped = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '{' if !in_single && !in_double && current.ends_with('$') => {
                brace_var_depth += 1;
                current.push(ch);
            }
            '}' if !in_single && !in_double && brace_var_depth > 0 => {
                brace_var_depth -= 1;
                current.push(ch);
            }
            c if (c.is_whitespace() || c == ';' || c == '{' || c == '}')
                && !in_single
                && !in_double
                && brace_var_depth == 0 =>
            {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}
