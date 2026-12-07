// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use uuid::Uuid;

use super::{LinkHints, LinkMatchKind, LinkedAccount};
use crate::accounts::{AccountRegistry, ConnectedAccount, UsageProvider};
use crate::dashboard::concealed_label;

pub(super) struct LinkIndex {
    accounts: Vec<IndexedAccount>,
    by_identity: BTreeMap<(UsageProviderKey, String), Option<usize>>,
    by_email: BTreeMap<(UsageProviderKey, String), Option<usize>>,
    unique_by_provider: BTreeMap<UsageProviderKey, Option<usize>>,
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
            UsageProvider::OpenAiPlatform => 11,
            UsageProvider::GoogleCloudBilling => 12,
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
            unique_by_provider: BTreeMap::new(),
        };
        let Some(registry) = registry else {
            return index;
        };
        let list = registry.list().unwrap_or_default();
        let identities = registry.identities().unwrap_or_default();

        for (
            pos,
            ConnectedAccount {
                id,
                provider,
                label,
                ..
            },
        ) in list.into_iter().enumerate()
        {
            let idx = index.accounts.len();
            let display_label = if conceal_names {
                concealed_label(pos)
            } else {
                label
            };
            index.accounts.push(IndexedAccount {
                id,
                provider,
                label: display_label,
            });
            let pkey = UsageProviderKey::of(provider);
            insert_unique(&mut index.unique_by_provider, pkey, idx);

            if let Some(identity) = identities.get(&id) {
                let trimmed = identity.trim();
                if trimmed.contains('@') {
                    insert_unique(
                        &mut index.by_email,
                        (pkey, trimmed.to_ascii_lowercase()),
                        idx,
                    );
                } else if !trimmed.is_empty() {
                    insert_unique(&mut index.by_identity, (pkey, trimmed.to_owned()), idx);
                }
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
        if let Some(Some(idx)) = self.unique_by_provider.get(&pkey) {
            return Some(self.to_linked(*idx, LinkMatchKind::UniqueProvider));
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

fn insert_unique<K: Ord>(map: &mut BTreeMap<K, Option<usize>>, key: K, idx: usize) {
    map.entry(key)
        .and_modify(|slot| *slot = None)
        .or_insert(Some(idx));
}
