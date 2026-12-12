// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::{sync::Arc, time::Duration};

use jackin_core::{Clock, Secret};
use jackin_testkit::{FakeClock, MemoryVault, closed_endpoints};
use jackin_usage::accounts::{
    AccountRegistry, ConnectionError, CredentialVault, CredentialVersion, UsageProvider,
};
use jackin_usage::onboarding::{
    LoginError, LoginPrompt, OwnedLogin, receive_antigravity_statusline,
};
use serde_json::json;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    Result,
    stalled_store::{slot_holding, wait_for_stalled_read},
};

fn offline(
    path: &std::path::Path,
    clock: Arc<FakeClock>,
) -> (OwnedLogin, Arc<dyn CredentialVault>) {
    let vault: Arc<dyn CredentialVault> = Arc::new(MemoryVault::default());
    let service = OwnedLogin::new(
        path.to_path_buf(),
        closed_endpoints(),
        clock,
        Arc::clone(&vault),
    );
    (service, vault)
}

fn update(service: &OwnedLogin, email: &str, plan: Option<&str>, at: i64) -> Result<bool> {
    let input = json!({"product":"antigravity","email":email,"plan_tier":plan,"quota":{"3p-weekly":{"remaining_fraction":0.05}}});
    Ok(receive_antigravity_statusline(
        service.database(),
        &serde_json::to_vec(&input)?,
        at,
        MemoryVault::shared(),
    )?)
}

async fn begin(
    service: &OwnedLogin,
    email: &str,
    replace: Option<Uuid>,
    cancel: &CancellationToken,
) -> Result<tokio::task::JoinHandle<std::result::Result<Uuid, LoginError>>> {
    let service = service.clone();
    let token = cancel.clone();
    let (send, mut prompts) = tokio::sync::mpsc::channel(2);
    let task = tokio::spawn(async move {
        service
            .connect_antigravity_statusline(replace, send, &token)
            .await
    });
    accept_enrollment_prompt(email, &mut prompts).await?;
    Ok(task)
}

async fn accept_enrollment_prompt(
    email: &str,
    prompts: &mut tokio::sync::mpsc::Receiver<LoginPrompt>,
) -> Result<()> {
    let Some(LoginPrompt::Field { reply, .. }) = prompts.recv().await else {
        return Err("missing email prompt".into());
    };
    reply
        .send(Secret::new(email.into()))
        .map_err(|_| "closed prompt")?;
    let Some(LoginPrompt::AntigravityStatusLine { command }) = prompts.recv().await else {
        return Err("missing status-line command".into());
    };
    assert!(command.contains("usage antigravity-statusline"));
    Ok(())
}

#[tokio::test]
async fn a_stored_statusline_report_is_not_a_network_refresh() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("usage/accounts.sqlite3");
    let clock = Arc::new(FakeClock::new());
    let observed = clock.now().0;
    let (service, vault) = offline(&path, clock);
    let cancel = CancellationToken::new();
    let email = "cached@example.com";
    let pending = begin(&service, email, None, &cancel).await?;
    assert!(update(&service, email, Some("ultra"), observed)?);
    let id = pending.await??;
    let db = AccountRegistry::with_vault(&path, Arc::clone(&vault))?;
    let account = db
        .list()?
        .into_iter()
        .find(|row| row.id == id)
        .ok_or("missing account")?;
    let before = db
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .ok_or("missing snapshot")?;
    let manual = service.refresh(&account, &cancel).await;
    let scheduled = service.refresh_if_due(&account, false, &cancel).await;
    for result in [&manual, &scheduled] {
        let error = result
            .as_ref()
            .expect_err("a stored report is not a network refresh");
        let text = error.to_string();
        assert!(
            !text.contains("last report"),
            "the stored report must not be presented as a new reading"
        );
    }
    let after = db
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .ok_or("missing snapshot")?;
    assert_eq!(before.1, after.1);
    assert_eq!(before.2, after.2);
    assert!(db.failure(id)?.is_none());
    assert_eq!(after.1, Some(observed));
    Ok(())
}

