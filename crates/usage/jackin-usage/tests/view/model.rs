// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use jackin_core::{SecretBytes, Timestamp};
use jackin_testkit::{SeedRow, seed_usage_rows};
use jackin_usage::accounts::{
    AccountPreferences, AccountRegistry, CandidateIdentity, ConnectionError, CredentialVault,
    DATABASE_PATH, FailureKind, UsageProvider,
};
use jackin_usage::dashboard::DashboardSettings;
use jackin_usage::presentation;
use jackin_usage::view::card;
use jackin_usage::view::{
    AccountQuota, Attention, Currency, Fact, Note, OfferState, ResetStatus, Role, TodayTokens,
    Unit, UsageView, Used, ViewFilter, build,
};
use jackin_usage::{AcquisitionMode, FreshnessState, LastOutcome};
use serde_json::json;
use uuid::Uuid;

use super::{NOW, Result, Seeded};

#[derive(Debug)]
struct Vault;

impl CredentialVault for Vault {
    fn store(&self, _: Uuid, _: &SecretBytes) -> std::result::Result<(), ConnectionError> {
        Ok(())
    }
    fn load(&self, _: Uuid) -> std::result::Result<SecretBytes, ConnectionError> {
        Err(ConnectionError::MissingCredential)
    }
    fn delete(&self, _: Uuid) -> std::result::Result<(), ConnectionError> {
        Ok(())
    }
}

fn find(view: &UsageView, id: Uuid) -> Result<&AccountQuota> {
    view.account(id)
        .map(|(_, account)| account)
        .ok_or_else(|| "the account is missing from the view".into())
}

fn names(meters: &[jackin_usage::view::Meter]) -> Vec<&str> {
    meters.iter().map(|meter| meter.name.as_str()).collect()
}

#[test]
fn main_limit_is_the_binding_overall_window_or_the_scoped_fallback() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    let expected = [
        ("claude", "work@example.com", 0, "Weekly", false),
        ("claude", "work2@example.com", 0, "Weekly", false),
        ("codex", "work@example.com", 0, "Weekly", false),
        ("muse", "work@example.com", 0, "Weekly", false),
        ("opencode", "work@example.com", 0, "Monthly", false),
        ("zai", "Z.ai Account", 0, "Weekly", false),
        ("antigravity", "personal@example.com", 0, "Weekly", false),
        ("antigravity", "personal@example.com", 1, "Weekly", false),
        ("mimo", "MiMo Token Plan", 0, "Token Plan", false),
        (
            "openrouter",
            "OpenRouter Account",
            0,
            "Free requests",
            false,
        ),
        ("minimax", "MiniMax Token Plan", 0, "General weekly", false),
        ("kimi", "Kimi Code", 0, "Weekly", false),
        ("grok", "Grok Account", 0, "Weekly", true),
    ];
    for (provider, label, nth, name, rolled) in expected {
        let account = find(&view, seeded.id_of(provider, label, nth)?)?;
        let main = account
            .meter_trees
            .first()
            .map(|tree| &tree.root)
            .ok_or_else(|| format!("{provider} {label} has no main limit"))?;
        assert_eq!(
            (main.name.as_str(), main.rolled_over),
            (name, rolled),
            "{provider} {label} #{nth}"
        );
    }
    Ok(())
}

#[test]
fn secondary_meters_sort_by_role_then_window_then_name() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    let secondary = |provider: &str, label: &str, nth: usize| -> Result<Vec<String>> {
        let account = find(&view, seeded.id_of(provider, label, nth)?)?;
        Ok(names(
            account
                .meter_trees
                .first()
                .map_or_default(|tree| tree.children.as_slice()),
        )
        .into_iter()
        .map(str::to_owned)
        .collect())
    };
    assert_eq!(
        secondary("claude", "work2@example.com", 0)?,
        ["Fable weekly", "Extra usage"]
    );
    assert_eq!(
        secondary("opencode", "work@example.com", 0)?,
        ["Session", "Weekly"]
    );
    assert_eq!(
        secondary("antigravity", "personal@example.com", 1)?,
        ["Session"]
    );
    assert_eq!(
        secondary("zai", "Z.ai Account", 0)?,
        ["Session", "Web searches"]
    );
    let work2 = find(&view, seeded.id_of("claude", "work2@example.com", 0)?)?;
    assert_eq!(
        work2.meter_trees[0]
            .children
            .iter()
            .map(|meter| meter.role)
            .collect::<Vec<_>>(),
        [Role::Scoped, Role::Addon]
    );
    Ok(())
}

#[test]
fn a_window_that_reset_after_the_fetch_is_rolled_over() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    let rolled: Vec<(&str, &str)> = view
        .accounts()
        .flat_map(|(group, account)| {
            account
                .meters()
                .filter(|meter| meter.rolled_over)
                .map(move |meter| (group.name, meter.name.as_str()))
        })
        .collect();
    assert_eq!(rolled.len(), 9);
    let accounts_with_rollover = view
        .accounts()
        .filter(|(_, account)| account.meters().any(|meter| meter.rolled_over))
        .count();
    assert_eq!(accounts_with_rollover, 7);
    assert!(rolled.contains(&("Muse", "Session")));
    assert!(rolled.contains(&("Grok", "Weekly")));

    let muse = seeded.id_of("muse", "work@example.com", 0)?;
    let reset = Timestamp(1_795_493_430);
    let before = seeded.view(&ViewFilter::default(), Timestamp(reset.0 - 1))?;
    let at = seeded.view(&ViewFilter::default(), reset)?;
    let session = |view: &UsageView| -> Result<bool> {
        let account = find(view, muse)?;
        Ok(account
            .meters()
            .find(|meter| meter.name == "Session")
            .ok_or("no session meter")?
            .rolled_over)
    };
    assert!(!session(&before)?);
    assert!(session(&at)?);
    Ok(())
}

#[test]
fn provider_quirks_normalize_to_used_fractions_and_amounts() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = seeded.view(&ViewFilter::default(), NOW)?;

    let antigravity = find(
        &view,
        seeded.id_of("antigravity", "personal@example.com", 0)?,
    )?;
    let weekly = antigravity
        .meter_trees
        .get(1)
        .map(|tree| &tree.root)
        .ok_or("no claude pool")?;
    assert!((weekly.fraction().get() - (1.0 - 0.002_806_64)).abs() < 1e-9);
    assert_eq!(weekly.window_secs, Some(604_800));

    let minimax = find(&view, seeded.id_of("minimax", "MiniMax Token Plan", 0)?)?;
    let general = minimax
        .meter_trees
        .first()
        .map(|tree| &tree.root)
        .ok_or("no main")?;
    assert!(matches!(general.used, Used::Fraction(_)));
    assert!((general.fraction().get() - 0.34).abs() < 1e-9);
    assert_eq!(general.window_secs, Some(604_800));
    assert_eq!(
        minimax.meter_trees[0]
            .children
            .iter()
            .map(|m| m.name.as_str())
            .collect::<Vec<_>>(),
        ["General 5h"]
    );
    assert_eq!(minimax.meter_trees[0].children[0].window_secs, Some(18_000));

    let mimo = find(&view, seeded.id_of("mimo", "MiMo Token Plan", 0)?)?;
    let plan = mimo
        .meter_trees
        .first()
        .map(|tree| &tree.root)
        .ok_or("no main")?;
    match &plan.used {
        Used::Amount { used, limit, unit } => {
            assert!((used - 31_525_748_922.0).abs() < 0.5);
            assert!((limit.get() - 82_000_000_000.0).abs() < 0.5);
            assert_eq!(*unit, Unit::Credits);
        }
        Used::Fraction(_) => return Err("MiMo must keep its credit amounts".into()),
    }

    let claude = find(&view, seeded.id_of("claude", "work2@example.com", 0)?)?;
    let extra = claude
        .meters()
        .find(|meter| meter.name == "Extra usage")
        .ok_or("no extra usage")?;
    let sgd = Currency::new("sgd").ok_or("currency")?;
    assert!(matches!(
        &extra.used,
        Used::Amount { limit, unit, .. } if *unit == Unit::Money(sgd) && (limit.get() - 20.0).abs() < 1e-9
    ));
    assert_eq!(extra.resets_at, None);
    Ok(())
}

#[test]
fn readings_distinguish_fresh_stale_failed_and_report_the_retry() -> Result<()> {
    let seeded = Seeded::new()?;
    let early = seeded.view(&ViewFilter::default(), Timestamp(1_795_484_400))?;
    let kinds: Vec<&str> = early
        .accounts()
        .map(|(_, account)| {
            if matches!(account.outcome, LastOutcome::Failed { .. }) {
                "failed"
            } else {
                match account.freshness {
                    FreshnessState::Fresh { .. } => "fresh",
                    FreshnessState::Stale { .. } | FreshnessState::PastReset { .. } => "stale",
                    FreshnessState::NeverRead => "waiting",
                }
            }
        })
        .collect();
    assert_eq!(kinds.iter().filter(|kind| **kind == "fresh").count(), 12);
    assert_eq!(kinds.iter().filter(|kind| **kind == "stale").count(), 1);
    assert_eq!(kinds.iter().filter(|kind| **kind == "failed").count(), 1);

    let view = seeded.view(&ViewFilter::default(), NOW)?;
    let failed = find(
        &view,
        seeded.id_of("antigravity", "personal@example.com", 1)?,
    )?;
    assert_eq!(failed.fetched_at(), Some(Timestamp(1_795_428_364)));
    assert_eq!(
        failed.outcome,
        LastOutcome::Failed {
            kind: FailureKind::Service,
            message: "HTTP 403 SERVICE_DISABLED".to_owned(),
            retry_at: Some(1_795_447_730),
            failed_at: Some(1_795_447_430),
        }
    );
    assert_eq!(view.stale_ages().len(), 14);
    Ok(())
}

