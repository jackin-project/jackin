// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;

use toml::{Table, Value};

use super::Check;
use crate::ci::CiStep;
use crate::repo::{Repo, capture, without_git_env};
use crate::violation::{Violation, sorted};

pub const SECRET_IGNORE_FILES: [&str; 2] = [".gitleaksignore", ".betterleaksignore"];

pub const DIR_IGNORE_FILE: &str = ".gitleaks-dir-ignore";

pub const GITLEAKS_CONFIG_FILE: &str = ".gitleaks.toml";

pub const POLICY_REF_ENV: &str = "SECRETS_POLICY_REF";

const DEFAULT_BASE: &str = "origin/main";

const COMMIT_ID_LEN: usize = 40;

const CONFIG_KEYS: [&str; 5] = ["title", "description", "minVersion", "extend", "allowlists"];

#[derive(Clone, Debug, Default)]
enum Base {
    #[default]
    Environment,
    DefaultBranch,
    Explicit(String),
}

#[derive(Clone, Debug, Default)]
pub struct SecretIgnoresCheck {
    base: Base,
}

impl SecretIgnoresCheck {
    #[must_use]
    pub const fn production() -> Self {
        Self {
            base: Base::Environment,
        }
    }

    #[must_use]
    pub const fn default_branch() -> Self {
        Self {
            base: Base::DefaultBranch,
        }
    }

    #[must_use]
    pub fn against(base: impl Into<String>) -> Self {
        Self {
            base: Base::Explicit(base.into()),
        }
    }

    fn base(&self, root: &Path) -> String {
        match &self.base {
            Base::Explicit(base) => base.clone(),
            Base::Environment => std::env::var(POLICY_REF_ENV)
                .ok()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| default_base(root)),
            Base::DefaultBranch => default_base(root),
        }
    }
}

impl Check for SecretIgnoresCheck {
    fn step(&self) -> CiStep {
        CiStep::SecretIgnores
    }

    fn run(&self, repo: &Repo) -> Vec<Violation> {
        let mut policy = Policy {
            root: repo.root(),
            base: self.base(repo.root()),
            history: None,
            violations: Vec::new(),
        };
        for name in SECRET_IGNORE_FILES {
            policy.commit_keyed_file(name);
        }
        policy.dir_ignore_file();
        policy.config_file();
        sorted(policy.violations)
    }
}

fn default_base(root: &Path) -> String {
    let output = capture(
        without_git_env(&mut Command::new("git"))
            .args(["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
            .current_dir(root),
    );
    match output {
        Ok(output) if output.status.success() => {
            let name = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if name.starts_with("origin/") && !name.starts_with('-') {
                return name;
            }
            DEFAULT_BASE.to_owned()
        }
        _ => DEFAULT_BASE.to_owned(),
    }
}

struct Policy<'a> {
    root: &'a Path,
    base: String,
    history: Option<Result<String, String>>,
    violations: Vec<Violation>,
}

impl Policy<'_> {
    fn read(&mut self, name: &str) -> Option<String> {
        match fs::read_to_string(self.root.join(name)) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => {
                self.violations.push(Violation::at_file(
                    CiStep::SecretIgnores,
                    Path::new(name),
                    format!("cannot read the file: {error}"),
                ));
                None
            }
        }
    }

    fn at_line(&mut self, name: &str, index: usize, message: &str) {
        let number = u32::try_from(index + 1).unwrap_or(u32::MAX);
        self.violations.push(Violation::at_line(
            CiStep::SecretIgnores,
            Path::new(name),
            number,
            message,
        ));
    }

    fn general(&mut self, message: String) {
        self.violations
            .push(Violation::general(CiStep::SecretIgnores, message));
    }

    fn git(&self, args: &[&str]) -> Result<String, String> {
        let output = capture(
            without_git_env(&mut Command::new("git"))
                .args(args)
                .current_dir(self.root),
        )
        .map_err(|error| format!("cannot run git: {error}"))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
        }
    }

    fn base_commit(&mut self) -> Result<String, String> {
        if self.history.is_none() {
            let resolved = self.resolve_base();
            if let Err(message) = &resolved {
                self.general(message.clone());
            }
            self.history = Some(resolved);
        }
        self.history.clone().unwrap_or_else(|| Err(String::new()))
    }

    fn resolve_base(&self) -> Result<String, String> {
        if self.git(&["rev-parse", "--is-shallow-repository"])? == "true" {
            return Err("the checkout is shallow, so commit ancestry cannot be checked; deepen it with `bun ci/secrets-scan.ts prepare`".to_owned());
        }
        let spec = format!("{}^{{commit}}", self.base);
        self.git(&["rev-parse", "--verify", "--end-of-options", &spec])
            .map_err(|_| {
                format!(
                    "cannot resolve the policy base {}; fetch it (`git fetch origin`) or set {POLICY_REF_ENV} to a commit that exists",
                    self.base
                )
            })
    }

    fn commit_keyed_file(&mut self, name: &str) {
        let Some(text) = self.read(name) else {
            return;
        };
        let mut ancestry: BTreeMap<String, bool> = BTreeMap::new();
        for (index, entry) in entries(&text) {
            let Some(commit) = commit_keyed(entry) else {
                self.at_line(
                    name,
                    index,
                    "the entry is not exactly <40-hex commit>:<file>:<rule>:<line>; a path-only fingerprint would silence the same rule at the same line in every later commit",
                );
                continue;
            };
            let Ok(base) = self.base_commit() else {
                return;
            };
            let known = ancestry.entry(commit.to_owned()).or_insert_with(|| {
                let spec = format!("{commit}^{{commit}}");
                self.git(&["rev-parse", "--verify", "--end-of-options", &spec])
                    .is_ok()
                    && self
                        .git(&["merge-base", "--is-ancestor", commit, &base])
                        .is_ok()
            });
            if !*known {
                let message = format!(
                    "the commit is absent from the repository or is not an ancestor of the policy base {}; list a finding only once its commit is in the base history, so a branch cannot silence its own commits",
                    self.base
                );
                self.at_line(name, index, &message);
            }
        }
    }

    fn dir_ignore_file(&mut self) {
        let Some(text) = self.read(DIR_IGNORE_FILE) else {
            return;
        };
        for (index, entry) in entries(&text) {
            if !is_dir_entry(entry) {
                self.at_line(
                    DIR_IGNORE_FILE,
                    index,
                    "the entry is not exactly <file>:<rule>:<line>",
                );
            }
        }
    }

    fn config_file(&mut self) {
        let Some(text) = self.read(GITLEAKS_CONFIG_FILE) else {
            return;
        };
        let Ok(current) = text.parse::<Table>() else {
            self.config_violation("the file is not valid TOML");
            return;
        };
        let Ok(base) = self.base_commit() else {
            return;
        };
        let spec = format!("{base}:{GITLEAKS_CONFIG_FILE}");
        let base_table = match self.git(&["show", "--end-of-options", &spec]) {
            Ok(text) => text.parse::<Table>().ok(),
            Err(_) => Some(Table::new()),
        };
        let Some(base_table) = base_table else {
            self.config_violation("the policy base file is not valid TOML");
            return;
        };
        for message in config_changes(&current, &base_table) {
            self.config_violation(&message);
        }
    }

    fn config_violation(&mut self, message: &str) {
        self.violations.push(Violation::at_file(
            CiStep::SecretIgnores,
            Path::new(GITLEAKS_CONFIG_FILE),
            message,
        ));
    }
}