#[tokio::test]
async fn only_opted_in_reports_create_and_update_accounts() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("usage/accounts.sqlite3");
    let clock = Arc::new(FakeClock::new());
    let now = clock.now().0;
    let (service, vault) = offline(&path, clock);
    let first = "first@example.com";
    let second = "second@example.com";
    assert!(!update(&service, first, None, now)?);
    assert!(!path.exists());
    let cancel = CancellationToken::new();
    let pending = begin(&service, first, None, &cancel).await?;
    assert!(!update(&service, second, None, now)?);
    cancel.cancel();
    assert!(matches!(pending.await?, Err(LoginError::Cancelled)));
    let mut db = AccountRegistry::with_vault(&path, Arc::clone(&vault))?;
    assert!(db.list()?.is_empty());
    assert!(!update(&service, first, None, now + 1)?);

    let cancel = CancellationToken::new();
    let a = begin(&service, first, None, &cancel).await?;
    let b = begin(&service, second, None, &cancel).await?;
    assert!(!update(&service, first, None, now + 601)?);
    assert!(update(&service, second, Some("pro"), now)?);
    assert!(update(&service, "FIRST@example.com", Some("ultra"), now)?);
    let id = a.await??;
    let other = b.await??;
    assert_ne!(id, other);
    db.rename(id, "Personal")?;
    assert!(update(&service, first, None, now + 10)?);
    assert!(!update(&service, first, Some("pro"), now + 1)?);
    let row = db
        .list()?
        .into_iter()
        .find(|a| a.id == id)
        .ok_or("missing account")?;
    let refresh = service.refresh(&row, &cancel).await;
    let Err(LoginError::NotDirect) = &refresh else {
        return Err("expected a status-line refusal".into());
    };
    let text = LoginError::NotDirect.to_string();
    assert!(text.contains("status-line hook"), "{text}");
    assert!(!text.contains("no direct sign-in"), "{text}");
    let (account, at, snapshot) = db
        .snapshots()?
        .into_iter()
        .find(|(a, _, _)| a.id == id)
        .ok_or("missing snapshot")?;
    assert_eq!(account.label, "Personal");
    assert_eq!(at, Some(now + 10));
    assert_eq!(snapshot.ok_or("empty snapshot")?["plan"], "Google AI Ultra");
    let reconnect = begin(&service, first, Some(id), &cancel).await?;
    db.remove(id)?;
    assert!(!update(&service, first, None, now + 20)?);
    assert!(matches!(
        reconnect.await?,
        Err(LoginError::Store(ConnectionError::Changed))
    ));
    assert!(!update(&service, first, None, now + 21)?);
    assert_eq!(db.list()?.len(), 1);
    assert_eq!(db.list()?[0].id, other);
    Ok(())
}