#[test]
fn attention_lists_failures_near_limits_and_duplicates_and_folds_repeats() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    let first = seeded.id_of("antigravity", "personal@example.com", 0)?;
    let second = seeded.id_of("antigravity", "personal@example.com", 1)?;
    let muse = seeded.id_of("muse", "work@example.com", 0)?;
    assert_eq!(
        view.attention,
        [
            Attention::Failing { account: second },
            Attention::NearLimit {
                accounts: vec![muse],
                meter: "Weekly".to_owned()
            },
            Attention::NearLimit {
                accounts: vec![first, second],
                meter: "Claude Weekly".to_owned()
            },
            Attention::Duplicate {
                accounts: vec![first, second],
                remove: second
            },
        ]
    );
    assert_eq!(find(&view, first)?.duplicates, [second]);
    assert_eq!(find(&view, second)?.duplicates, [first]);

    let only_first = seeded.view(
        &ViewFilter {
            provider: None,
            account: Some(first),
            ..ViewFilter::default()
        },
        NOW,
    )?;
    assert_eq!(
        only_first.attention,
        [Attention::NearLimit {
            accounts: vec![first],
            meter: "Claude Weekly".to_owned()
        }]
    );
    assert!(find(&only_first, first)?.duplicates.is_empty());
    Ok(())
}

#[test]
fn near_limit_coalesces_only_within_duplicate_clusters() -> Result<()> {
    use std::collections::BTreeMap;

    use jackin_usage::accounts::{
        AccountPreferences, ConnectedAccount, Email, EmailSource, SnapshotBundle,
    };
    use jackin_usage::view::build_from_bundle;

    let zai_a = Uuid::from_u128(0x1001);
    let zai_b = Uuid::from_u128(0x1002);
    let claude_a = Uuid::from_u128(0x2001);
    let claude_b = Uuid::from_u128(0x2002);
    let dup_a = Uuid::from_u128(0x3001);
    let dup_b = Uuid::from_u128(0x3002);

    let alice_email = Email::parse("alice@example.com").ok_or("alice email")?;
    let dup_email = Email::parse("dup@example.com").ok_or("dup email")?;

    let mut identities = BTreeMap::new();
    identities.insert(zai_a, "key-zai-a".to_owned());
    identities.insert(zai_b, "key-zai-b".to_owned());
    identities.insert(claude_a, "org-111".to_owned());
    identities.insert(claude_b, "org-222".to_owned());
    identities.insert(dup_a, "org-dup".to_owned());
    identities.insert(dup_b, "org-dup".to_owned());

    let near_snap = |meter_key: &str| {
        serde_json::json!({
            "resources": {
                meter_key: {
                    "kind": "consumption",
                    "unit": "percent",
                    "used": 98.0,
                    "limit": 100.0,
                    "resets_at": NOW.0 + 3600,
                }
            }
        })
    };
    let row = |id, provider, email: Option<&Email>, label: &str, position, meter_key: &str| {
        (
            (
                ConnectedAccount {
                    id,
                    provider,
                    email: email.cloned(),
                    email_source: email.map(|_| EmailSource::Provider),
                    label: label.to_owned(),
                    position,
                    preferences: AccountPreferences::default(),
                    acquisition: AcquisitionMode::PolledApi,
                },
                Some(NOW.0 - 60),
                Some(near_snap(meter_key)),
            ),
            None,
        )
    };

    let bundle = SnapshotBundle {
        identities,
        entries: vec![
            row(zai_a, UsageProvider::Zai, None, "", 0, "session"),
            row(zai_b, UsageProvider::Zai, None, "", 1, "session"),
            row(
                claude_a,
                UsageProvider::Claude,
                Some(&alice_email),
                "Org A",
                2,
                "weekly",
            ),
            row(
                claude_b,
                UsageProvider::Claude,
                Some(&alice_email),
                "Org B",
                3,
                "weekly",
            ),
            row(
                dup_a,
                UsageProvider::Claude,
                Some(&dup_email),
                "",
                4,
                "weekly",
            ),
            row(
                dup_b,
                UsageProvider::Claude,
                Some(&dup_email),
                "",
                5,
                "weekly",
            ),
        ],
        ..SnapshotBundle::default()
    };

    let view = build_from_bundle(&bundle, &ViewFilter::default(), NOW, super::OFFSET);
    let near_limits: Vec<&[Uuid]> = view
        .attention
        .iter()
        .filter_map(|item| match item {
            Attention::NearLimit { accounts, .. } => Some(accounts.as_slice()),
            _ => None,
        })
        .collect();
    assert_eq!(
        near_limits,
        vec![
            &[claude_a][..],
            &[claude_b][..],
            &[dup_a, dup_b][..],
            &[zai_a][..],
            &[zai_b][..],
        ]
    );
    let zai_notices: Vec<String> = presentation::attention_notices(&view)
        .into_iter()
        .filter(|n| n.starts_with("NEAR LIMIT · Z.AI"))
        .collect();
    assert_eq!(zai_notices.len(), 2, "{zai_notices:?}");
    assert!(zai_notices[0].contains(&format!("#{}", jackin_usage::view::short_id(zai_a))));
    assert!(zai_notices[1].contains(&format!("#{}", jackin_usage::view::short_id(zai_b))));
    Ok(())
}

#[test]
fn past_unverified_deadline_uses_passed_text_and_shows_next_expiry() -> Result<()> {
    use jackin_usage::view::{Ctx, Report, accounts_lines, balance_rows, render, report, text};

    let deadline = NOW.0 - 3_600;
    let next = NOW.0 + 2 * 86_400;
    let (view, id) = crafted_view(
        UsageProvider::Claude,
        json!({"resources": {
            "prepaidCredits": {
                "kind": "balance",
                "label": "Prepaid credits",
                "unit": "usd",
                "exponent": 2,
                "available": 1000,
                "amount_at_risk_verified": false,
                "expires_at": deadline,
                "known_dates": [deadline, next]
            }
        }}),
        &[],
    )?;
    let amount = text::amount(10.0, Unit::Money(Currency::USD));
    let deadline_date = text::date(Timestamp(deadline), NOW, 0);
    let next_date = text::date(Timestamp(next), NOW, 0);
    let phrase = format!("deadline {deadline_date} (passed, check balance) · next {next_date}");
    let (_, account) = view.account(id).ok_or("missing account")?;
    assert!(account.notes.iter().any(|note| matches!(
        note,
        Note::Balance {
            key,
            amount_at_risk_verified: false,
            expires_at: Some(at),
            next_expires_at: Some(following),
            ..
        } if key == "prepaidCredits" && at.0 == deadline && following.0 == next
    )));
    let rows = balance_rows(&view);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].expires_at, Some(Timestamp(deadline)));
    assert_eq!(rows[0].next_expires_at, Some(Timestamp(next)));
    assert!(
        rows[0].date_text.contains(&format!("next {next_date}")),
        "{}",
        rows[0].date_text
    );
    let rendered = render::plain(&report(&view, &Ctx::new(120), Report::Usage));
    assert!(rendered.contains(&phrase), "{rendered}");
    let details = render::plain(&report(&view, &Ctx::new(120), Report::Details));
    assert!(details.contains(&phrase), "{details}");
    let notices = presentation::attention_notices(&view);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains(&phrase), "{notices:?}");
    let attention = presentation::attention_rows(&view);
    assert_eq!(attention.len(), 1);
    let detail = format!("Prepaid credits {amount} · amount at risk not verified · {phrase}");
    let full_phrase = format!(
        "deadline {} (passed, check balance) · next {}",
        text::full_date(Timestamp(deadline), NOW, 0, true),
        text::full_date(Timestamp(next), NOW, 0, true)
    );
    let exact_line = format!("exact {amount} · {full_phrase}");
    assert!(details.contains(&exact_line), "{details}");
    assert!(
        !details.contains(&format!("exact {amount} · expires")),
        "{details}"
    );
    assert_eq!(
        attention[0].reading.value,
        format!("{amount} · amount at risk not verified · {phrase}")
    );
    assert_eq!(attention[0].reading.exact, detail);
    assert_eq!(
        attention[0].reading.details,
        vec![
            detail,
            format!("Prepaid credits · {amount} · amount at risk not verified"),
            full_phrase,
        ]
    );

    let (inline_view, _) = crafted_view(
        UsageProvider::Claude,
        json!({"resources": {
            "session": {
                "kind": "consumption",
                "unit": "percent",
                "used": 10,
                "limit": 100,
                "window_seconds": 18000
            },
            "credits": {
                "kind": "balance",
                "label": "Credits",
                "unit": "usd",
                "exponent": 2,
                "available": 1000,
                "amount_at_risk_verified": false,
                "expires_at": deadline,
                "next_expires_at": next
            }
        }}),
        &[],
    )?;
    let accounts = render::plain(&accounts_lines(&inline_view, &Ctx::new(120)));
    assert!(
        accounts.contains(&format!("next {next_date}")),
        "{accounts}"
    );
    Ok(())
}

#[test]
fn a_positive_balance_expiring_within_fourteen_days_needs_attention() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let soon = NOW.0 + 7 * 24 * 3600;
    let far = NOW.0 + 30 * 24 * 3600;
    let rows: Vec<SeedRow<'_>> = [
        ("soon", 500, soon),
        ("far", 500, far),
        ("empty", 0, soon),
    ]
    .into_iter()
    .map(|(label, available, expires)| SeedRow {
        provider: UsageProvider::Claude,
        label,
        identity: None,
        fetched_at: NOW.0 - 60,
        snapshot: json!({"resources":{"prepaidCredits":{"kind":"balance","label":"Prepaid credits","unit":"usd","exponent":2,"available":available,"expires_at":expires}}}),
        failure: None,
    })
    .collect();
    let seeded = seed_usage_rows(&dir.path().join(DATABASE_PATH), rows)?;
    let registry = AccountRegistry::open_read_only_with_vault(
        &dir.path().join(DATABASE_PATH),
        jackin_testkit::MemoryVault::shared(),
    )?
    .ok_or("the usage registry is missing")?;
    let view = build(&registry, &ViewFilter::default(), NOW, 0)?;
    let soon_account = find(&view, seeded[0].id)?;
    assert!(matches!(
        &soon_account.notes[0],
        Note::Balance { amount, expires_at: Some(at), .. } if (amount - 5.0).abs() < 1e-9 && at.0 == soon
    ));
    assert_eq!(
        view.attention,
        [Attention::ExpiringBalance {
            account: seeded[0].id,
            key: "prepaidCredits".to_owned()
        }]
    );
    assert!(
        presentation::attention_notices(&view)
            .iter()
            .any(|notice| notice.contains("EXPIRING") && notice.contains("expires"))
    );
    Ok(())
}

