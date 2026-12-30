// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use jackin_core::{Config, CriticalWrite, OrganizationName, SecretBytes};
use jackin_testkit::MemoryVault;
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, DATABASE_PATH, Email, EmailSource, FailureKind,
    UsageProvider,
};
use jackin_usage::dashboard::DashboardSettings;
use jackin_usage::view::render::{self, Ctx};
use jackin_usage::view::{Report, UsageView, ViewFilter, build, report, spend_plan_lines};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{NOW, OFFSET, Result};

const DAY: i64 = 86_400;

struct Fleet {
    dir: tempfile::TempDir,
    ids: BTreeMap<&'static str, Uuid>,
    config: Config,
}

fn windows(used: f64) -> Value {
    json!({"plan": "Max", "resources": {
        "session": {"kind": "consumption", "unit": "percent", "limit": 100.0, "used": used,
                    "window_seconds": 18_000, "resets_at": NOW.0 + 3_600},
        "weekly": {"kind": "consumption", "unit": "percent", "limit": 100.0, "used": used / 2.0,
                   "window_seconds": 604_800, "resets_at": NOW.0 + 200_000}
    }})
}

fn credits() -> Value {
    json!({"resources": {"platformCredits": {
        "kind": "balance", "unit": "usd", "scale": 100, "available": 20000.0,
        "label": "API credit balance"
    }}})
}

fn add(
    db: &mut AccountRegistry,
    provider: UsageProvider,
    email: &str,
    identity: &str,
    used: f64,
) -> Result<Uuid> {
    let email = Email::parse(email).ok_or("email")?;
    Ok(db.add_with_snapshot(
        &CriticalWrite::begin(),
        provider,
        Some((&email, EmailSource::Provider)),
        "",
        &CandidateIdentity::OAuth(Some(identity.to_owned())),
        &SecretBytes::new(vec![1]),
        (NOW.0 - 100, &windows(used)),
    )?)
}

fn browser(db: &mut AccountRegistry, label: &str, org: &str) -> Result<Uuid> {
    let id = db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, None, label, org)?;
    let version = db.version(id)?;
    db.put_snapshot(id, version, NOW.0 - 3 * DAY, &credits())?;
    Ok(id)
}

fn fail(db: &mut AccountRegistry, id: Uuid) -> Result<()> {
    let version = db.version(id)?;
    db.record_failure(
        id,
        version,
        NOW.0 - 60,
        FailureKind::Service,
        None,
        "HTTP 503 upstream",
    )?;
    Ok(())
}