#[tokio::test]
async fn untouched_antigravity_sessions_hide_their_future_reset_and_pace() -> Result<()> {
    use jackin_usage::dashboard::{Dashboard, DashboardMemory, DashboardSettings};
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("usage/accounts.sqlite3");
    let clock = Arc::new(FakeClock::new());
    let now = clock.now().0;
    let (service, _) = offline(&path, clock);
    let email = "viewer@example.com";
    let pending = begin(&service, email, None, &CancellationToken::new()).await?;
    assert!(update(&service, email, None, now)?);
    let account = pending.await??;
    let mut registry = super::db(&path, &Arc::new(super::Vault::default()))?;
    let settings = DashboardSettings {
        pace_marks: true,
        ..Default::default()
    };
    registry.set_dashboard_settings(&settings)?;

    let other = registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Claude,
        None,
        "Other",
        &super::scoped("other"),
        &super::bytes("fixture"),
    )?;
    for (id, metric, period, fraction, offset, shows_reset, shows_pace) in [
        (account, "gemini-5h", 18_000, 1.0, 3600, false, false),
        (account, "3p-5h", 18_000, 1.0, 3600, false, false),
        (account, "gemini-5h", 18_000, 0.99965, 3600, true, true),
        (account, "gemini-weekly", 604_800, 1.0, 3600, true, true),
        (account, "3p-5h", 18_000, 1.0, -1, true, false),
        (other, "session", 18_000, 1.0, 3600, true, true),
    ] {
        let at = now + offset;
        let body = json!({"resources":{metric:{
            "kind":"quota","unit":"percent","remaining_fraction":fraction,
            "window_seconds":period,"resets_at":at
        }}});
        registry.put_snapshot(id, registry.version(id)?, now, &body)?;
        let board = Dashboard::load(&registry, &mut DashboardMemory::default(), now)?;
        let row = board
            .all
            .iter()
            .find(|r| r.account == Some(id))
            .ok_or("missing row")?;
        assert_eq!(
            row.reset.is_some(),
            shows_reset,
            "{metric} {fraction} {offset}"
        );
        assert_eq!(
            row.pace_mark.is_some(),
            shows_pace,
            "{metric} {fraction} {offset}"
        );
        let export = board.redacted_export();
        assert!(
            export["rows"]
                .as_array()
                .ok_or("missing rows")?
                .iter()
                .any(|r| r["provider"] == row.provider.to_string() && r["reset"] == at)
        );
        let snapshot = registry
            .snapshots()?
            .into_iter()
            .find(|r| r.0.id == id)
            .ok_or("missing snapshot")?;
        let details = serde_json::to_value(jackin_usage::export::details_account(
            snapshot,
            0,
            &settings,
            None,
            jackin_core::Timestamp(now),
        ))?;
        assert_eq!(details["usage"]["resources"][metric]["resets_at"], at);
        let lines: Vec<String> = serde_json::from_value(details["details"].clone())?;
        assert_eq!(
            lines.iter().any(|line| line.starts_with("Reset · ")),
            shows_reset
        );
    }
    Ok(())
}

#[tokio::test]
async fn account_summary_surfaces_a_limiting_fourth_window_and_counts_visible_extras() -> Result<()>
{
    use jackin_usage::accounts::AccountPreferences;
    use jackin_usage::presentation;

    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("usage/accounts.sqlite3");
    let clock = Arc::new(FakeClock::new());
    let now = clock.now().0;
    let (service, vault) = offline(&path, clock);
    let email = "viewer@example.com";
    let pending = begin(&service, email, None, &CancellationToken::new()).await?;
    assert!(update(&service, email, None, now)?);
    let account = pending.await??;
    let registry = AccountRegistry::with_vault(&path, Arc::clone(&vault))?;
    registry.put_snapshot(
        account,
        registry.version(account)?,
        now,
        &json!({"resources": {
            "gemini-5h": {"kind":"quota", "remaining_percent":99},
            "gemini-weekly": {"kind":"quota", "remaining_percent":95},
            "gemini-argon-wtu-weekly": {"kind":"quota", "remaining_percent":68},
            "3p-5h": {"kind":"quota", "remaining_percent":97},
            "3p-weekly": {"kind":"quota", "remaining_percent":0.5},
        }}),
    )?;
    let mut prefs = AccountPreferences::default();
    prefs.hidden.insert("gemini-argon-wtu-weekly".into());
    registry.set_preferences(account, &prefs)?;
    let entry = presentation::entries(&service)?
        .pop()
        .ok_or("Antigravity account missing")?;
    assert_eq!(
        entry.summary,
        [
            "hook · updated <1m ago",
            "Weekly 5% used · reset not reported",
            "Claude Weekly >99% used · reset not reported",
        ]
    );
    Ok(())
}

fn oauth(email: &str) -> jackin_usage::accounts::CandidateIdentity {
    jackin_usage::accounts::CandidateIdentity::OAuth(Some(email.to_owned()))
}

pub(super) async fn statusline_account(
    service: &OwnedLogin,
    email: &str,
    now: i64,
) -> Result<Uuid> {
    let cancel = CancellationToken::new();
    let pending = begin(service, email, None, &cancel).await?;
    assert!(update(service, email, Some("ultra"), now)?);
    Ok(pending.await??)
}