fn offer_snapshot(state: &str, expires_at: Option<i64>) -> serde_json::Value {
    let mut offer = json!({
        "kind": "offer",
        "label": "Welcome credit",
        "state": state,
        "value": 20000,
        "unit": "usd",
        "exponent": 2,
        "detail": "New account credit",
    });
    offer["expires_at"] = expires_at.map_or(serde_json::Value::Null, |at| json!(at));
    json!({"plan": "Pro", "resources": {"creditOffer": offer}})
}

type OfferParts = (OfferState, Option<f64>, Option<Unit>, Option<Timestamp>);

fn offer_of(account: &AccountQuota) -> Option<OfferParts> {
    account.notes.iter().find_map(|note| match note {
        Note::Offer {
            state,
            amount,
            unit,
            expires_at,
            ..
        } => Some((*state, *amount, *unit, *expires_at)),
        _ => None,
    })
}

#[test]
fn eligible_offer_yields_note_and_claimable_attention() -> Result<()> {
    let expires = NOW.0 + 30 * 24 * 3600;
    let (view, id) = crafted_view(
        UsageProvider::Claude,
        offer_snapshot("eligible", Some(expires)),
        &[],
    )?;
    let account = find(&view, id)?;
    assert_eq!(
        offer_of(account),
        Some((
            OfferState::Eligible,
            Some(200.0),
            Some(Unit::Money(Currency::USD)),
            Some(Timestamp(expires))
        ))
    );
    assert_eq!(
        view.attention,
        [Attention::Claimable {
            accounts: vec![id],
            meter: "creditOffer".to_owned()
        }]
    );
    assert!(presentation::attention_notices(&view).iter().any(|notice| {
        notice.contains("CLAIMABLE")
            && notice.contains("Welcome credit · New account credit · 200 USD · expires ")
    }));
    let (name, parts) = card::note_parts(&account.notes[0], &view);
    assert_eq!(name, "Welcome credit");
    assert!(parts.iter().any(|part| part.contains("expires")));
    Ok(())
}

#[test]
fn claimable_attention_is_per_account_not_per_shared_label() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let expires = NOW.0 + 30 * 24 * 3600;
    let snapshot = offer_snapshot("eligible", Some(expires));
    let rows = vec![
        SeedRow {
            provider: UsageProvider::Claude,
            label: "shared",
            identity: None,
            fetched_at: NOW.0 - 60,
            snapshot: snapshot.clone(),
            failure: None,
        },
        SeedRow {
            provider: UsageProvider::Claude,
            label: "shared",
            identity: None,
            fetched_at: NOW.0 - 60,
            snapshot,
            failure: None,
        },
    ];
    let seeded = seed_usage_rows(&dir.path().join(DATABASE_PATH), rows)?;
    assert_ne!(seeded[0].id, seeded[1].id);
    let registry = AccountRegistry::open_read_only_with_vault(
        &dir.path().join(DATABASE_PATH),
        jackin_testkit::MemoryVault::shared(),
    )?
    .ok_or("the usage registry is missing")?;
    let view = build(&registry, &ViewFilter::default(), NOW, 0)?;
    assert_eq!(
        view.attention,
        [
            Attention::Claimable {
                accounts: vec![seeded[0].id],
                meter: "creditOffer".to_owned()
            },
            Attention::Claimable {
                accounts: vec![seeded[1].id],
                meter: "creditOffer".to_owned()
            }
        ]
    );
    Ok(())
}

#[test]
fn claimed_and_enrolled_offers_show_note_without_attention() -> Result<()> {
    for (state, expected) in [
        ("claimed", OfferState::Claimed),
        ("enrolled", OfferState::Enrolled),
    ] {
        let (view, id) = crafted_view(
            UsageProvider::Claude,
            offer_snapshot(state, Some(NOW.0 + 3600)),
            &[],
        )?;
        let account = find(&view, id)?;
        assert_eq!(offer_of(account).map(|offer| offer.0), Some(expected));
        assert!(
            !view
                .attention
                .iter()
                .any(|item| matches!(item, Attention::Claimable { .. })),
            "{state}"
        );
    }
    Ok(())
}

#[test]
fn expired_eligible_offer_and_hidden_offer_yield_no_attention() -> Result<()> {
    let (view, id) = crafted_view(
        UsageProvider::Claude,
        offer_snapshot("eligible", Some(NOW.0 - 1)),
        &[],
    )?;
    assert!(offer_of(find(&view, id)?).is_some());
    assert!(
        !view
            .attention
            .iter()
            .any(|item| matches!(item, Attention::Claimable { .. }))
    );

    let (view, id) = crafted_view(
        UsageProvider::Claude,
        offer_snapshot("eligible", Some(NOW.0 + 3600)),
        &["creditOffer"],
    )?;
    assert!(offer_of(find(&view, id)?).is_none());
    assert!(view.attention.is_empty());
    Ok(())
}

#[test]
fn ordinary_balance_is_unaffected_by_an_offer() -> Result<()> {
    let mut snapshot = offer_snapshot("eligible", None);
    snapshot["resources"]["prepaidCredits"] = json!({
        "kind": "balance", "label": "Prepaid credits", "unit": "usd", "exponent": 2,
        "available": 500, "expires_at": NOW.0 + 30 * 24 * 3600
    });
    let (view, id) = crafted_view(UsageProvider::Claude, snapshot, &[])?;
    let account = find(&view, id)?;
    assert!(account.notes.iter().any(|note| matches!(
        note,
        Note::Balance { amount, .. } if (*amount - 5.0).abs() < 1e-9
    )));
    assert!(offer_of(account).is_some());
    assert_eq!(
        view.attention,
        [Attention::Claimable {
            accounts: vec![id],
            meter: "creditOffer".to_owned()
        }]
    );
    Ok(())
}

#[test]
fn accounts_sharing_a_label_with_different_identities_are_not_duplicates() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let snapshot = json!({"plan": "Google AI Ultra", "resources": {}});
    let rows = ["first", "second"]
        .map(|_| SeedRow {
            provider: UsageProvider::Antigravity,
            label: "shared",
            identity: None,
            fetched_at: NOW.0 - 60,
            snapshot: snapshot.clone(),
            failure: None,
        })
        .into();
    let seeded = seed_usage_rows(&dir.path().join(DATABASE_PATH), rows)?;
    let registry = AccountRegistry::open_read_only_with_vault(
        &dir.path().join(DATABASE_PATH),
        jackin_testkit::MemoryVault::shared(),
    )?
    .ok_or("the usage registry is missing")?;
    let view = build(&registry, &ViewFilter::default(), NOW, 0)?;
    for account in &seeded {
        assert!(find(&view, account.id)?.duplicates.is_empty());
    }
    assert!(
        !view
            .attention
            .iter()
            .any(|item| matches!(item, Attention::Duplicate { .. }))
    );
    Ok(())
}

#[test]
fn accounts_with_one_identity_are_duplicates_whatever_their_labels_or_case() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(DATABASE_PATH);
    let mut registry = AccountRegistry::with_vault(&path, Arc::new(Vault))?;
    let secret = SecretBytes::new(vec![1]);
    let first = registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Antigravity,
        None,
        "Work",
        &CandidateIdentity::OAuth(Some("Me@Example.com".to_owned())),
        &secret,
    )?;
    let second = registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Antigravity,
        None,
        "Home",
        &CandidateIdentity::OAuth(Some("me@example.com".to_owned())),
        &secret,
    )?;
    let other = registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Antigravity,
        None,
        "Work",
        &CandidateIdentity::OAuth(Some("other@example.com".to_owned())),
        &secret,
    )?;
    drop(registry);
    let registry =
        AccountRegistry::open_read_only_with_vault(&path, jackin_testkit::MemoryVault::shared())?
            .ok_or("the usage registry is missing")?;
    let view = build(&registry, &ViewFilter::default(), NOW, 0)?;
    assert_eq!(find(&view, first)?.duplicates, [second]);
    assert_eq!(find(&view, second)?.duplicates, [first]);
    assert!(find(&view, other)?.duplicates.is_empty());
    Ok(())
}

fn windows(entries: &[(&str, f64, Option<i64>, i64)]) -> serde_json::Value {
    let resources: serde_json::Map<String, serde_json::Value> = entries
        .iter()
        .map(|(key, used, resets_at, window)| {
            let mut resource = json!({
                "kind": "consumption", "unit": "percent", "limit": 100.0,
                "used": used, "window_seconds": window,
            });
            if let Some(at) = resets_at {
                resource["resets_at"] = json!(at);
            }
            ((*key).to_owned(), resource)
        })
        .collect();
    json!({"plan": "Crafted", "resources": resources})
}

type Chosen = (Option<(String, bool)>, Vec<String>);

fn main_of(seeded: &Seeded, body: &serde_json::Value) -> Result<Chosen> {
    let id = seeded.id_of("claude", "work@example.com", 0)?;
    let registry =
        AccountRegistry::with_vault(&seeded.dir.path().join(DATABASE_PATH), Arc::new(Vault))?;
    let version = registry.version(id)?;
    registry.put_snapshot(id, version, NOW.0 - 100, body)?;
    drop(registry);
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    let account = find(&view, id)?;
    Ok((
        account
            .meter_trees
            .first()
            .map(|tree| (tree.root.name.clone(), tree.root.rolled_over)),
        account.meter_trees.first().map_or_default(|tree| {
            tree.children
                .iter()
                .map(|meter| meter.name.clone())
                .collect()
        }),
    ))
}

