// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use super::Check;
use crate::ci::CiStep;
use crate::repo::Repo;
use crate::violation::{Violation, sorted};

pub const SECRET_IGNORE_FILES: [&str; 2] = [".gitleaksignore", ".betterleaksignore"];

const COMMIT_ID_LEN: usize = 40;

#[derive(Clone, Copy, Debug, Default)]
pub struct SecretIgnoresCheck;

impl Check for SecretIgnoresCheck {
    fn step(&self) -> CiStep {
        CiStep::SecretIgnores
    }

    fn run(&self, repo: &Repo) -> Vec<Violation> {
        let mut violations = Vec::new();
        for name in SECRET_IGNORE_FILES {
            let path = Path::new(name);
            match fs::read_to_string(repo.root().join(path)) {
                Ok(text) => violations.extend(path_only_entries(path, &text)),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => violations.push(Violation::at_file(
                    CiStep::SecretIgnores,
                    path,
                    format!("cannot read the file: {error}"),
                )),
            }
        }
        sorted(violations)
    }
}

fn path_only_entries(path: &Path, text: &str) -> Vec<Violation> {
    text.lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let entry = line.trim();
            if entry.is_empty() || entry.starts_with('#') || is_commit_keyed(entry) {
                return None;
            }
            let number = u32::try_from(index + 1).unwrap_or(u32::MAX);
            Some(Violation::at_line(
                CiStep::SecretIgnores,
                path,
                number,
                "the entry is not keyed by a commit; a path-only fingerprint silences the same rule at the same line in every later commit, so list the finding as <40-hex commit>:<file>:<rule>:<line>",
            ))
        })
        .collect()
}

fn is_commit_keyed(entry: &str) -> bool {
    let bytes = entry.as_bytes();
    bytes.len() > COMMIT_ID_LEN
        && bytes[..COMMIT_ID_LEN]
            .iter()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && bytes[COMMIT_ID_LEN] == b':'
}