#[tokio::test]
async fn direct_sign_in_for_a_status_line_google_account_is_a_duplicate() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("usage/accounts.sqlite3");
    let clock = Arc::new(FakeClock::new());
    let now = clock.now().0;
    let (service, _) = offline(&path, clock);
    statusline_account(&service, "me@example.com", now).await?;
    let vault = Arc::new(super::Vault::default());
    let mut registry = super::db(&path, &vault)?;
    let error = registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Antigravity,
        None,
        "Direct",
        &oauth("Me@Example.com"),
        &super::bytes("grant"),
    );
    assert!(
        matches!(error, Err(ConnectionError::DuplicateStatusline)),
        "{error:?}"
    );
    let text = ConnectionError::DuplicateStatusline.to_string();
    assert!(text.contains("status line"), "{text}");
    assert_eq!(registry.list()?.len(), 1);
    registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Antigravity,
        None,
        "Other",
        &oauth("other@example.com"),
        &super::bytes("grant"),
    )?;
    assert_eq!(registry.list()?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn direct_sign_in_can_replace_a_status_line_account_of_the_same_google_account() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("usage/accounts.sqlite3");
    let clock = Arc::new(FakeClock::new());
    let now = clock.now().0;
    let (service, _) = offline(&path, clock);
    let id = statusline_account(&service, "me@example.com", now).await?;
    let vault = Arc::new(super::Vault::default());
    let mut registry = super::db(&path, &vault)?;
    let version = registry.version(id)?;
    registry.replace(
        &jackin_core::CriticalWrite::begin(),
        id,
        version,
        &oauth("me@example.com"),
        None,
        &super::bytes("grant"),
    )?;
    assert_eq!(registry.list()?.len(), 1);
    assert_eq!(registry.credential(id)?.1.expose(), b"grant");
    let error = registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Antigravity,
        None,
        "Again",
        &oauth("me@example.com"),
        &super::bytes("grant"),
    );
    assert!(matches!(error, Err(ConnectionError::Duplicate)));
    assert!(!update(&service, "me@example.com", None, now + 1)?);
    Ok(())
}

fn sharing(
    path: &std::path::Path,
    clock: Arc<FakeClock>,
    vault: &Arc<dyn CredentialVault>,
) -> OwnedLogin {
    OwnedLogin::new(
        path.to_path_buf(),
        closed_endpoints(),
        clock,
        Arc::clone(vault),
    )
}

fn direct_row(
    path: &std::path::Path,
    vault: &Arc<dyn CredentialVault>,
    label: &str,
) -> Result<(AccountRegistry, Uuid)> {
    let mut registry = AccountRegistry::with_vault(path, Arc::clone(vault))?;
    let id = registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Antigravity,
        None,
        label,
        &oauth("me@example.com"),
        &super::bytes("grant"),
    )?;
    Ok((registry, id))
}

struct HeldVaultRead(Arc<super::Vault>);

impl Drop for HeldVaultRead {
    fn drop(&mut self) {
        self.0.release_stalled_reads();
    }
}

struct HeldEnrollment {
    service: OwnedLogin,
    cancel: CancellationToken,
    id: Uuid,
    old_version: CredentialVersion,
    release: HeldVaultRead,
    result: oneshot::Receiver<std::result::Result<Uuid, LoginError>>,
    task: tokio::task::JoinHandle<()>,
}

async fn hold_enrollment_read(path: &std::path::Path) -> Result<HeldEnrollment> {
    let fake = Arc::new(super::Vault::default());
    let vault: Arc<dyn CredentialVault> = Arc::<super::Vault>::clone(&fake);
    let (registry, id) = direct_row(path, &vault, "Work")?;
    let old_slot = slot_holding(&fake, b"grant")?;
    vault.delete(old_slot)?;
    let old_version = registry.version(id)?;
    let clock = Arc::new(FakeClock::new());
    let now = clock.now().0;
    let service = sharing(path, clock, &vault).with_store_wait(Duration::from_secs(15));
    let cancel = CancellationToken::new();
    let (send, mut prompts) = tokio::sync::mpsc::channel(2);
    let (completed, result) = oneshot::channel();
    let worker = service.clone();
    let token = cancel.clone();
    let task = tokio::task::spawn_blocking(move || {
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => {
                let outcome =
                    runtime.block_on(worker.connect_antigravity_statusline(None, send, &token));
                let _completed = completed.send(outcome);
            }
            Err(error) => {
                let _completed = completed.send(Err(ConnectionError::from(error).into()));
            }
        }
    });
    accept_enrollment_prompt("me@example.com", &mut prompts).await?;
    fake.stall_reads_of(old_slot);
    let release = HeldVaultRead(Arc::clone(&fake));
    assert!(update(&service, "me@example.com", None, now)?);
    wait_for_stalled_read(&fake)?;
    Ok(HeldEnrollment {
        service,
        cancel,
        id,
        old_version,
        release,
        result,
        task,
    })
}

