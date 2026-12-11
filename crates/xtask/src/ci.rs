// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::ffi::OsString;
use std::fmt;
use std::io::{self, Write};
use std::process::Command;

use clap::{Args, ValueEnum};
use thiserror::Error;

use crate::checks::{
    BaselineCheck, Check, CommentsCheck, ContainersCheck, DemoGateCheck, ErrorsCheck, LayersCheck,
    PinsCheck, ScreenCheck, SecretIgnoresCheck,
};
use crate::repo::{Repo, cargo_program, without_git_env};
use crate::text::plain;
use crate::violation::Violation;

#[derive(Args, Clone, Debug)]
pub struct CiArgs {
    #[arg(
        long,
        conflicts_with = "only",
        help = "Skip the docs build; same steps as --no-docs"
    )]
    pub fast: bool,
    #[arg(
        long = "no-docs",
        conflicts_with = "only",
        help = "Skip the docs build"
    )]
    pub no_docs: bool,
    #[arg(
        long,
        value_enum,
        value_delimiter = ',',
        value_name = "STEP",
        help = "Run only the named steps, once each in plan order; repeatable and comma-delimited"
    )]
    pub only: Vec<CiStep>,
    #[arg(
        long,
        value_name = "COMMIT",
        help = "The commit the secret-ignores step measures ancestry against, as `ci/secrets-scan.ts prepare` prints it; without it the step uses the remote default branch"
    )]
    pub secrets_base: Option<String>,
}

impl CiArgs {
    #[must_use]
    pub fn profile(&self) -> CiProfile {
        if self.fast || self.no_docs {
            CiProfile::SkipDocs
        } else {
            CiProfile::Full
        }
    }

    #[must_use]
    pub fn steps(&self) -> Vec<CiStep> {
        CiStep::ALL
            .into_iter()
            .filter(|step| {
                if self.only.is_empty() {
                    step.runs_in(self.profile())
                } else {
                    self.only.contains(step)
                }
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CiProfile {
    Full,
    SkipDocs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, ValueEnum)]
pub enum CiStep {
    Fmt,
    Clippy,
    Nextest,
    Deny,
    Shear,
    Comments,
    Layers,
    Pins,
    Containers,
    Errors,
    Baseline,
    Screen,
    DemoGate,
    SecretIgnores,
    Reuse,
    Docs,
}

impl CiStep {
    pub const ALL: [CiStep; 16] = [
        CiStep::Fmt,
        CiStep::Clippy,
        CiStep::Nextest,
        CiStep::Deny,
        CiStep::Shear,
        CiStep::Comments,
        CiStep::Layers,
        CiStep::Pins,
        CiStep::Containers,
        CiStep::Errors,
        CiStep::Baseline,
        CiStep::Screen,
        CiStep::DemoGate,
        CiStep::SecretIgnores,
        CiStep::Reuse,
        CiStep::Docs,
    ];

    #[must_use]
    pub fn runs_in(self, profile: CiProfile) -> bool {
        !matches!((self, profile), (CiStep::Docs, CiProfile::SkipDocs))
    }

    fn action(self, secrets_base: Option<&str>) -> Action {
        match self {
            CiStep::Fmt => Action::Tools(vec![ToolCall::cargo(&["fmt", "--all", "--check"])]),
            CiStep::Clippy => Action::Tools(vec![ToolCall::cargo(&[
                "clippy",
                "--workspace",
                "--all-targets",
                "--all-features",
                "--locked",
                "--",
                "-D",
                "warnings",
            ])]),
            CiStep::Nextest => Action::Tools(vec![ToolCall::cargo(&[
                "nextest",
                "run",
                "--workspace",
                "--all-features",
                "--locked",
            ])]),
            CiStep::Deny => Action::Tools(vec![ToolCall::cargo(&["deny", "--locked", "check"])]),
            CiStep::Shear => Action::Tools(vec![ToolCall::cargo(&["shear", "--deny-warnings"])]),
            CiStep::Comments => Action::Check(Box::new(CommentsCheck)),
            CiStep::Layers => Action::Check(Box::new(LayersCheck)),
            CiStep::Pins => Action::Check(Box::new(PinsCheck)),
            CiStep::Containers => Action::Check(Box::new(ContainersCheck)),
            CiStep::Errors => Action::Check(Box::new(ErrorsCheck)),
            CiStep::Baseline => Action::Check(Box::new(BaselineCheck)),
            CiStep::Screen => Action::Check(Box::new(ScreenCheck::production())),
            CiStep::DemoGate => Action::Check(Box::new(DemoGateCheck::production())),
            CiStep::SecretIgnores => Action::Check(Box::new(secrets_base.map_or_else(
                SecretIgnoresCheck::default_branch,
                SecretIgnoresCheck::against,
            ))),
            CiStep::Reuse => Action::Tools(vec![ToolCall::named("reuse", &["lint"])]),
            CiStep::Docs => Action::Tools(vec![
                ToolCall::named("bun", &["install", "--frozen-lockfile"]).in_dir("docs"),
                ToolCall::named("bun", &["run", "build"]).in_dir("docs"),
            ]),
        }
    }
}

impl fmt::Display for CiStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            CiStep::Fmt => "fmt",
            CiStep::Clippy => "clippy",
            CiStep::Nextest => "nextest",
            CiStep::Deny => "deny",
            CiStep::Shear => "shear",
            CiStep::Comments => "comments",
            CiStep::Layers => "layers",
            CiStep::Pins => "pins",
            CiStep::Containers => "containers",
            CiStep::Errors => "errors",
            CiStep::Baseline => "baseline",
            CiStep::Screen => "screen",
            CiStep::DemoGate => "demo-gate",
            CiStep::SecretIgnores => "secret-ignores",
            CiStep::Reuse => "reuse",
            CiStep::Docs => "docs",
        })
    }
}