impl Fleet {
    fn new() -> Result<Fleet> {
        let dir = tempfile::tempdir()?;
        let mut db =
            AccountRegistry::with_vault(&dir.path().join(DATABASE_PATH), MemoryVault::shared())?;
        let mut ids = BTreeMap::new();
        ids.insert(
            "alpha-claude",
            add(
                &mut db,
                UsageProvider::Claude,
                "alpha-one@example-a.com",
                "a1",
                20.0,
            )?,
        );
        ids.insert(
            "alpha-codex",
            add(
                &mut db,
                UsageProvider::ChatGpt,
                "alpha-one@example-a.com",
                "a2",
                30.0,
            )?,
        );
        let failing = add(
            &mut db,
            UsageProvider::Claude,
            "alpha-fail@example-a.com",
            "a3",
            40.0,
        )?;
        fail(&mut db, failing)?;
        ids.insert("alpha-fail", failing);
        ids.insert(
            "alpha-dup-1",
            add(
                &mut db,
                UsageProvider::Antigravity,
                "alpha-dup@example-a.com",
                "sub-alpha",
                10.0,
            )?,
        );
        ids.insert(
            "alpha-dup-2",
            add(
                &mut db,
                UsageProvider::Antigravity,
                "alpha-dup@example-a.com",
                "SUB-ALPHA",
                11.0,
            )?,
        );
        ids.insert(
            "alpha-browser",
            browser(&mut db, "OpenAI org-alpha", "org-alpha")?,
        );
        ids.insert(
            "beta-claude",
            add(
                &mut db,
                UsageProvider::Claude,
                "beta-one@example-b.ai",
                "b1",
                60.0,
            )?,
        );
        ids.insert(
            "beta-codex",
            add(
                &mut db,
                UsageProvider::ChatGpt,
                "beta-two@example-b.tech",
                "b2",
                70.0,
            )?,
        );
        let failing = add(
            &mut db,
            UsageProvider::Claude,
            "beta-fail@example-b.ai",
            "b3",
            80.0,
        )?;
        fail(&mut db, failing)?;
        ids.insert("beta-fail", failing);
        ids.insert(
            "beta-dup",
            add(
                &mut db,
                UsageProvider::Antigravity,
                "beta-dup@example-b.ai",
                "Sub-Alpha",
                12.0,
            )?,
        );
        ids.insert(
            "beta-browser",
            browser(&mut db, "OpenAI org-beta", "org-beta")?,
        );
        ids.insert(
            "loner",
            add(
                &mut db,
                UsageProvider::Claude,
                "loner@example-c.org",
                "c1",
                90.0,
            )?,
        );
        drop(db);
        let text = format!(
            "[organizations.alpha]\naccounts = [\"ALPHA-ONE@example-a.com\", \"alpha-fail@example-a.com\", \"alpha-dup@example-a.com\", \"{}\"]\n\n[organizations.beta]\naccounts = [\"beta-one@example-b.ai\", \"beta-two@example-b.tech\", \"beta-fail@example-b.ai\", \"beta-dup@example-b.ai\", \"{}\"]\n",
            ids["alpha-browser"], ids["beta-browser"]
        );
        Ok(Fleet {
            dir,
            ids,
            config: Config::parse(&text)?,
        })
    }

    fn filter(&self, organization: &str) -> Result<ViewFilter> {
        Ok(ViewFilter {
            organization: self
                .config
                .organizations()
                .scope(&OrganizationName::parse(organization)?),
            ..ViewFilter::default()
        })
    }

    fn registry(&self) -> Result<AccountRegistry> {
        Ok(AccountRegistry::with_vault(
            &self.dir.path().join(DATABASE_PATH),
            MemoryVault::shared(),
        )?)
    }

    fn view(&self, filter: &ViewFilter) -> Result<UsageView> {
        Ok(build(&self.registry()?, filter, NOW, OFFSET)?)
    }

    fn ids_of(&self, prefix: &str) -> Vec<Uuid> {
        self.ids
            .iter()
            .filter(|(key, _)| key.starts_with(prefix))
            .map(|(_, id)| *id)
            .collect()
    }
}

fn shown(view: &UsageView) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = view.accounts().map(|(_, quota)| quota.id).collect();
    ids.sort();
    ids
}

fn sorted(mut ids: Vec<Uuid>) -> Vec<Uuid> {
    ids.sort();
    ids
}

fn every_section(view: &UsageView) -> Vec<(String, String)> {
    let ctx = Ctx::new(120);
    let mut out: Vec<(String, String)> = [Report::Usage, Report::Snapshot, Report::Details]
        .into_iter()
        .map(|kind| {
            (
                format!("{kind:?}"),
                render::plain(&report(view, &ctx, kind)),
            )
        })
        .collect();
    out.push((
        "plan".to_owned(),
        render::plain(&spend_plan_lines(view, &ctx)),
    ));
    out
}

