// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use uuid::Uuid;

use super::{LinkHints, LinkMatchKind, LinkedAccount};
use crate::accounts::{AccountRegistry, UsageProvider};
use crate::dashboard::concealed_label;

pub(super) struct LinkIndex {
    accounts: Vec<IndexedAccount>,
    by_identity: BTreeMap<(UsageProviderKey, String), Option<usize>>,
    by_email: BTreeMap<(UsageProviderKey, String), Option<usize>>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct UsageProviderKey(u8);

impl UsageProviderKey {
    fn of(provider: UsageProvider) -> Self {
        Self(match provider {
            UsageProvider::Claude => 0,
            UsageProvider::ChatGpt => 1,
            UsageProvider::Muse => 2,
            UsageProvider::Grok => 3,
            UsageProvider::Kimi => 4,
            UsageProvider::Zai => 5,
            UsageProvider::MiniMax => 6,
            UsageProvider::Mimo => 7,
            UsageProvider::Antigravity => 8,
            UsageProvider::OpenCode => 9,
            UsageProvider::OpenRouter => 10,
            UsageProvider::AnthropicPlatform => 11,
            UsageProvider::OpenAiPlatform => 12,
            UsageProvider::GoogleCloudBilling => 13,
            UsageProvider::Boundless => 14,
        })
    }
}

struct IndexedAccount {
    id: Uuid,
    provider: UsageProvider,
    label: String,
}

impl LinkIndex {
    pub(super) fn build(registry: Option<&AccountRegistry>, conceal_names: bool) -> Self {
        let mut index = Self {
            accounts: Vec::new(),
            by_identity: BTreeMap::new(),
            by_email: BTreeMap::new(),
        };
        let Some(registry) = registry else {
            return index;
        };
        let list = registry.list().unwrap_or_default();
        let identities = registry.identities().unwrap_or_default();

        for (pos, account) in list.into_iter().enumerate() {
            let id = account.id;
            let provider = account.provider;
            let email = account.email.clone();
            let raw_label = account.label.trim().to_owned();
            let display_label = if conceal_names {
                concealed_label(pos)
            } else {
                account.display_name()
            };
            let idx = index.accounts.len();
            index.accounts.push(IndexedAccount {
                id,
                provider,
                label: display_label,
            });
            let pkey = UsageProviderKey::of(provider);
            if let Some(email) = email {
                insert_unique(&mut index.by_email, (pkey, email.as_str().to_owned()), idx);
            } else if raw_label.contains('@') {
                insert_unique(
                    &mut index.by_email,
                    (pkey, raw_label.to_ascii_lowercase()),
                    idx,
                );
            }

            if let Some(identity) = identities.get(&id) {
                index_identity(&mut index, provider, pkey, identity, idx);
            }
        }
        index
    }

    pub(super) fn resolve(
        &self,
        hints: &LinkHints,
        inferred_provider: Option<UsageProvider>,
    ) -> Option<LinkedAccount> {
        let provider = inferred_provider?;
        let pkey = UsageProviderKey::of(provider);

        if let Some(account_id) = hints.account_id.as_deref()
            && let Some(Some(idx)) = self.by_identity.get(&(pkey, account_id.trim().to_owned()))
        {
            return Some(self.to_linked(*idx, LinkMatchKind::AccountId));
        }
        if let Some(org_id) = hints.org_id.as_deref()
            && let Some(Some(idx)) = self.by_identity.get(&(pkey, org_id.trim().to_owned()))
        {
            return Some(self.to_linked(*idx, LinkMatchKind::OrgId));
        }
        if let Some(email) = hints.email.as_deref()
            && let Some(Some(idx)) = self
                .by_email
                .get(&(pkey, email.trim().to_ascii_lowercase()))
        {
            return Some(self.to_linked(*idx, LinkMatchKind::Email));
        }
        if let Some(fp) = hints.key_fingerprint.as_deref()
            && let Some(Some(idx)) = self.by_identity.get(&(pkey, fp.trim().to_owned()))
        {
            return Some(self.to_linked(*idx, LinkMatchKind::ApiKey));
        }
        None
    }

    fn to_linked(&self, idx: usize, match_kind: LinkMatchKind) -> LinkedAccount {
        let acct = &self.accounts[idx];
        LinkedAccount {
            account_id: acct.id,
            provider: acct.provider,
            label: acct.label.clone(),
            match_kind,
        }
    }
}

fn index_identity(
    index: &mut LinkIndex,
    provider: UsageProvider,
    pkey: UsageProviderKey,
    raw_identity: &str,
    idx: usize,
) {
    let trimmed = raw_identity.trim();
    if trimmed.is_empty() {
        return;
    }
    if trimmed.contains('@') && !trimmed.contains('/') && !trimmed.contains(':') {
        insert_unique(
            &mut index.by_email,
            (pkey, trimmed.to_ascii_lowercase()),
            idx,
        );
    } else {
        insert_unique(&mut index.by_identity, (pkey, trimmed.to_owned()), idx);
    }
    index_provider_identity(index, provider, pkey, trimmed, idx);
}

fn index_provider_identity(
    index: &mut LinkIndex,
    provider: UsageProvider,
    pkey: UsageProviderKey,
    identity: &str,
    idx: usize,
) {
    match provider {
        UsageProvider::Claude => {
            if let Some((account_uuid, org_uuid)) = identity.split_once('/') {
                if !account_uuid.is_empty() {
                    insert_unique(&mut index.by_identity, (pkey, account_uuid.to_owned()), idx);
                }
                if !org_uuid.is_empty() {
                    insert_unique(&mut index.by_identity, (pkey, org_uuid.to_owned()), idx);
                }
            }
        }
        UsageProvider::ChatGpt => {
            if let Some((account_id, email)) = identity.split_once('/') {
                if !account_id.is_empty() {
                    insert_unique(&mut index.by_identity, (pkey, account_id.to_owned()), idx);
                }
                if email.contains('@') {
                    insert_unique(&mut index.by_email, (pkey, email.to_ascii_lowercase()), idx);
                }
            }
        }
        UsageProvider::Muse => {
            if let Some(email) = identity.strip_prefix("muse:")
                && email.contains('@')
            {
                insert_unique(&mut index.by_email, (pkey, email.to_ascii_lowercase()), idx);
            }
        }
        UsageProvider::OpenCode => {
            if let Some(rest) = identity.strip_prefix("opencode:")
                && let Some((uid, org)) = rest.split_once(':')
            {
                if !uid.is_empty() {
                    insert_unique(&mut index.by_identity, (pkey, uid.to_owned()), idx);
                }
                if !org.is_empty() {
                    insert_unique(&mut index.by_identity, (pkey, org.to_owned()), idx);
                }
            }
        }
        UsageProvider::Kimi => {
            if let Some(uid) = identity
                .strip_prefix("global/")
                .or_else(|| identity.strip_prefix("cn/"))
                && !uid.is_empty()
            {
                insert_unique(&mut index.by_identity, (pkey, uid.to_owned()), idx);
            }
        }
        _ => {}
    }
}

fn insert_unique<K: Ord>(map: &mut BTreeMap<K, Option<usize>>, key: K, idx: usize) {
    map.entry(key)
        .and_modify(|slot| {
            if *slot != Some(idx) {
                *slot = None;
            }
        })
        .or_insert(Some(idx));
}