#[tokio::test]
async fn status_line_cannot_convert_a_direct_slot_rotated_during_its_read() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("usage/accounts.sqlite3");
    let HeldEnrollment {
        service,
        id,
        old_version,
        release,
        result,
        task,
        ..
    } = hold_enrollment_read(&path).await?;
    let writer = service.clone();
    let mut rotation = tokio::task::spawn_blocking(move || {
        writer.open_registry()?.rotate(
            &jackin_core::CriticalWrite::begin(),
            id,
            old_version,
            &super::bytes("renewed"),
        )
    });
    let while_held = tokio::time::timeout(Duration::from_secs(3), &mut rotation).await;
    drop(release);
    let outcome = result.await?;
    task.await?;
    let Ok(rotated) = while_held else {
        let _result = rotation.await;
        return Err("direct rotation waited for the status-line vault read".into());
    };
    let new_version = rotated??;
    assert_ne!(new_version, old_version);
    assert!(matches!(
        outcome,
        Err(LoginError::Store(ConnectionError::Changed))
    ));
    let registry = service.open_registry()?;
    assert_eq!(
        registry
            .list()?
            .into_iter()
            .find(|row| row.id == id)
            .ok_or("missing account")?
            .acquisition,
        jackin_usage::AcquisitionMode::PolledApi
    );
    let (version, contents) = registry.credential(id)?;
    assert_eq!(version, new_version);
    assert_eq!(contents.expose(), b"renewed");
    assert!(!update(&service, "me@example.com", None, service.now().0)?);
    Ok(())
}

#[tokio::test]
async fn cancelling_status_line_during_its_vault_read_cannot_publish() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("usage/accounts.sqlite3");
    let HeldEnrollment {
        service,
        cancel,
        id,
        old_version,
        release,
        mut result,
        task,
    } = hold_enrollment_read(&path).await?;
    cancel.cancel();
    let while_held = tokio::time::timeout(Duration::from_secs(3), &mut result).await;
    drop(release);
    task.await?;
    let Ok(outcome) = while_held else {
        return Err("status-line cancellation waited for the vault read".into());
    };
    assert!(matches!(outcome?, Err(LoginError::Cancelled)));
    let registry = service.open_registry()?;
    assert_eq!(registry.version(id)?, old_version);
    assert_eq!(
        registry
            .list()?
            .into_iter()
            .find(|row| row.id == id)
            .ok_or("missing account")?
            .acquisition,
        jackin_usage::AcquisitionMode::PolledApi
    );
    assert!(!update(&service, "me@example.com", None, service.now().0)?);
    Ok(())
}

#[tokio::test]
async fn status_line_enrollment_for_a_direct_google_account_with_a_credential_is_a_duplicate()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("usage/accounts.sqlite3");
    let clock = Arc::new(FakeClock::new());
    let vault: Arc<dyn CredentialVault> = Arc::new(MemoryVault::default());
    let (registry, _) = direct_row(&path, &vault, "Direct")?;
    let service = sharing(&path, clock, &vault);
    let (send, mut prompts) = tokio::sync::mpsc::channel(2);
    let cancel = CancellationToken::new();
    let task = {
        let service = service.clone();
        tokio::spawn(async move {
            service
                .connect_antigravity_statusline(None, send, &cancel)
                .await
        })
    };
    let Some(LoginPrompt::Field { reply, .. }) = prompts.recv().await else {
        return Err("missing email prompt".into());
    };
    reply
        .send(Secret::new("ME@example.com".into()))
        .map_err(|_| "closed prompt")?;
    assert!(matches!(
        task.await?,
        Err(LoginError::Store(ConnectionError::DuplicateDirect))
    ));
    assert_eq!(registry.list()?.len(), 1);
    assert_eq!(
        registry.list()?.remove(0).acquisition,
        jackin_usage::AcquisitionMode::PolledApi
    );
    Ok(())
}

