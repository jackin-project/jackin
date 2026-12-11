// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use crate::ClientError;

const MAX_NAME: usize = 128;
const LOADER_PREFIXES: [&str; 2] = ["LD_", "DYLD_"];

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CredentialVariable(String);

impl CredentialVariable {
    pub fn parse(name: &str) -> Result<Self, ClientError> {
        let mut chars = name.chars();
        let shaped = chars
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
            && name.len() <= MAX_NAME;
        if !shaped {
            return Err(invalid(name, "is not a valid environment variable name"));
        }
        if LOADER_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            return Err(invalid(name, "would change how the child loads code"));
        }
        Ok(Self(name.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn invalid(name: &str, why: &str) -> ClientError {
    ClientError::InvalidCredentialVariable {
        detail: format!("{name:?} {why}"),
    }
}

#[cfg(test)]
mod tests;
