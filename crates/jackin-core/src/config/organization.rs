// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::borrow::Borrow;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use thiserror::Error;

use uuid::Uuid;

use super::{ConfigError, KIND_ORGANIZATION, duplicate, missing};
use crate::display::is_invisible_or_separator;
use crate::ids::OrganizationName;

const EMAIL_MAX: usize = 320;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AccountEmail(String);

impl AccountEmail {
    pub fn parse(value: &str) -> Option<AccountEmail> {
        let trimmed = value.trim();
        if trimmed.is_empty()
            || trimmed.len() > EMAIL_MAX
            || trimmed.chars().any(is_invisible_or_separator)
        {
            return None;
        }
        let (user, domain) = trimmed.split_once('@')?;
        if user.is_empty() || domain.is_empty() || domain.contains('@') {
            return None;
        }
        Some(AccountEmail(trimmed.to_ascii_lowercase()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for AccountEmail {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AccountEmail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OrganizationMember {
    Email(AccountEmail),
    Account(Uuid),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("expected an account email or a usage account ID")]
pub struct MemberError;

impl OrganizationMember {
    pub fn parse(text: &str) -> Result<OrganizationMember, MemberError> {
        match Uuid::try_parse(text.trim()) {
            Ok(id) => Ok(OrganizationMember::Account(id)),
            Err(_) => AccountEmail::parse(text)
                .map(OrganizationMember::Email)
                .ok_or(MemberError),
        }
    }
}

impl FromStr for OrganizationMember {
    type Err = MemberError;

    fn from_str(text: &str) -> Result<OrganizationMember, MemberError> {
        OrganizationMember::parse(text)
    }
}

impl fmt::Display for OrganizationMember {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OrganizationMember::Email(email) => email.fmt(f),
            OrganizationMember::Account(id) => id.hyphenated().fmt(f),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Organizations(BTreeMap<OrganizationName, BTreeSet<OrganizationMember>>);

impl Organizations {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn names(&self) -> impl Iterator<Item = &OrganizationName> {
        self.0.keys()
    }

    pub fn contains(&self, name: &OrganizationName) -> bool {
        self.0.contains_key(name)
    }

    pub fn members(&self, name: &OrganizationName) -> Option<&BTreeSet<OrganizationMember>> {
        self.0.get(name)
    }

    pub fn holder(&self, member: &OrganizationMember) -> Option<&OrganizationName> {
        self.0
            .iter()
            .find(|(_, members)| members.contains(member))
            .map(|(name, _)| name)
    }

    pub fn owner_of(&self, id: Uuid, email: Option<&str>) -> Option<&OrganizationName> {
        self.holder(&OrganizationMember::Account(id)).or_else(|| {
            let email = email.and_then(AccountEmail::parse)?;
            self.holder(&OrganizationMember::Email(email))
        })
    }

    pub fn scope(&self, name: &OrganizationName) -> Option<OrganizationScope> {
        self.contains(name).then(|| OrganizationScope {
            name: name.clone(),
            organizations: self.clone(),
        })
    }

    pub(crate) fn insert(
        &mut self,
        name: OrganizationName,
        members: BTreeSet<OrganizationMember>,
    ) -> Result<(), ConfigError> {
        for member in &members {
            if let Some(holder) = self.holder(member) {
                return Err(ConfigError::InvalidValue {
                    key: format!("organizations.{holder}.accounts"),
                    message: format!("{member} also belongs to organization {name}"),
                });
            }
        }
        match self.0.entry(name) {
            Entry::Occupied(taken) => Err(duplicate(KIND_ORGANIZATION, taken.key())),
            Entry::Vacant(slot) => {
                slot.insert(members);
                Ok(())
            }
        }
    }

    pub(crate) fn add(&mut self, name: OrganizationName) -> Result<(), ConfigError> {
        self.insert(name, BTreeSet::new())
    }

    pub(crate) fn remove(&mut self, name: &OrganizationName) -> Result<(), ConfigError> {
        self.0
            .remove(name)
            .map(|_removed| ())
            .ok_or_else(|| missing(KIND_ORGANIZATION, name))
    }

    pub(crate) fn rename(
        &mut self,
        from: &OrganizationName,
        to: OrganizationName,
    ) -> Result<(), ConfigError> {
        if !self.0.contains_key(from) {
            return Err(missing(KIND_ORGANIZATION, from));
        }
        if self.0.contains_key(&to) {
            return Err(duplicate(KIND_ORGANIZATION, &to));
        }
        if let Some(members) = self.0.remove(from) {
            self.0.insert(to, members);
        }
        Ok(())
    }

    pub(crate) fn assign(
        &mut self,
        name: &OrganizationName,
        members: Vec<OrganizationMember>,
    ) -> Result<(), ConfigError> {
        if !self.0.contains_key(name) {
            return Err(missing(KIND_ORGANIZATION, name));
        }
        for (other, held) in &mut self.0 {
            if other != name {
                held.retain(|member| !members.contains(member));
            }
        }
        if let Some(held) = self.0.get_mut(name) {
            held.extend(members);
        }
        Ok(())
    }

    pub(crate) fn unassign(
        &mut self,
        name: &OrganizationName,
        members: &[OrganizationMember],
    ) -> Result<(), ConfigError> {
        let held = self
            .0
            .get_mut(name)
            .ok_or_else(|| missing(KIND_ORGANIZATION, name))?;
        held.retain(|member| !members.contains(member));
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrganizationScope {
    name: OrganizationName,
    organizations: Organizations,
}

impl OrganizationScope {
    pub fn name(&self) -> &OrganizationName {
        &self.name
    }

    pub fn admits(&self, id: Uuid, email: Option<&str>) -> bool {
        self.organizations.owner_of(id, email) == Some(&self.name)
    }
}