#[tokio::test]
async fn status_line_enrollment_replaces_a_direct_row_whose_credential_is_missing() -> Result<()> {
    use jackin_usage::accounts::AccountPreferences;

    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("usage/accounts.sqlite3");
    let clock = Arc::new(FakeClock::new());
    let now = clock.now().0;
    let vault: Arc<dyn CredentialVault> = Arc::new(MemoryVault::default());
    let (registry, id) = direct_row(&path, &vault, "Work")?;
    let mut prefs = AccountPreferences::default();
    prefs.hidden.insert("3p-5h".into());
    registry.set_preferences(id, &prefs)?;
    let emptied: Arc<dyn CredentialVault> = Arc::new(MemoryVault::default());
    let service = sharing(&path, clock, &emptied);
    let cancel = CancellationToken::new();
    let pending = begin(&service, "ME@example.com", None, &cancel).await?;
    assert!(update(&service, "me@example.com", Some("ultra"), now)?);
    assert_eq!(pending.await??, id);
    let rows = registry.list()?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, id);
    assert_eq!(rows[0].label, "Work");
    assert_eq!(rows[0].preferences, prefs);
    assert_eq!(
        rows[0].acquisition,
        jackin_usage::AcquisitionMode::PushStatusLine
    );
    assert!(matches!(
        registry.credential(id),
        Err(ConnectionError::CredentialKind)
    ));
    assert!(update(&service, "me@example.com", Some("ultra"), now + 60)?);
    let stored = registry
        .snapshots()?
        .into_iter()
        .find(|row| row.0.id == id)
        .ok_or("missing snapshot")?;
    assert_eq!(stored.1, Some(now + 60));
    let reading = stored.2.ok_or("missing reading")?;
    assert_eq!(
        reading["resources"]["3p-weekly"]["remaining_fraction"],
        0.05
    );
    Ok(())
}

#[tokio::test]
async fn direct_sign_in_cannot_convert_a_status_line_row_to_another_google_account() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("usage/accounts.sqlite3");
    let clock = Arc::new(FakeClock::new());
    let now = clock.now().0;
    let (service, _) = offline(&path, clock);
    let id = statusline_account(&service, "me@example.com", now).await?;
    let vault = Arc::new(super::Vault::default());
    let mut registry = super::db(&path, &vault)?;
    let version = registry.version(id)?;
    let error = registry.replace(
        &jackin_core::CriticalWrite::begin(),
        id,
        version,
        &oauth("other@example.com"),
        None,
        &super::bytes("grant"),
    );
    assert!(
        matches!(error, Err(ConnectionError::DifferentIdentity)),
        "{error:?}"
    );
    assert_eq!(
        registry.list()?.remove(0).acquisition,
        jackin_usage::AcquisitionMode::PushStatusLine
    );
    let kept = registry.list()?.remove(0);
    assert_eq!(
        kept.email
            .as_ref()
            .map(jackin_usage::accounts::Email::as_str),
        Some("me@example.com")
    );
    assert_eq!(kept.label, "");
    let version = registry.version(id)?;
    registry.replace(
        &jackin_core::CriticalWrite::begin(),
        id,
        version,
        &oauth("ME@example.com"),
        None,
        &super::bytes("grant"),
    )?;
    assert_eq!(
        registry.list()?.remove(0).acquisition,
        jackin_usage::AcquisitionMode::PolledApi
    );
    Ok(())
}