#[test]
fn an_organization_view_names_nothing_outside_the_organization() -> Result<()> {
    let fleet = Fleet::new()?;
    let view = fleet.view(&fleet.filter("alpha")?)?;
    assert_eq!(shown(&view), sorted(fleet.ids_of("alpha")));
    assert_eq!(view.organization.as_deref(), Some("alpha"));
    for (name, text) in every_section(&view) {
        for foreign in ["beta", "loner", "example-b", "example-c", "org-beta"] {
            assert!(!text.contains(foreign), "{name} names {foreign}:\n{text}");
        }
    }
    let usage = render::plain(&report(&view, &Ctx::new(120), Report::Usage));
    assert!(usage.starts_with("Usage · "), "{usage}");
    let header = usage.lines().next().ok_or("no header")?;
    assert!(header.contains("organization alpha"), "{header}");
    assert!(header.contains("6 accounts"), "{header}");
    for own in ["alpha-one", "alpha-fail", "alpha-dup", "org-alpha"] {
        assert!(usage.contains(own), "missing {own}:\n{usage}");
    }
    assert!(usage.contains("Needs attention"), "{usage}");
    assert!(usage.contains("Browser  1 account"), "{usage}");
    assert!(usage.contains("DUPLICATE"), "{usage}");
    assert!(usage.contains("Balances"), "{usage}");
    Ok(())
}

#[test]
fn a_duplicate_with_another_organization_is_not_reported_inside_one() -> Result<()> {
    let fleet = Fleet::new()?;
    let duplicates = |view: &UsageView, id: Uuid| -> Vec<Uuid> {
        view.accounts()
            .find(|(_, quota)| quota.id == id)
            .map_or_else(Vec::new, |(_, quota)| sorted(quota.duplicates.clone()))
    };
    let one = fleet.ids["alpha-dup-1"];
    let two = fleet.ids["alpha-dup-2"];
    let everyone = fleet.view(&ViewFilter::default())?;
    assert_eq!(
        duplicates(&everyone, one),
        sorted(vec![two, fleet.ids["beta-dup"]])
    );
    let scoped = fleet.view(&fleet.filter("alpha")?)?;
    assert_eq!(duplicates(&scoped, one), vec![two]);
    Ok(())
}

#[test]
fn without_an_organization_the_view_is_unchanged() -> Result<()> {
    let fleet = Fleet::new()?;
    let view = fleet.view(&ViewFilter::default())?;
    assert_eq!(view.organization, None);
    assert_eq!(view.account_count(), fleet.ids.len());
    let usage = render::plain(&report(&view, &Ctx::new(120), Report::Usage));
    let header = usage.lines().next().ok_or("no header")?;
    assert!(!header.contains("organization"), "{header}");
    for everyone in ["alpha-one", "beta-one", "loner", "org-beta"] {
        assert!(usage.contains(everyone), "missing {everyone}:\n{usage}");
    }
    Ok(())
}

#[test]
fn concealed_names_still_match_renumber_and_show_no_email() -> Result<()> {
    let fleet = Fleet::new()?;
    fleet
        .registry()?
        .set_dashboard_settings(&DashboardSettings {
            conceal_names: true,
            ..DashboardSettings::default()
        })?;
    let view = fleet.view(&fleet.filter("alpha")?)?;
    assert_eq!(shown(&view), sorted(fleet.ids_of("alpha")));
    let mut labels: Vec<String> = view
        .accounts()
        .map(|(_, quota)| quota.label.clone())
        .collect();
    labels.sort();
    assert_eq!(
        labels,
        [
            "Account 1",
            "Account 2",
            "Account 3",
            "Account 4",
            "Account 5",
            "Account 6"
        ]
    );
    assert!(view.accounts().all(|(_, quota)| quota.email.is_none()));
    for (name, text) in every_section(&view) {
        assert!(!text.contains('@'), "{name} shows an email:\n{text}");
        assert!(!text.contains("alpha-"), "{name} shows a name:\n{text}");
    }
    Ok(())
}

