// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::num::NonZeroU32;
use std::path::Path;

use unicode_general_category::{GeneralCategory, get_general_category};
use uuid::Uuid;

use crate::locate::{ClientConfig, Install, xdg_env};
use crate::{AccountId, ClientError, ProviderId};

const MAX_LABEL_CHARS: usize = 80;

fn invalid(detail: impl Into<String>) -> ClientError {
    ClientError::InvalidAction {
        detail: detail.into(),
    }
}

fn unprintable(c: char) -> bool {
    c != '\u{200d}'
        && (c.is_control()
            || matches!(
                get_general_category(c),
                GeneralCategory::LineSeparator
                    | GeneralCategory::ParagraphSeparator
                    | GeneralCategory::Format
            ))
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Label(String);

impl Label {
    pub fn parse(text: &str) -> Result<Self, ClientError> {
        if text.is_empty() {
            Err(invalid("the label is empty"))
        } else if text.chars().any(unprintable) {
            Err(invalid(
                "the label contains a control, line break or invisible formatting character",
            ))
        } else if text.chars().count() > MAX_LABEL_CHARS {
            Err(invalid(format!(
                "the label is longer than {MAX_LABEL_CHARS} characters"
            )))
        } else {
            Ok(Self(text.to_owned()))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalAction {
    Connect {
        provider: ProviderId,
    },
    Reconnect {
        account: AccountId,
    },
    ReplaceKey {
        account: AccountId,
    },
    Rename {
        account: AccountId,
        label: Label,
    },
    Remove {
        account: AccountId,
    },
    Redeem {
        account: AccountId,
        reset: NonZeroU32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalScript {
    pub file_name: String,
    pub body: String,
    pub display_command: String,
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn account_arg(account: AccountId) -> String {
    account.as_uuid().hyphenated().to_string()
}

fn arguments(action: &TerminalAction) -> (&'static str, Vec<String>) {
    match action {
        TerminalAction::Connect { provider } => (
            "connect",
            vec![
                "account".to_owned(),
                "usage".to_owned(),
                "connect".to_owned(),
                "--".to_owned(),
                quote(provider.as_str()),
            ],
        ),
        TerminalAction::Reconnect { account } => {
            ("reconnect", account_command("reconnect", *account))
        }
        TerminalAction::ReplaceKey { account } => {
            ("replace-key", account_command("replace-key", *account))
        }
        TerminalAction::Rename { account, label } => {
            let mut words = account_command("rename", *account);
            words.push("--".to_owned());
            words.push(quote(label.as_str()));
            ("rename", words)
        }
        TerminalAction::Remove { account } => ("rm", account_command("rm", *account)),
        TerminalAction::Redeem { account, reset } => (
            "redeem",
            vec![
                "usage".to_owned(),
                "redeem".to_owned(),
                account_arg(*account),
                reset.to_string(),
            ],
        ),
    }
}

fn account_command(verb: &str, account: AccountId) -> Vec<String> {
    vec![
        "account".to_owned(),
        "usage".to_owned(),
        verb.to_owned(),
        account_arg(account),
    ]
}

fn printable<'a>(path: &'a Path, what: &str) -> Result<&'a str, ClientError> {
    path.to_str()
        .filter(|text| !text.chars().any(char::is_control))
        .ok_or_else(|| invalid(format!("the {what} is not printable text")))
}

pub fn terminal_script(
    install: &Install,
    config: &ClientConfig,
    action: &TerminalAction,
) -> Result<TerminalScript, ClientError> {
    config.validate()?;
    let mut env = String::new();
    for (key, value) in xdg_env(install.login(), config) {
        let value = printable(&value, "XDG directory")?;
        env.push_str(&format!("{key}={} ", quote(value)));
    }
    let path = printable(install.path(), "jackin path")?;
    let (verb, words) = arguments(action);
    let command = format!("{} {}", quote(path), words.join(" "));
    Ok(TerminalScript {
        file_name: format!("jackin-usage-{verb}-{}.command", Uuid::new_v4().simple()),
        body: format!("#!/bin/sh\nrm -f -- \"$0\"\n{env}exec {command}\n"),
        display_command: format!("{env}{command}"),
    })
}

#[cfg(test)]
mod tests;