#[test]
fn main_limit_rules_hold_for_crafted_readings() -> Result<()> {
    let seeded = Seeded::new()?;
    let (live, week, five) = (NOW.0 + 3_600, 604_800, 18_000);
    let rolled = NOW.0 - 50;

    let (main, rest) = main_of(
        &seeded,
        &windows(&[
            ("weekly", 2.0, Some(live), week),
            ("fable", 50.0, Some(live), week),
        ]),
    )?;
    assert_eq!(main, Some(("Weekly".to_owned(), false)));
    assert_eq!(rest, ["Fable weekly"]);

    let (main, _) = main_of(
        &seeded,
        &windows(&[
            ("weekly", 2.0, Some(rolled), week),
            ("fable", 50.0, Some(live), week),
        ]),
    )?;
    assert_eq!(main, Some(("Fable weekly".to_owned(), false)));

    let (main, rest) = main_of(
        &seeded,
        &windows(&[
            ("session", 10.0, Some(rolled), five),
            ("weekly", 30.0, Some(rolled), week),
            ("extraUsage", 90.0, Some(live), week),
        ]),
    )?;
    assert_eq!(main, Some(("Weekly".to_owned(), true)));
    assert_eq!(rest, ["Session", "Extra usage"]);

    let (main, rest) = main_of(&seeded, &windows(&[("extraUsage", 90.0, Some(live), week)]))?;
    assert_eq!(main, Some(("Extra usage".to_owned(), false)));
    assert!(rest.is_empty());

    let (main, _) = main_of(
        &seeded,
        &windows(&[
            ("session", 50.0, Some(live), five),
            ("weekly", 50.0, Some(live), week),
        ]),
    )?;
    assert_eq!(main, Some(("Weekly".to_owned(), false)));

    let (main, _) = main_of(
        &seeded,
        &windows(&[
            ("session", 50.2, Some(live), five),
            ("weekly", 49.6, Some(live), week),
        ]),
    )?;
    assert_eq!(main, Some(("Weekly".to_owned(), false)));

    let (main, _) = main_of(
        &seeded,
        &windows(&[
            ("session", 60.0, None, five),
            ("weekly", 10.0, Some(live), week),
        ]),
    )?;
    assert_eq!(main, Some(("Session".to_owned(), false)));
    Ok(())
}

#[test]
fn notes_and_facts_carry_credits_resets_tokens_spend_and_account_facts() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = seeded.view(&ViewFilter::default(), NOW)?;

    let codex = find(&view, seeded.id_of("codex", "work@example.com", 0)?)?;
    assert!(matches!(
        &codex.notes[0],
        Note::Balance { amount, unit: Unit::Credits, approx: Some((usd, currency)), .. }
            if (amount - 19_290.0).abs() < 1e-9 && (usd - 771.6).abs() < 1e-9 && currency.as_str() == "USD"
    ));
    assert!(
        matches!(&codex.notes[1], Note::Resets(credits) if credits.len() == 1 && credits[0].status == ResetStatus::Ready)
    );
    match &codex.notes[2] {
        Note::Tokens {
            today: TodayTokens::Unavailable,
            yesterday: Some(yesterday),
            last30: Some(last30),
        } => {
            assert_eq!(yesterday.tokens, 420_307);
            assert_eq!(yesterday.cached_in, 354_176);
            assert_eq!(last30.tokens, 96_689_333_883);
            assert_eq!(last30.observed, (30, 30));
            assert_eq!(
                last30.models.first(),
                Some(&("gpt-6.1-terra".to_owned(), 2_484))
            );
            assert_eq!(last30.models.len(), 8);
        }
        other => return Err(format!("unexpected tokens note {other:?}").into()),
    }

    let zai = find(&view, seeded.id_of("zai", "Z.ai Account", 0)?)?;
    match zai.notes.first() {
        Some(Note::Resets(credits)) => {
            let status = |wanted| {
                credits
                    .iter()
                    .filter(|credit| credit.status == wanted)
                    .count()
            };
            assert_eq!(status(ResetStatus::Ready), 1);
            assert_eq!(status(ResetStatus::Queued), 1);
            assert_eq!(credits.len(), 2);
        }
        other => return Err(format!("unexpected reset note {other:?}").into()),
    }

    let openrouter = find(&view, seeded.id_of("openrouter", "OpenRouter Account", 0)?)?;
    assert!(matches!(
        openrouter.notes.last(),
        Some(Note::Spend { today, week, month, byok, currency })
            if [*today, *week, *month].iter().all(|amount| amount.is_some_and(|value| value.abs() < 1e-12)) && *byok == Some(0.0) && *currency == Currency::USD
    ));
    assert_eq!(openrouter.facts, [Fact::KeyType("standard".to_owned())]);

    let mimo = find(&view, seeded.id_of("mimo", "MiMo Token Plan", 0)?)?;
    assert_eq!(
        mimo.facts,
        [
            Fact::Region("sgp".to_owned()),
            Fact::AutoRenew(true),
            Fact::MimoClaw(false),
            Fact::ApiKeyAuth,
            Fact::PeriodStart(Timestamp(1_794_407_234)),
        ]
    );
    let google = find(
        &view,
        seeded.id_of("antigravity", "personal@example.com", 1)?,
    )?;
    assert_eq!(
        google.facts,
        [Fact::GoogleProject("example-project".to_owned())]
    );
    Ok(())
}

#[test]
fn dashboard_settings_drive_order_names_and_thresholds() -> Result<()> {
    let seeded = Seeded::new()?;
    let default = seeded.view(&ViewFilter::default(), NOW)?;
    assert_eq!(
        default
            .groups
            .iter()
            .map(|group| group.name)
            .collect::<Vec<_>>(),
        [
            "Claude",
            "OpenAI",
            "Muse",
            "Grok",
            "Kimi",
            "Z.AI",
            "MiniMax",
            "MiMo",
            "Google AI",
            "OpenCode",
            "OpenRouter"
        ]
    );
    assert!((default.warn_at.get() - 0.7).abs() < 1e-9);
    assert!((default.critical_at.get() - 0.9).abs() < 1e-9);

    let registry =
        AccountRegistry::with_vault(&seeded.dir.path().join(DATABASE_PATH), Arc::new(Vault))?;
    registry.set_dashboard_settings(&DashboardSettings {
        provider_order: vec![UsageProvider::OpenRouter, UsageProvider::Mimo],
        conceal_names: true,
        warning: 40,
        critical: 20,
        ..DashboardSettings::default()
    })?;
    drop(registry);
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    assert_eq!(
        view.groups
            .iter()
            .take(4)
            .map(|group| group.name)
            .collect::<Vec<_>>(),
        ["OpenRouter", "MiMo", "Claude", "OpenAI"]
    );
    assert!((view.warn_at.get() - 0.6).abs() < 1e-9);
    assert!((view.critical_at.get() - 0.8).abs() < 1e-9);
    let labels: Vec<&str> = view
        .accounts()
        .map(|(_, account)| account.label.as_str())
        .collect();
    assert!(labels.iter().all(|label| label.starts_with("Account ")));
    assert!(!labels.iter().any(|label| label.contains('@')));
    let failed = view
        .accounts()
        .find_map(|(_, account)| match &account.outcome {
            LastOutcome::Failed { message, .. } => Some(message.as_str()),
            _ => None,
        })
        .ok_or("no failed account")?;
    assert_eq!(failed, "Current usage unavailable.");
    Ok(())
}

#[test]
fn metrics_the_user_hid_stay_out_of_the_view() -> Result<()> {
    let seeded = Seeded::new()?;
    let id = seeded.id_of("claude", "work@example.com", 0)?;
    let registry =
        AccountRegistry::with_vault(&seeded.dir.path().join(DATABASE_PATH), Arc::new(Vault))?;
    registry.set_preferences(
        id,
        &AccountPreferences {
            hidden: [
                "weekly".to_owned(),
                "rateLimitResets".to_owned(),
                "subscriptionApiCredits".to_owned(),
            ]
            .into(),
            ..AccountPreferences::default()
        },
    )?;
    drop(registry);
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    let account = find(&view, id)?;
    assert_eq!(
        account
            .meter_trees
            .first()
            .map(|tree| tree.root.name.as_str()),
        Some("Fable weekly")
    );
    assert!(account.meter_trees[0].children.is_empty());
    assert!(account.notes.is_empty());
    Ok(())
}

#[test]
fn the_duplicate_to_remove_is_the_failing_one_else_the_last_connected() -> Result<()> {
    let seeded = Seeded::new()?;
    let first = seeded.id_of("antigravity", "personal@example.com", 0)?;
    let second = seeded.id_of("antigravity", "personal@example.com", 1)?;
    let registry =
        AccountRegistry::with_vault(&seeded.dir.path().join(DATABASE_PATH), Arc::new(Vault))?;
    let body = &seeded.accounts[13].snapshot;
    registry.put_snapshot(second, registry.version(second)?, NOW.0 - 100, body)?;
    drop(registry);
    let removal = |view: &UsageView| {
        view.attention.iter().find_map(|item| match item {
            Attention::Duplicate { remove, .. } => Some(*remove),
            Attention::Failing { .. }
            | Attention::NearLimit { .. }
            | Attention::ExpiringBalance { .. }
            | Attention::Claimable { .. } => None,
        })
    };
    let healthy = seeded.view(&ViewFilter::default(), NOW)?;
    assert_eq!(removal(&healthy), Some(second));
    assert!(
        !healthy
            .attention
            .iter()
            .any(|item| matches!(item, Attention::Failing { .. }))
    );

    let mut registry =
        AccountRegistry::with_vault(&seeded.dir.path().join(DATABASE_PATH), Arc::new(Vault))?;
    let version = registry.version(first)?;
    registry.record_failure(
        first,
        version,
        NOW.0 - 50,
        FailureKind::Network,
        None,
        "offline",
    )?;
    drop(registry);
    let failing = seeded.view(&ViewFilter::default(), NOW)?;
    assert_eq!(removal(&failing), Some(first));
    assert_eq!(failing.attention[0], Attention::Failing { account: first });
    Ok(())
}