#[test]
fn an_organization_combines_with_provider_and_account_and_can_match_nothing() -> Result<()> {
    let fleet = Fleet::new()?;
    let with = |provider: Option<UsageProvider>, account: Option<Uuid>| -> Result<Vec<Uuid>> {
        let filter = ViewFilter {
            provider,
            account,
            ..fleet.filter("alpha")?
        };
        Ok(shown(&fleet.view(&filter)?))
    };
    assert_eq!(
        with(Some(UsageProvider::Claude), None)?,
        sorted(vec![fleet.ids["alpha-claude"], fleet.ids["alpha-fail"]])
    );
    assert_eq!(
        with(None, Some(fleet.ids["alpha-codex"]))?,
        vec![fleet.ids["alpha-codex"]]
    );
    assert!(with(None, Some(fleet.ids["beta-claude"]))?.is_empty());
    assert!(with(None, Some(fleet.ids["loner"]))?.is_empty());
    assert!(with(Some(UsageProvider::OpenRouter), None)?.is_empty());
    assert!(
        with(
            Some(UsageProvider::ChatGpt),
            Some(fleet.ids["alpha-claude"])
        )?
        .is_empty()
    );
    Ok(())
}

fn labels(view: &UsageView) -> BTreeMap<Uuid, String> {
    view.accounts()
        .map(|(_, quota)| (quota.id, quota.label.clone()))
        .collect()
}

#[test]
fn concealed_numbers_do_not_change_when_provider_or_account_narrow_the_view() -> Result<()> {
    let fleet = Fleet::new()?;
    fleet
        .registry()?
        .set_dashboard_settings(&DashboardSettings {
            conceal_names: true,
            ..DashboardSettings::default()
        })?;
    for organization in [None, Some("alpha")] {
        let wide = match organization {
            Some(name) => fleet.filter(name)?,
            None => ViewFilter::default(),
        };
        let everything = labels(&fleet.view(&wide)?);
        for provider in [UsageProvider::ChatGpt, UsageProvider::Antigravity] {
            let narrow = fleet.view(&ViewFilter {
                provider: Some(provider),
                ..wide.clone()
            })?;
            assert!(narrow.account_count() > 0);
            for (id, label) in labels(&narrow) {
                assert_eq!(
                    everything.get(&id),
                    Some(&label),
                    "{organization:?} {provider:?}"
                );
            }
        }
        let one = fleet.ids["alpha-codex"];
        let single = fleet.view(&ViewFilter {
            account: Some(one),
            ..wide.clone()
        })?;
        assert_eq!(labels(&single).get(&one), everything.get(&one));
    }
    Ok(())
}

#[test]
fn recovery_commands_inside_an_organization_view_stay_in_the_organization() -> Result<()> {
    let fleet = Fleet::new()?;
    let mut scoped = fleet.view(&fleet.filter("alpha")?)?;
    let account = scoped
        .groups
        .iter_mut()
        .flat_map(|group| &mut group.accounts)
        .find(|account| account.id == fleet.ids["alpha-claude"])
        .ok_or("missing Claude account")?;
    account.notes.push(jackin_usage::view::Note::Balance {
        amount_at_risk_verified: true,
        next_expires_at: None,
        credit_wallet: None,
        parts: Vec::new(),
        key: "prepaidCredits".to_owned(),
        label: "Prepaid".to_owned(),
        amount: 200.0,
        unit: jackin_usage::view::Unit::Money(jackin_usage::view::Currency::USD),
        approx: None,
        expires_at: None,
        observed: Some((jackin_core::Timestamp(NOW.0 - 2 * DAY), account.acquisition)),
    });
    let usage = render::plain(&report(&scoped, &Ctx::new(200), Report::Usage));
    assert!(
        usage.contains("jackin usage refresh --org alpha"),
        "{usage}"
    );
    assert!(!usage.contains("jackin usage refresh or"), "{usage}");
    assert!(usage.contains("jackin usage capture"), "{usage}");
    assert_eq!(
        usage.matches("jackin usage refresh").count(),
        usage.matches("jackin usage refresh --org alpha").count()
    );
    let plain = fleet.view(&ViewFilter::default())?;
    let usage = render::plain(&report(&plain, &Ctx::new(200), Report::Usage));
    assert!(usage.contains("jackin usage capture"), "{usage}");
    assert!(!usage.contains("jackin usage refresh or"), "{usage}");
    assert!(!usage.contains("--org"), "{usage}");
    Ok(())
}