#[tokio::test]
async fn an_amount_only_status_line_bucket_shows_the_amount_without_a_percent() -> Result<()> {
    use jackin_usage::dashboard::{Dashboard, DashboardMemory};

    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("usage/accounts.sqlite3");
    let clock = Arc::new(FakeClock::new());
    let now = clock.now().0;
    let (service, vault) = offline(&path, clock);
    let email = "amount@example.com";
    let pending = begin(&service, email, None, &CancellationToken::new()).await?;
    let input = json!({"product":"antigravity","email":email,"quota":{"gemini-5h":{"remaining_amount":42}}});
    assert!(receive_antigravity_statusline(
        &path,
        &serde_json::to_vec(&input)?,
        now,
        MemoryVault::shared(),
    )?);
    let id = pending.await??;
    let registry = AccountRegistry::with_vault(&path, Arc::clone(&vault))?;
    let board = Dashboard::load(&registry, &mut DashboardMemory::default(), now)?;
    let row = board
        .all
        .iter()
        .find(|row| row.account == Some(id))
        .ok_or("missing row")?;
    assert_eq!(row.metric_label, "Session");
    assert_eq!(row.value, "42 count");
    assert!(!row.value.contains('%'));
    Ok(())
}

#[tokio::test]
async fn receive_statusline_updates_account_when_fetched_at_is_null_and_skips_older_reports()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("usage/accounts.sqlite3");
    let clock = Arc::new(FakeClock::new());
    let now = clock.now().0;
    let (service, vault) = offline(&path, clock);
    let email = "null-fetched@example.com";
    let id = statusline_account(&service, email, now).await?;
    let conn = rusqlite::Connection::open(&path)?;
    conn.execute(
        "UPDATE accounts SET fetched_at = NULL, snapshot = NULL WHERE id = ?1",
        [id.to_string()],
    )?;
    drop(conn);

    let fresh = json!({"product":"antigravity","email":email,"quota":{"gemini-5h":{"remaining_fraction":0.75}}});
    assert!(receive_antigravity_statusline(
        &path,
        &serde_json::to_vec(&fresh)?,
        now + 10,
        Arc::clone(&vault),
    )?);
    let registry = AccountRegistry::with_vault(&path, Arc::clone(&vault))?;
    let (_, fetched, snapshot) = registry
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .ok_or("missing account")?;
    assert_eq!(fetched, Some(now + 10));
    assert!(snapshot.is_some());

    let stale = json!({"product":"antigravity","email":email,"quota":{"gemini-5h":{"remaining_fraction":0.25}}});
    assert!(!receive_antigravity_statusline(
        &path,
        &serde_json::to_vec(&stale)?,
        now + 5,
        Arc::clone(&vault),
    )?);
    let registry = AccountRegistry::with_vault(&path, vault)?;
    let (_, fetched_after, _) = registry
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .ok_or("missing account")?;
    assert_eq!(fetched_after, Some(now + 10));
    Ok(())
}

fn seed_pre_email_statusline_db(
    path: &std::path::Path,
    existing_email: Option<(&str, &str)>,
    enrolled_email: Option<&str>,
    now: i64,
) -> Result<Option<Uuid>> {
    use std::os::unix::fs::PermissionsExt;

    let dir = path.parent().ok_or("missing parent")?;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let conn = rusqlite::Connection::open(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    conn.execute_batch(
        "CREATE TABLE accounts (
            id TEXT PRIMARY KEY, provider TEXT NOT NULL, label TEXT NOT NULL DEFAULT '',
            kind TEXT NOT NULL, identity TEXT, slot TEXT UNIQUE NOT NULL, position INTEGER NOT NULL,
            preferences TEXT NOT NULL DEFAULT '{}', fetched_at INTEGER, snapshot TEXT,
            UNIQUE(provider, kind, identity)
        );
        CREATE TABLE antigravity_enrollments (
            ticket TEXT PRIMARY KEY, email TEXT UNIQUE NOT NULL, expires INTEGER NOT NULL,
            fetched_at INTEGER, snapshot TEXT
        );
        CREATE TABLE refresh_failures (
            id TEXT PRIMARY KEY, slot TEXT NOT NULL, kind TEXT NOT NULL, failures INTEGER NOT NULL,
            retry_at INTEGER NOT NULL, message TEXT NOT NULL, failed_at INTEGER
        );",
    )?;
    let existing_id = if let Some((identity, label)) = existing_email {
        let id = Uuid::new_v4();
        conn.execute(
            "INSERT INTO accounts(id,provider,label,kind,identity,slot,position,fetched_at,snapshot)
             VALUES (?1,'antigravity',?2,'statusline',?3,?1,0,?4,?5)",
            rusqlite::params![id.to_string(), label, identity, now - 60, "{}"],
        )?;
        Some(id)
    } else {
        None
    };
    if let Some(email) = enrolled_email {
        conn.execute(
            "INSERT INTO antigravity_enrollments(ticket,email,expires) VALUES (?1,?2,?3)",
            rusqlite::params![Uuid::new_v4().to_string(), email, now + 600],
        )?;
    }
    Ok(existing_id)
}