#[test]
fn the_duplicate_to_remove_follows_the_registry_order_whatever_the_ids() -> Result<()> {
    let seeded = Seeded::new()?;
    let first = seeded.id_of("antigravity", "personal@example.com", 0)?;
    let second = seeded.id_of("antigravity", "personal@example.com", 1)?;
    let mut registry =
        AccountRegistry::with_vault(&seeded.dir.path().join(DATABASE_PATH), Arc::new(Vault))?;
    let body = &seeded.accounts[13].snapshot;
    registry.put_snapshot(second, registry.version(second)?, NOW.0 - 100, body)?;
    let mut order = seeded.ids();
    let low = order
        .iter()
        .position(|id| *id == first)
        .ok_or("the first account is missing")?;
    let high = order
        .iter()
        .position(|id| *id == second)
        .ok_or("the second account is missing")?;
    order.swap(low, high);
    registry.reorder(&order)?;
    drop(registry);
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    let duplicate = view.attention.iter().find_map(|item| match item {
        Attention::Duplicate { accounts, remove } => Some((accounts.clone(), *remove)),
        Attention::Failing { .. }
        | Attention::NearLimit { .. }
        | Attention::ExpiringBalance { .. }
        | Attention::Claimable { .. } => None,
    });
    assert_eq!(duplicate, Some((vec![second, first], first)));
    Ok(())
}

fn crafted_account(
    provider: UsageProvider,
    snapshot: serde_json::Value,
    hidden: &[&str],
) -> Result<AccountQuota> {
    let (view, id) = crafted_view(provider, snapshot, hidden)?;
    Ok(find(&view, id)?.clone())
}

fn crafted_view(
    provider: UsageProvider,
    snapshot: serde_json::Value,
    hidden: &[&str],
) -> Result<(UsageView, Uuid)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(DATABASE_PATH);
    let seeded = seed_usage_rows(
        &path,
        vec![SeedRow {
            provider,
            label: "Account",
            identity: None,
            fetched_at: NOW.0 - 60,
            snapshot,
            failure: None,
        }],
    )?;
    let id = seeded[0].id;
    let registry = AccountRegistry::with_vault(&path, Arc::new(Vault))?;
    registry.set_preferences(
        id,
        &AccountPreferences {
            hidden: hidden.iter().map(|key| (*key).to_owned()).collect(),
            ..AccountPreferences::default()
        },
    )?;
    drop(registry);
    let registry =
        AccountRegistry::open_read_only_with_vault(&path, jackin_testkit::MemoryVault::shared())?
            .ok_or("the usage registry is missing")?;
    let view = build(&registry, &ViewFilter::default(), NOW, 0)?;
    Ok((view, id))
}

fn token_ranges() -> serde_json::Value {
    let range = |tokens: u64| json!({"totals": {"tokens": tokens, "turns": 1}});
    json!({"plan": "Plus", "resources": {}, "history": {"ranges": {
        "today": range(10), "yesterday": range(20), "last30": range(30),
    }}})
}

fn spend_periods() -> serde_json::Value {
    json!({"plan": "Pay", "resources": {}, "period_spend": {
        "today": {"spend": 1.0},
        "thisWeek": {"spend": 2.0},
        "thisMonth": {"spend": 3.0, "byokSpend": 0.5},
    }})
}

fn tokens_of(account: &AccountQuota) -> Option<(Option<u64>, Option<u64>, Option<u64>)> {
    account.notes.iter().find_map(|note| match note {
        Note::Tokens {
            today,
            yesterday,
            last30,
        } => Some((
            match today {
                TodayTokens::Count(tokens) => Some(*tokens),
                TodayTokens::Hidden | TodayTokens::Unavailable => None,
            },
            yesterday.as_ref().map(|activity| activity.tokens),
            last30.as_ref().map(|activity| activity.tokens),
        )),
        _ => None,
    })
}

type Periods = (Option<f64>, Option<f64>, Option<f64>, Option<f64>);

fn spend_of(account: &AccountQuota) -> Option<Periods> {
    account.notes.iter().find_map(|note| match note {
        Note::Spend {
            today,
            week,
            month,
            byok,
            ..
        } => Some((*today, *week, *month, *byok)),
        _ => None,
    })
}

#[test]
fn hidden_history_and_spend_periods_stay_out_of_the_notes() -> Result<()> {
    let tokens = |hidden: &[&str]| -> Result<_> {
        Ok(tokens_of(&crafted_account(
            UsageProvider::ChatGpt,
            token_ranges(),
            hidden,
        )?))
    };
    assert_eq!(tokens(&[])?, Some((Some(10), Some(20), Some(30))));
    assert_eq!(tokens(&["today", "last30"])?, Some((None, Some(20), None)));
    assert_eq!(tokens(&["today", "yesterday", "last30"])?, None);

    let spend = |hidden: &[&str]| -> Result<_> {
        Ok(spend_of(&crafted_account(
            UsageProvider::OpenRouter,
            spend_periods(),
            hidden,
        )?))
    };
    assert_eq!(
        spend(&[])?,
        Some((Some(1.0), Some(2.0), Some(3.0), Some(0.5)))
    );
    assert_eq!(
        spend(&["week", "month"])?,
        Some((Some(1.0), None, None, None))
    );
    assert_eq!(spend(&["today", "week", "month"])?, None);

    let legacy = json!({"plan": "Pay", "resources": {}, "activity": {
        "as_of": "2026-11-24",
        "yesterday": {"totals": {"tokens": 7}},
        "prior30Days": {"tokens": 70},
        "observed_days": 30, "expected_days": 30,
    }});
    let legacy_tokens = |hidden: &[&str]| -> Result<_> {
        Ok(tokens_of(&crafted_account(
            UsageProvider::OpenRouter,
            legacy.clone(),
            hidden,
        )?))
    };
    assert_eq!(legacy_tokens(&[])?, Some((None, Some(7), Some(70))));
    assert_eq!(legacy_tokens(&["prior30"])?, Some((None, Some(7), None)));
    assert_eq!(legacy_tokens(&["prior30", "yesterday"])?, None);
    Ok(())
}

#[test]
fn an_idle_antigravity_five_hour_window_has_no_reset_but_a_used_one_keeps_it() -> Result<()> {
    let window = |used: f64| {
        json!({
            "kind": "quota", "unit": "percent",
            "remaining_fraction": 1.0 - used,
            "resets_at": NOW.0 + 3_600, "window_seconds": 18_000,
        })
    };
    let reset_of = |account: &AccountQuota, key: &str| -> Result<Option<Timestamp>> {
        account
            .meters()
            .find(|meter| meter.key == key)
            .map(|meter| meter.resets_at)
            .ok_or_else(|| format!("no {key} meter").into())
    };
    let idle = crafted_account(
        UsageProvider::Antigravity,
        json!({"plan": "Ultra", "resources": {
            "gemini-5h": window(0.0), "3p-5h": window(0.0), "gemini-weekly": window(0.0),
        }}),
        &[],
    )?;
    assert_eq!(reset_of(&idle, "gemini-5h")?, None);
    assert_eq!(reset_of(&idle, "3p-5h")?, None);
    assert_eq!(
        reset_of(&idle, "gemini-weekly")?,
        Some(Timestamp(NOW.0 + 3_600))
    );

    let used = crafted_account(
        UsageProvider::Antigravity,
        json!({"plan": "Ultra", "resources": {"gemini-5h": window(0.25)}}),
        &[],
    )?;
    assert_eq!(
        reset_of(&used, "gemini-5h")?,
        Some(Timestamp(NOW.0 + 3_600))
    );

    let other = crafted_account(
        UsageProvider::Claude,
        json!({"plan": "Max", "resources": {"gemini-5h": window(0.0)}}),
        &[],
    )?;
    assert_eq!(
        reset_of(&other, "gemini-5h")?,
        Some(Timestamp(NOW.0 + 3_600))
    );
    Ok(())
}

fn token_parts(snapshot: serde_json::Value, hidden: &[&str]) -> Result<Option<Vec<String>>> {
    let (view, id) = crafted_view(UsageProvider::ChatGpt, snapshot, hidden)?;
    Ok(find(&view, id)?
        .notes
        .iter()
        .find(|note| matches!(note, Note::Tokens { .. }))
        .map(|note| card::note_parts(note, &view).1))
}

#[test]
fn a_hidden_today_is_omitted_and_an_unreported_one_reads_n_a() -> Result<()> {
    assert_eq!(
        token_parts(token_ranges(), &[])?,
        Some(vec![
            "today 10".to_owned(),
            "yesterday 20".to_owned(),
            "30 days 30".to_owned()
        ])
    );
    assert_eq!(
        token_parts(token_ranges(), &["today"])?,
        Some(vec!["yesterday 20".to_owned(), "30 days 30".to_owned()])
    );
    let legacy = json!({"plan": "Pay", "resources": {}, "activity": {
        "as_of": "2026-11-24",
        "yesterday": {"totals": {"tokens": 7}},
        "prior30Days": {"tokens": 70},
        "observed_days": 30, "expected_days": 30,
    }});
    assert_eq!(
        token_parts(legacy, &[])?,
        Some(vec![
            "today n/a".to_owned(),
            "yesterday 7".to_owned(),
            "30 days 70".to_owned()
        ])
    );
    Ok(())
}

