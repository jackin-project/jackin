// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use thiserror::Error;
use uuid::Uuid;

use super::{ConfigError, KIND_HINT, duplicate, missing};
use crate::boundary::Timestamp;
use crate::display::is_invisible_or_separator;
use crate::ids::HintId;
use crate::provider::Provider;

const NOTE_MAX: usize = 500;
const URL_MAX: usize = 2_048;
const ZONE_MAX: usize = 64;
const USED_BP_MAX: u16 = 10_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HintKind {
    Refill,
    Credit,
    #[default]
    Unknown,
}

impl HintKind {
    pub const ALL: [HintKind; 3] = [HintKind::Refill, HintKind::Credit, HintKind::Unknown];

    pub fn as_str(self) -> &'static str {
        match self {
            HintKind::Refill => "refill",
            HintKind::Credit => "credit",
            HintKind::Unknown => "unknown",
        }
    }

    pub fn parse(text: &str) -> Option<HintKind> {
        HintKind::ALL.into_iter().find(|kind| kind.as_str() == text)
    }

    pub fn moves_deadlines(self) -> bool {
        match self {
            HintKind::Refill | HintKind::Unknown => true,
            HintKind::Credit => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintForm {
    At,
    By,
    Between,
    Around,
}

impl HintForm {
    pub fn as_str(self) -> &'static str {
        match self {
            HintForm::At => "at",
            HintForm::By => "by",
            HintForm::Between => "between",
            HintForm::Around => "around",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HintRange {
    from: Timestamp,
    until: Timestamp,
}

impl HintRange {
    pub fn new(from: Timestamp, until: Timestamp) -> Option<HintRange> {
        (from < until).then_some(HintRange { from, until })
    }

    pub fn from(self) -> Timestamp {
        self.from
    }

    pub fn until(self) -> Timestamp {
        self.until
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintTime {
    At(Timestamp),
    By(Timestamp),
    Between(HintRange),
    Around(Timestamp),
}

impl HintTime {
    pub fn form(self) -> HintForm {
        match self {
            HintTime::At(_) => HintForm::At,
            HintTime::By(_) => HintForm::By,
            HintTime::Between(_) => HintForm::Between,
            HintTime::Around(_) => HintForm::Around,
        }
    }

    pub fn start(self) -> Timestamp {
        match self {
            HintTime::At(at) | HintTime::By(at) | HintTime::Around(at) => at,
            HintTime::Between(range) => range.from(),
        }
    }

    pub fn end(self) -> Timestamp {
        match self {
            HintTime::At(at) | HintTime::By(at) | HintTime::Around(at) => at,
            HintTime::Between(range) => range.until(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum HintTextError {
    #[error("expected 1 to {NOTE_MAX} characters without control or invisible characters")]
    Note,
    #[error("expected an http or https URL without spaces, at most {URL_MAX} characters")]
    Url,
    #[error("expected an IANA time zone name")]
    Zone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HintNote(String);

impl HintNote {
    pub fn parse(text: &str) -> Result<HintNote, HintTextError> {
        let trimmed = text.trim();
        if trimmed.is_empty()
            || trimmed.chars().count() > NOTE_MAX
            || trimmed
                .chars()
                .any(|c| c != ' ' && is_invisible_or_separator(c))
        {
            return Err(HintTextError::Note);
        }
        Ok(HintNote(trimmed.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HintUrl(String);

impl HintUrl {
    pub fn parse(text: &str) -> Result<HintUrl, HintTextError> {
        let trimmed = text.trim();
        let rest = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"))
            .ok_or(HintTextError::Url)?;
        if rest.is_empty()
            || trimmed.len() > URL_MAX
            || trimmed.chars().any(is_invisible_or_separator)
        {
            return Err(HintTextError::Url);
        }
        Ok(HintUrl(trimmed.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HintZone(String);

impl HintZone {
    pub fn parse(text: &str) -> Result<HintZone, HintTextError> {
        let valid = !text.is_empty()
            && text.len() <= ZONE_MAX
            && text.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'+' | b'-')
            });
        if !valid {
            return Err(HintTextError::Zone);
        }
        Ok(HintZone(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for HintNote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for HintUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for HintZone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowBaseline {
    used_bp: u16,
    pub resets_at: Option<Timestamp>,
}

impl WindowBaseline {
    pub fn new(used_bp: u16, resets_at: Option<Timestamp>) -> WindowBaseline {
        WindowBaseline {
            used_bp: used_bp.min(USED_BP_MAX),
            resets_at,
        }
    }

    pub fn used_bp(&self) -> u16 {
        self.used_bp
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HintBaseline {
    pub ready_resets: BTreeMap<Timestamp, u64>,
    pub windows: BTreeMap<String, WindowBaseline>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hint {
    pub provider: Provider,
    pub accounts: BTreeSet<Uuid>,
    pub time: HintTime,
    pub zone: Option<HintZone>,
    pub kind: HintKind,
    pub note: Option<HintNote>,
    pub url: Option<HintUrl>,
    pub created_at: Timestamp,
    pub observed: BTreeMap<Uuid, HintBaseline>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hints(BTreeMap<HintId, Hint>);

impl Hints {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, id: &HintId) -> Option<&Hint> {
        self.0.get(id)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&HintId, &Hint)> {
        self.0.iter()
    }

    pub(crate) fn add(&mut self, id: HintId, hint: Hint) -> Result<(), ConfigError> {
        match self.0.entry(id) {
            Entry::Occupied(taken) => Err(duplicate(KIND_HINT, taken.key())),
            Entry::Vacant(slot) => {
                slot.insert(hint);
                Ok(())
            }
        }
    }

    pub(crate) fn remove(&mut self, id: &HintId) -> Result<(), ConfigError> {
        self.0
            .remove(id)
            .map(|_removed| ())
            .ok_or_else(|| missing(KIND_HINT, id))
    }
}