#[test]
fn receive_statusline_migrates_pre_email_database_for_enrollments_and_existing_accounts()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let now = 1_795_534_620;
    let vault = MemoryVault::shared();

    let unknown_path = tmp.path().join("unknown/accounts.sqlite3");
    seed_pre_email_statusline_db(&unknown_path, None, Some("enrolled@example.com"), now)?;
    let unknown_payload = json!({
        "product": "antigravity",
        "email": "unknown@example.com",
        "quota": {"gemini-5h": {"remaining_fraction": 0.5}},
    });
    assert!(!receive_antigravity_statusline(
        &unknown_path,
        &serde_json::to_vec(&unknown_payload)?,
        now,
        Arc::clone(&vault),
    )?);

    let enrolled_path = tmp.path().join("enrolled/accounts.sqlite3");
    let existing_id = seed_pre_email_statusline_db(
        &enrolled_path,
        Some(("existing@example.com", "Existing@Example.com")),
        Some("enrolled@example.com"),
        now,
    )?
    .ok_or("missing existing id")?;
    let enrolled_payload = json!({
        "product": "antigravity",
        "email": "enrolled@example.com",
        "quota": {"gemini-5h": {"remaining_fraction": 0.8}},
    });
    assert!(receive_antigravity_statusline(
        &enrolled_path,
        &serde_json::to_vec(&enrolled_payload)?,
        now,
        Arc::clone(&vault),
    )?);
    assert!(!receive_antigravity_statusline(
        &enrolled_path,
        &serde_json::to_vec(&enrolled_payload)?,
        now - 1,
        Arc::clone(&vault),
    )?);
    let ro = AccountRegistry::open_read_only_with_vault(&enrolled_path, Arc::clone(&vault))?
        .ok_or("missing migrated db")?;
    let snaps = ro.snapshots()?;
    let (migrated, _, _) = snaps
        .iter()
        .find(|(row, _, _)| row.id == existing_id)
        .ok_or("missing existing row")?;
    assert_eq!(
        migrated
            .email
            .as_ref()
            .map(jackin_usage::accounts::Email::as_str),
        Some("existing@example.com")
    );
    assert_eq!(
        migrated.email_source,
        Some(jackin_usage::accounts::EmailSource::Provider)
    );
    assert_eq!(migrated.label, "");

    let direct_path = tmp.path().join("direct/accounts.sqlite3");
    let direct_id = seed_pre_email_statusline_db(
        &direct_path,
        Some(("direct-hook@example.com", "Direct-Hook@Example.com")),
        None,
        now,
    )?
    .ok_or("missing direct id")?;
    let direct_payload = json!({
        "product": "antigravity",
        "email": "direct-hook@example.com",
        "quota": {"gemini-5h": {"remaining_fraction": 0.9}},
    });
    assert!(receive_antigravity_statusline(
        &direct_path,
        &serde_json::to_vec(&direct_payload)?,
        now + 10,
        Arc::clone(&vault),
    )?);
    let ro_direct = AccountRegistry::open_read_only_with_vault(&direct_path, vault)?
        .ok_or("missing direct db")?;
    let direct_snaps = ro_direct.snapshots()?;
    let (updated, fetched, snapshot) = direct_snaps
        .iter()
        .find(|(row, _, _)| row.id == direct_id)
        .ok_or("missing updated direct row")?;
    assert_eq!(
        updated
            .email
            .as_ref()
            .map(jackin_usage::accounts::Email::as_str),
        Some("direct-hook@example.com")
    );
    assert_eq!(
        updated.email_source,
        Some(jackin_usage::accounts::EmailSource::Provider)
    );
    assert_eq!(updated.label, "");
    assert_eq!(*fetched, Some(now + 10));
    assert!(snapshot.is_some());
    Ok(())
}