#[test]
fn one_account_with_two_near_limit_meters_gets_two_distinct_attention_rows() -> Result<()> {
    let (live, week, five) = (NOW.0 + 3_600, 604_800, 18_000);
    let (view, id) = crafted_view(
        UsageProvider::Claude,
        windows(&[
            ("session", 99.0, Some(live), five),
            ("weekly", 98.0, Some(live), week),
        ]),
        &[],
    )?;
    let rows = presentation::attention_rows(&view);
    let near: Vec<_> = rows
        .iter()
        .filter(|row| row.accounts == [id] && row.key.starts_with("near-limit:"))
        .collect();
    assert_eq!(near.len(), 2, "{rows:?}");
    assert_ne!(near[0].key, near[1].key);
    let mut labels: Vec<&str> = near.iter().map(|row| row.label.as_str()).collect();
    labels.sort_unstable();
    assert_eq!(labels, ["Session", "Weekly"]);
    Ok(())
}

#[test]
fn past_reset_meter_is_omitted_from_near_limit_attention() -> Result<()> {
    let (past, five) = (NOW.0 - 10, 18_000);
    let (view, _) = crafted_view(
        UsageProvider::Claude,
        windows(&[("session", 99.0, Some(past), five)]),
        &[],
    )?;
    assert!(
        !view
            .attention
            .iter()
            .any(|item| matches!(item, Attention::NearLimit { .. })),
        "{:?}",
        view.attention
    );
    Ok(())
}

#[test]
fn compact_account_and_plan_labels_strip_redundant_prefixes_and_individual_org() {
    use jackin_usage::view::{build, text};

    assert_eq!(
        text::compact_account_label(
            UsageProvider::OpenAiPlatform,
            "OpenAI Platform",
            "OpenAI acct-a"
        ),
        "acct-a"
    );
    assert_eq!(
        text::compact_account_label(
            UsageProvider::OpenAiPlatform,
            "OpenAI Platform",
            "OpenAI Platform billing acct-a"
        ),
        "acct-a"
    );
    assert_eq!(
        text::compact_account_label(
            UsageProvider::GoogleCloudBilling,
            "Google Cloud",
            "Google Cloud Billing acct-b"
        ),
        "acct-b"
    );
    assert_eq!(
        text::compact_account_label(
            UsageProvider::OpenAiPlatform,
            "OpenAI Platform",
            "OpenAI Account"
        ),
        "OpenAI Account"
    );
    assert_eq!(
        text::compact_account_label(
            UsageProvider::GoogleCloudBilling,
            "Google Cloud",
            "Google Cloud Code"
        ),
        "Google Cloud Code"
    );
    assert_eq!(
        text::compact_account_label(
            UsageProvider::OpenAiPlatform,
            "OpenAI Platform",
            "OpenAI Platform"
        ),
        "OpenAI Platform"
    );
    assert_eq!(
        text::compact_account_label(
            UsageProvider::OpenAiPlatform,
            "OpenAI Platform",
            "OpenAI Platform billing"
        ),
        "OpenAI Platform billing"
    );
    assert_eq!(
        text::compact_account_label(
            UsageProvider::OpenAiPlatform,
            "OpenAI Platform",
            "OpenAI Platform Account"
        ),
        "OpenAI Platform Account"
    );
    assert_eq!(
        text::compact_account_label(
            UsageProvider::GoogleCloudBilling,
            "Google Cloud",
            "Google Cloud Billing"
        ),
        "Google Cloud Billing"
    );
    assert_eq!(
        text::compact_account_label(
            UsageProvider::GoogleCloudBilling,
            "Google Cloud",
            "Google Cloud Billing Account"
        ),
        "Google Cloud Billing Account"
    );
    assert_eq!(
        text::compact_account_label(UsageProvider::Mimo, "MiMo", "MiMo Balance"),
        "MiMo Balance"
    );

    assert_eq!(
        build::compact_plan_label("OpenAI acct-a", "Prepaid · acct-a's Individual Org"),
        "Prepaid"
    );
    assert_eq!(
        build::compact_plan_label("acct-a@example.com", "acct-a's Individual Org"),
        ""
    );
    assert_eq!(
        build::compact_plan_label("OpenAI acct-a", "Prepaid · Other's Individual Org"),
        "Prepaid · Other's Individual Org"
    );
    assert_eq!(
        build::compact_balance_label("Prepaid · acct-a's Individual Org"),
        "Prepaid · acct-a"
    );
    assert_eq!(
        build::compact_balance_label("Prepaid · Ali’s Individual Org"),
        "Prepaid · Ali"
    );
    assert_eq!(
        build::compact_balance_label("Prepaid · Individual Org"),
        "Prepaid"
    );
    assert_eq!(
        build::compact_balance_label("Prepaid credits"),
        "Prepaid credits"
    );
}

#[test]
fn browser_capture_failure_renders_capture_failed_and_capture_command() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    let mut registry = AccountRegistry::with_vault(
        &dir.path().join(DATABASE_PATH),
        jackin_testkit::MemoryVault::shared(),
    )?;
    let id = registry.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        None,
        "OpenAI acct-a",
        "org-manual-fail",
    )?;
    let version = registry.version(id)?;
    registry.put_snapshot(
        id,
        version,
        NOW.0 - 3600,
        &serde_json::json!({
            "resources": {
                "platformCredits": {
                    "kind": "balance",
                    "unit": "usd",
                    "scale": 100,
                    "available": 20000.0,
                    "label": "API credit balance"
                }
            }
        }),
    )?;
    registry.record_failure(
        id,
        version,
        NOW.0 - 600,
        FailureKind::Service,
        None,
        "browser window was closed before sign-in finished",
    )?;
    let view = build(&registry, &ViewFilter::default(), NOW, 0)?;
    let rendered = jackin_usage::view::render::plain(&jackin_usage::view::report(
        &view,
        &jackin_usage::view::Ctx::new(120),
        jackin_usage::view::Report::Usage,
    ));
    let expected_cmd = format!("jackin usage capture {id}");
    assert!(rendered.contains("Needs attention (1)"), "{rendered}");
    assert!(rendered.contains("Balances (1)"), "{rendered}");
    assert!(
        rendered.contains("browser window was closed before sign-in finished"),
        "{rendered}"
    );
    assert!(rendered.contains(&expected_cmd), "{rendered}");
    assert!(!rendered.contains("refresh failed:"), "{rendered}");
    assert!(!rendered.contains("retry due"), "{rendered}");
    let (_, quota) = view.account(id).ok_or("missing account")?;
    let summary = presentation::summary(&view, quota);
    assert!(
        summary
            .iter()
            .any(|line| line
                == "! capture failed: browser window was closed before sign-in finished"),
        "{summary:?}"
    );
    assert!(
        summary
            .iter()
            .any(|line| line.contains(&format!("jackin usage capture {}", id.simple()))),
        "{summary:?}"
    );
    Ok(())
}

#[test]
fn claimable_attention_includes_offer_label_and_detail() -> Result<()> {
    let (view, _) = crafted_view(
        UsageProvider::Claude,
        serde_json::json!({
            "resources": {
                "trialUpgrade": {
                    "kind": "offer",
                    "label": "Free trial upgrade",
                    "state": "eligible",
                    "detail": "Upgrade to a full account to keep using remaining credit"
                }
            }
        }),
        &[],
    )?;
    let notices = presentation::attention_notices(&view);
    assert!(
        notices.iter().any(|notice| notice.contains("CLAIMABLE")
            && notice.contains(
                "Free trial upgrade · Upgrade to a full account to keep using remaining credit"
            )),
        "{notices:?}"
    );
    let rows = presentation::attention_rows(&view);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].reading.details,
        vec![
            "Free trial upgrade · Upgrade to a full account to keep using remaining credit"
                .to_owned()
        ]
    );
    let expires = NOW.0 + 10 * 86_400;
    let (no_detail, _) = crafted_view(
        UsageProvider::Claude,
        serde_json::json!({
            "resources": {
                "trialUpgrade": {
                    "kind": "offer",
                    "label": "Welcome credit",
                    "state": "eligible",
                    "value": 5000,
                    "unit": "usd",
                    "exponent": 2,
                    "expires_at": expires
                }
            }
        }),
        &[],
    )?;
    let no_detail_notices = presentation::attention_notices(&no_detail);
    assert!(
        no_detail_notices.iter().any(|notice| {
            notice.contains("CLAIMABLE") && notice.contains("Welcome credit · claim 50 USD before ")
        }),
        "{no_detail_notices:?}"
    );
    Ok(())
}

#[test]
fn fresh_browser_capture_has_no_warning_banner_or_capture_footer() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    let mut registry = AccountRegistry::with_vault(
        &dir.path().join(DATABASE_PATH),
        jackin_testkit::MemoryVault::shared(),
    )?;
    let id = registry.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        None,
        "alexey@example.com",
        "org-AAAAAAAAAAAAAAAAAAAA",
    )?;
    let version = registry.version(id)?;
    registry.put_snapshot(
        id,
        version,
        NOW.0 - 3_600,
        &json!({
            "resources": {
                "platformCredits": {
                    "kind": "balance",
                    "unit": "usd",
                    "scale": 100,
                    "available": 12500.0,
                    "label": "API credit balance"
                }
            }
        }),
    )?;
    let view = build(&registry, &ViewFilter::default(), NOW, 0)?;
    let rendered = jackin_usage::view::render::plain(&jackin_usage::view::report(
        &view,
        &jackin_usage::view::Ctx::new(80),
        jackin_usage::view::Report::Usage,
    ));
    assert!(rendered.contains("browser 1h 0m"), "{rendered}");
    assert!(!rendered.contains("Browser  "), "{rendered}");
    assert!(!rendered.contains("jackin usage capture"), "{rendered}");
    assert!(!rendered.contains("jackin usage refresh"), "{rendered}");
    Ok(())
}