fn config_changes(current: &Table, base: &Table) -> Vec<String> {
    let mut messages = Vec::new();
    for key in current
        .keys()
        .filter(|key| !CONFIG_KEYS.contains(&key.as_str()))
    {
        messages.push(format!(
            "the {key} table is not allowed; only extend and allowlists that the policy base holds can be set, because anything else can silence a finding"
        ));
    }
    let default_extend = {
        let mut table = Table::new();
        table.insert("useDefault".to_owned(), Value::Boolean(true));
        Value::Table(table)
    };
    let base_extend = base.get("extend").unwrap_or(&default_extend);
    if current.get("extend").unwrap_or(&default_extend) != base_extend {
        messages.push("extend differs from the policy base".to_owned());
    }
    let base_allowlists = base
        .get("allowlists")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    match current.get("allowlists") {
        None => {}
        Some(Value::Array(allowlists)) => {
            for (index, allowlist) in allowlists.iter().enumerate() {
                if !base_allowlists.contains(allowlist) {
                    messages.push(format!(
                        "allowlist {} is not in the policy base; an allowlist with paths or regexes can silence a new secret, so only the owner adds one outside a pull request",
                        index + 1
                    ));
                }
            }
        }
        Some(_) => messages.push("allowlists is not an array of tables".to_owned()),
    }
    messages
}

fn entries(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.lines().enumerate().filter(|(_, line)| {
        let trimmed = line.trim();
        !trimmed.is_empty() && !trimmed.starts_with('#')
    })
}

fn commit_keyed(entry: &str) -> Option<&str> {
    let mut parts = entry.split(':');
    let (commit, file, rule, line) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    (is_commit_id(commit) && is_file(file) && is_rule(rule) && is_line(line)).then_some(commit)
}

fn is_dir_entry(entry: &str) -> bool {
    let mut parts = entry.split(':');
    let (Some(file), Some(rule), Some(line), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    is_file(file) && is_rule(rule) && is_line(line)
}

fn is_commit_id(text: &str) -> bool {
    text.len() == COMMIT_ID_LEN
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_file(text: &str) -> bool {
    !text.is_empty() && !text.chars().any(char::is_whitespace)
}

fn is_rule(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

fn is_line(text: &str) -> bool {
    matches!(text.as_bytes().first(), Some(b'1'..=b'9'))
        && text.bytes().all(|byte| byte.is_ascii_digit())
}