enum Action {
    Tools(Vec<ToolCall>),
    Check(Box<dyn Check>),
}

struct ToolCall {
    program: Option<&'static str>,
    args: &'static [&'static str],
    dir: &'static str,
}

impl ToolCall {
    fn cargo(args: &'static [&'static str]) -> Self {
        Self {
            program: None,
            args,
            dir: "",
        }
    }

    fn named(program: &'static str, args: &'static [&'static str]) -> Self {
        Self {
            program: Some(program),
            args,
            dir: "",
        }
    }

    fn in_dir(mut self, dir: &'static str) -> Self {
        self.dir = dir;
        self
    }

    fn program(&self) -> OsString {
        self.program.map_or_else(cargo_program, OsString::from)
    }
}

#[derive(Debug, Error)]
pub enum CiFailure {
    #[error("{step} reported {} violations", violations.len())]
    Violations {
        step: CiStep,
        violations: Vec<Violation>,
    },
    #[error(transparent)]
    Tool(#[from] CiError),
}

#[derive(Debug, Error)]
pub enum CiError {
    #[error("{step} failed with status {status}")]
    ToolFailed { step: CiStep, status: i32 },
    #[error("cannot start {}", plain(.program))]
    Spawn { program: String, source: io::Error },
    #[error("cargo metadata failed: {}", plain(.0))]
    Metadata(String),
    #[error("git ls-files failed: {}", plain(.0))]
    ListFiles(String),
    #[error("{}: not valid UTF-8: the gate cannot read it", plain(.path))]
    NotUtf8 { path: String },
    #[error("{}: path is not valid UTF-8: the gate cannot read it", plain(.path))]
    NotUtf8Path { path: String },
    #[error(transparent)]
    Io(#[from] io::Error),
}

pub fn run_ci(steps: &[CiStep], repo: &Repo, secrets_base: Option<&str>) -> Result<(), CiFailure> {
    let mut stderr = io::stderr().lock();
    for &step in steps {
        writeln!(stderr, "xtask: {step}").map_err(CiError::from)?;
        match step.action(secrets_base) {
            Action::Tools(calls) => {
                for call in &calls {
                    run_tool(step, call, repo)?;
                }
            }
            Action::Check(check) => {
                let violations = check.run(repo);
                if !violations.is_empty() {
                    return Err(CiFailure::Violations { step, violations });
                }
            }
        }
    }
    Ok(())
}

fn run_tool(step: CiStep, call: &ToolCall, repo: &Repo) -> Result<(), CiError> {
    let program = call.program();
    let status = without_git_env(&mut Command::new(&program))
        .args(call.args)
        .current_dir(repo.root().join(call.dir))
        .status()
        .map_err(|source| CiError::Spawn {
            program: program.to_string_lossy().into_owned(),
            source,
        })?;
    if status.success() {
        Ok(())
    } else {
        Err(CiError::ToolFailed {
            step,
            status: status.code().unwrap_or(-1),
        })
    }
}