#[test]
fn never_captured_browser_account_shows_capture_banner() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    let mut registry = AccountRegistry::with_vault(
        &dir.path().join(DATABASE_PATH),
        jackin_testkit::MemoryVault::shared(),
    )?;
    let id = registry.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        None,
        "alexey@example.com",
        "org-AAAAAAAAAAAAAAAAAAAA",
    )?;
    let view = build(&registry, &ViewFilter::default(), NOW, 0)?;
    let rendered = jackin_usage::view::render::plain(&jackin_usage::view::report(
        &view,
        &jackin_usage::view::Ctx::new(80),
        jackin_usage::view::Report::Usage,
    ));
    assert!(rendered.contains("Browser"), "{rendered}");
    assert!(
        rendered.contains("1 account awaiting capture"),
        "{rendered}"
    );
    assert!(
        rendered.contains(&format!("jackin usage capture {id}")),
        "{rendered}"
    );
    Ok(())
}

#[test]
fn stale_browser_capture_banner_shows_capture_command() -> Result<()> {
    let dir = tempfile::TempDir::new()?;
    let mut registry = AccountRegistry::with_vault(
        &dir.path().join(DATABASE_PATH),
        jackin_testkit::MemoryVault::shared(),
    )?;
    let id = registry.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        None,
        "alexey@example.com",
        "org-AAAAAAAAAAAAAAAAAAAA",
    )?;
    let version = registry.version(id)?;
    registry.put_snapshot(
        id,
        version,
        NOW.0 - 2 * 86_400,
        &json!({
            "resources": {
                "platformCredits": {
                    "kind": "balance",
                    "unit": "usd",
                    "scale": 100,
                    "available": 12500.0,
                    "label": "API credit balance"
                }
            }
        }),
    )?;
    let view = build(&registry, &ViewFilter::default(), NOW, 0)?;
    let rendered = jackin_usage::view::render::plain(&jackin_usage::view::report(
        &view,
        &jackin_usage::view::Ctx::new(120),
        jackin_usage::view::Report::Usage,
    ));
    let normalized = rendered.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        normalized.contains("Browser 1 account, captured 2d 0h ago"),
        "{rendered}"
    );
    assert!(!normalized.contains("jackin usage refresh"), "{rendered}");
    assert!(
        normalized.contains(&format!("jackin usage capture {id}")),
        "{rendered}"
    );
    assert!(!rendered.contains("Stale"), "{rendered}");

    assert!(
        normalized.contains(&format!(
            "Browser 1 account, captured 2d 0h ago · jackin usage capture {id}"
        )),
        "{rendered}"
    );
    Ok(())
}

#[test]
fn stale_browser_and_polled_accounts_have_separate_banners() -> Result<()> {
    let seeded = Seeded::new()?;
    let mut registry = AccountRegistry::with_vault(
        &seeded.dir.path().join(DATABASE_PATH),
        jackin_testkit::MemoryVault::shared(),
    )?;
    let id = registry.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        None,
        "Browser",
        "org-stale-banner",
    )?;
    let version = registry.version(id)?;
    registry.put_snapshot(
        id,
        version,
        NOW.0,
        &json!({
            "resources": {
                "platformCredits": {
                    "kind": "balance",
                    "unit": "usd",
                    "scale": 100,
                    "available": 12500.0,
                    "label": "API credit balance"
                }
            }
        }),
    )?;
    let polled_count = registry
        .list()?
        .into_iter()
        .filter(|account| account.acquisition == AcquisitionMode::PolledApi)
        .count();
    let view = build(
        &registry,
        &ViewFilter::default(),
        Timestamp(NOW.0 + 365 * 86_400),
        0,
    )?;
    assert_eq!(view.refreshable_count(), polled_count);
    assert_eq!(view.refreshable_stale_ages().len(), polled_count);
    let rendered = jackin_usage::view::render::plain(&jackin_usage::view::report(
        &view,
        &jackin_usage::view::Ctx::new(160),
        jackin_usage::view::Report::Usage,
    ));
    let normalized = rendered.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(normalized.contains("Stale"), "{rendered}");
    assert!(
        normalized.contains("Browser 1 account, captured"),
        "{rendered}"
    );
    assert!(
        normalized.contains(&format!("jackin usage capture {id}")),
        "{rendered}"
    );
    Ok(())
}

#[test]
fn board_value_strips_browser_stale_dup_and_failed_prefixes() {
    assert_eq!(
        presentation::board_value("browser · dup · 50% used · resets in 1h".to_owned()),
        "50% used · resets in 1h"
    );
    assert_eq!(
        presentation::board_value("browser · 50% used".to_owned()),
        "50% used"
    );
    assert_eq!(
        presentation::board_value("failed · dup · 50% used".to_owned()),
        "50% used"
    );
    assert_eq!(
        presentation::board_value("stale · 50% used".to_owned()),
        "50% used"
    );
}

#[test]
fn failure_recovery_command_uses_capture_for_browser_parse_failure_and_none_for_ok() {
    let id = Uuid::from_u128(99);
    let mut account = AccountQuota {
        id,
        email: None,
        email_source: None,
        concealed: false,
        label: "alexey".to_owned(),
        identity: Some("org-123".to_owned()),
        plan: None,
        acquisition: AcquisitionMode::BrowserCapture,
        freshness: FreshnessState::Fresh {
            fetched_at: NOW.0 - 60,
        },
        outcome: LastOutcome::Ok,
        duplicates: Vec::new(),
        observed: Vec::new(),
        provider_resets: std::collections::BTreeMap::new(),
        saved_reset_granted_at: None,
        absent_windows: std::collections::BTreeMap::new(),
        last_windows: std::collections::BTreeMap::new(),
        meter_trees: Vec::new(),
        hidden_meters: Vec::new(),
        notes: Vec::new(),
        facts: Vec::new(),
        matched_profiles: Vec::new(),
        expected: None,
    };
    assert_eq!(
        jackin_usage::view::text::failure_recovery_command(
            &account,
            jackin_usage::view::text::IdForm::Hyphenated
        ),
        None
    );
    account.outcome = LastOutcome::Failed {
        kind: FailureKind::Parse,
        message: "unexpected markup".to_owned(),
        failed_at: Some(NOW.0 - 30),
        retry_at: None,
    };
    assert_eq!(
        jackin_usage::view::text::failure_recovery_command(
            &account,
            jackin_usage::view::text::IdForm::Hyphenated
        ),
        Some(format!("jackin usage capture {id}"))
    );
}

#[test]
fn quota_compacts_individual_org_using_email_and_conceal_names() -> Result<()> {
    use std::collections::BTreeMap;

    use jackin_usage::accounts::{
        AccountPreferences, ConnectedAccount, Email, EmailSource, SnapshotBundle,
    };
    use jackin_usage::dashboard::DashboardSettings;
    use jackin_usage::view::build_from_bundle;

    let alice_id = Uuid::from_u128(0x4001);
    let bob_id = Uuid::from_u128(0x4002);
    let alice_email = Email::parse("alice@example.com").ok_or("alice email")?;
    let bob_email = Email::parse("bob@example.com").ok_or("bob email")?;

    let mut identities = BTreeMap::new();
    identities.insert(alice_id, "org-111".to_owned());
    identities.insert(bob_id, "org-222".to_owned());

    let entry = |id, email: &Email, plan: &str, position| {
        (
            (
                ConnectedAccount {
                    id,
                    provider: UsageProvider::OpenAiPlatform,
                    email: Some(email.clone()),
                    email_source: Some(EmailSource::User),
                    label: String::new(),
                    position,
                    preferences: AccountPreferences::default(),
                    acquisition: AcquisitionMode::BrowserCapture,
                },
                Some(NOW.0 - 60),
                Some(serde_json::json!({ "plan": plan })),
            ),
            None,
        )
    };

    let make_bundle = |conceal_names| SnapshotBundle {
        settings: DashboardSettings {
            conceal_names,
            ..DashboardSettings::default()
        },
        identities: identities.clone(),
        entries: vec![
            entry(
                alice_id,
                &alice_email,
                "Prepaid · alice's Individual Org",
                0,
            ),
            entry(bob_id, &bob_email, "Prepaid · Alice's Individual Org", 1),
        ],
    };

    let visible = build_from_bundle(
        &make_bundle(false),
        &ViewFilter::default(),
        NOW,
        super::OFFSET,
    );
    assert_eq!(find(&visible, alice_id)?.plan.as_deref(), Some("Prepaid"));
    assert_eq!(
        find(&visible, bob_id)?.plan.as_deref(),
        Some("Prepaid · Alice's Individual Org")
    );

    let concealed = build_from_bundle(
        &make_bundle(true),
        &ViewFilter::default(),
        NOW,
        super::OFFSET,
    );
    assert_eq!(find(&concealed, alice_id)?.plan.as_deref(), Some("Prepaid"));
    assert_eq!(find(&concealed, bob_id)?.plan.as_deref(), Some("Prepaid"));
    Ok(())
}

#[test]
fn a_zai_booster_pack_resource_is_labelled_booster_pack() -> Result<()> {
    use jackin_usage::accounts::{ConnectedAccount, SnapshotBundle};
    use jackin_usage::view::build_from_bundle;

    let id = Uuid::from_u128(0x4001);
    let bundle = SnapshotBundle {
        entries: vec![(
            (
                ConnectedAccount {
                    id,
                    provider: UsageProvider::Zai,
                    email: None,
                    email_source: None,
                    label: String::new(),
                    position: 0,
                    preferences: AccountPreferences::default(),
                    acquisition: AcquisitionMode::PolledApi,
                },
                Some(NOW.0 - 60),
                Some(
                    json!({"resources":{"boosterPack":{"kind":"consumption","unit":"percent","limit":100,"used":37.5,"remaining":62.5,"resets_at":NOW.0 + 3600,"unused_packs":2}}}),
                ),
            ),
            None,
        )],
        ..SnapshotBundle::default()
    };
    let view = build_from_bundle(&bundle, &ViewFilter::default(), NOW, super::OFFSET);
    let account = find(&view, id)?;
    let names: Vec<&str> = account.meters().map(|meter| meter.name.as_str()).collect();
    assert!(names.contains(&"Booster pack"), "{names:?}");
    Ok(())
}

#[test]
fn colliding_window_ids_keep_their_overall_role_and_main_selection() -> Result<()> {
    use jackin_usage::accounts::{ConnectedAccount, SnapshotBundle};
    use jackin_usage::view::build_from_bundle;

    let id = Uuid::from_u128(0x4101);
    let bundle = SnapshotBundle {
        entries: vec![(
            (
                ConnectedAccount {
                    id,
                    provider: UsageProvider::OpenAiPlatform,
                    email: None,
                    email_source: None,
                    label: "Mega Unlimited".to_owned(),
                    position: 0,
                    preferences: AccountPreferences::default(),
                    acquisition: AcquisitionMode::PolledApi,
                },
                Some(NOW.0 - 60),
                Some(json!({"resources":{
                    "unlimited":{"kind":"consumption","unit":"percent","limit":100.0,"used":10.0,"remaining":90.0,"label":"Unlimited refill"},
                    "unlimited-2":{"kind":"consumption","unit":"percent","limit":100.0,"used":95.0,"remaining":5.0,"label":"Unlimited refill"}
                }})),
            ),
            None,
        )],
        ..SnapshotBundle::default()
    };
    let view = build_from_bundle(&bundle, &ViewFilter::default(), NOW, super::OFFSET);
    let account = find(&view, id)?;
    let tree = account.meter_trees.first().ok_or("missing meter tree")?;
    assert_eq!(tree.root.key, "unlimited-2");
    assert_eq!(tree.root.role, Role::Overall);
    assert_eq!(tree.children.len(), 1);
    assert_eq!(tree.children[0].key, "unlimited");
    assert_eq!(tree.children[0].role, Role::Overall);
    Ok(())
}

#[test]
fn boundless_windows_use_the_overall_role_for_unknown_ids() -> Result<()> {
    use jackin_usage::accounts::{ConnectedAccount, SnapshotBundle};
    use jackin_usage::view::build_from_bundle;

    let id = Uuid::from_u128(0x4102);
    let bundle = SnapshotBundle {
        entries: vec![(
            (
                ConnectedAccount {
                    id,
                    provider: UsageProvider::Boundless,
                    email: None,
                    email_source: None,
                    label: "Mega Unlimited".to_owned(),
                    position: 0,
                    preferences: AccountPreferences::default(),
                    acquisition: AcquisitionMode::PolledApi,
                },
                Some(NOW.0 - 60),
                Some(json!({"resources":{
                    "refill":{"kind":"consumption","unit":"percent","limit":100.0,"used":50.0,"remaining":50.0,"label":"Custom refill"}
                }})),
            ),
            None,
        )],
        ..SnapshotBundle::default()
    };
    let view = build_from_bundle(&bundle, &ViewFilter::default(), NOW, super::OFFSET);
    let account = find(&view, id)?;
    let tree = account.meter_trees.first().ok_or("missing meter tree")?;
    assert_eq!(tree.root.key, "refill");
    assert_eq!(tree.root.name, "Custom refill");
    assert_eq!(tree.root.role, Role::Overall);
    Ok(())
}

#[test]
fn team_credits_round_exactly_and_accept_numeric_snapshots() -> Result<()> {
    use jackin_usage::accounts::{ConnectedAccount, SnapshotBundle};
    use jackin_usage::view::build_from_bundle;

    for (index, (raw, expected)) in [
        (json!("1.005"), "1.01 USD"),
        (json!("10.075"), "10.08 USD"),
        (json!(1.005), "1.01 USD"),
        (json!(10.075), "10.08 USD"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = Uuid::from_u128(0x4200 + index as u128);
        let bundle = SnapshotBundle {
            entries: vec![(
                (
                    ConnectedAccount {
                        id,
                        provider: UsageProvider::Boundless,
                        email: None,
                        email_source: None,
                        label: "Team".to_owned(),
                        position: 0,
                        preferences: AccountPreferences::default(),
                        acquisition: AcquisitionMode::PolledApi,
                    },
                    Some(NOW.0 - 60),
                    Some(json!({"currency": "usd", "team_credits": raw})),
                ),
                None,
            )],
            ..SnapshotBundle::default()
        };
        let view = build_from_bundle(&bundle, &ViewFilter::default(), NOW, super::OFFSET);
        let account = find(&view, id)?;
        assert_eq!(
            account.facts,
            [Fact::TeamCredits(expected.to_owned())],
            "{index}"
        );
    }
    Ok(())
}

#[test]
fn boundless_ids_matching_the_shared_table_keep_api_labels_and_overall_role() -> Result<()> {
    use jackin_usage::accounts::{ConnectedAccount, SnapshotBundle};
    use jackin_usage::view::build_from_bundle;

    let id = Uuid::from_u128(0x4210);
    let bundle = SnapshotBundle {
        entries: vec![(
            (
                ConnectedAccount {
                    id,
                    provider: UsageProvider::Boundless,
                    email: None,
                    email_source: None,
                    label: "Mega Unlimited".to_owned(),
                    position: 0,
                    preferences: AccountPreferences::default(),
                    acquisition: AcquisitionMode::PolledApi,
                },
                Some(NOW.0 - 60),
                Some(json!({"resources": {
                    "general/weekly": {"kind": "consumption", "unit": "percent", "limit": 100.0, "used": 10.0, "remaining": 90.0, "label": "Weekly refill"},
                    "fable": {"kind": "consumption", "unit": "percent", "limit": 100.0, "used": 20.0, "remaining": 80.0, "label": "5h refill"}
                }})),
            ),
            None,
        )],
        ..SnapshotBundle::default()
    };
    let view = build_from_bundle(&bundle, &ViewFilter::default(), NOW, super::OFFSET);
    let account = find(&view, id)?;
    for (key, label) in [("general/weekly", "Weekly refill"), ("fable", "5h refill")] {
        let meter = account.meters().find(|meter| meter.key == key).ok_or(key)?;
        assert_eq!(meter.name, label, "{key}");
        assert_eq!(meter.role, Role::Overall, "{key}");
    }
    Ok(())
}

#[test]
fn collision_suffixes_reject_plus_and_leading_zero() -> Result<()> {
    use jackin_usage::accounts::{ConnectedAccount, SnapshotBundle};
    use jackin_usage::view::build_from_bundle;

    let id = Uuid::from_u128(0x4211);
    let bundle = SnapshotBundle {
        entries: vec![(
            (
                ConnectedAccount {
                    id,
                    provider: UsageProvider::OpenAiPlatform,
                    email: None,
                    email_source: None,
                    label: "Mega Unlimited".to_owned(),
                    position: 0,
                    preferences: AccountPreferences::default(),
                    acquisition: AcquisitionMode::PolledApi,
                },
                Some(NOW.0 - 60),
                Some(json!({"resources": {
                    "unlimited-02": {"kind": "consumption", "unit": "percent", "limit": 100.0, "used": 10.0, "remaining": 90.0, "label": "Custom zero"},
                    "unlimited-+2": {"kind": "consumption", "unit": "percent", "limit": 100.0, "used": 20.0, "remaining": 80.0, "label": "Custom plus"}
                }})),
            ),
            None,
        )],
        ..SnapshotBundle::default()
    };
    let view = build_from_bundle(&bundle, &ViewFilter::default(), NOW, super::OFFSET);
    let account = find(&view, id)?;
    for (key, label) in [
        ("unlimited-02", "Custom zero"),
        ("unlimited-+2", "Custom plus"),
    ] {
        let meter = account.meters().find(|meter| meter.key == key).ok_or(key)?;
        assert_eq!(meter.name, label, "{key}");
        assert_eq!(meter.role, Role::Addon, "{key}");
    }
    Ok(())
}

#[test]
fn boundless_vs16_labels_wrap_and_terminate_at_narrow_widths() -> Result<()> {
    use jackin_usage::accounts::{ConnectedAccount, SnapshotBundle};
    use jackin_usage::view::build_from_bundle;
    use jackin_usage::view::render::{self, Ctx, Report, Span, Tone};
    use jackin_usage::view::text::{self, Part};

    let label = "a\u{2764}\u{fe0f}".repeat(40);
    let id = Uuid::from_u128(0x4212);
    let bundle = SnapshotBundle {
        entries: vec![(
            (
                ConnectedAccount {
                    id,
                    provider: UsageProvider::Boundless,
                    email: None,
                    email_source: None,
                    label: label.clone(),
                    position: 0,
                    preferences: AccountPreferences::default(),
                    acquisition: AcquisitionMode::PolledApi,
                },
                Some(NOW.0 - 60),
                Some(json!({"resources": {
                    "window": {
                        "kind": "consumption",
                        "unit": "percent",
                        "limit": 100.0,
                        "used": 10.0,
                        "remaining": 90.0,
                        "label": label
                    }
                }})),
            ),
            None,
        )],
        ..SnapshotBundle::default()
    };
    let view = build_from_bundle(&bundle, &ViewFilter::default(), NOW, super::OFFSET);
    let rendered = render::plain(&jackin_usage::view::report(
        &view,
        &Ctx::new(40),
        Report::Details,
    ));
    assert!(rendered.contains('a'), "{rendered}");
    assert!(rendered.lines().count() > 1, "{rendered}");
    assert!(
        rendered.lines().count() < 4096,
        "{}",
        rendered.lines().count()
    );
    for columns in [4, 8, 40] {
        let parts = [Part::new(label.clone(), Tone::Plain)];
        let lines = text::wrap(vec![Span::plain("  ")], 2, &parts, columns);
        assert!(!lines.is_empty());
        assert!(lines.len() < 4096, "{columns}: {}", lines.len());
        assert!(render::plain(&lines).contains('a'), "{columns}");
    }
    Ok(())
}
