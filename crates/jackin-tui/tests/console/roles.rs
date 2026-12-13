// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::Path;

use jackin_console::backend::Effect;
use jackin_core::{ConfigEdit, HostPath, RoleManifest, RoleName, RoleSource, WorkspaceName};
use jackin_testkit::{RoleFixture, TestResult, guard};

use super::support::Lab;

#[tokio::test]
async fn check_lists_every_finding_in_one_pass() -> TestResult {
    guard(async {
        let mut lab = Lab::open().await?;
        let broken = lab.add_role("broken").await?;
        broken.remove("Dockerfile").await?;
        broken.remove("policy.yaml").await?;
        lab.reopen().await?;
        lab.console.keys("R v")?;
        lab.console.settle().await?;
        let status = lab.console.status_line();
        assert_eq!(status, "Role broken: 2 errors");
        lab.console.keys("down v")?;
        lab.console.settle().await?;
        assert_eq!(lab.console.status_line(), "Role sentinel: check passed");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn removing_a_role_in_use_shows_the_core_message() -> TestResult {
    guard(async {
        let mut lab = Lab::open().await?;
        lab.edit(vec![ConfigEdit::SetWorkspaceDefaultRole {
            workspace: WorkspaceName::parse("platform-backend")?,
            role: Some(RoleName::parse("sentinel")?),
        }])
        .await?;
        lab.console.keys("R d right enter")?;
        lab.console.settle().await?;
        let screen = lab.console.screen();
        assert!(
            screen.contains("role sentinel is still referenced by the default role of workspace platform-backend"),
            "{screen}"
        );
        assert!(lab.config().await?.role(&RoleName::parse("sentinel")?).is_some());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn add_registers_a_path_role_by_its_manifest_name() -> TestResult {
    guard(async {
        let mut lab = Lab::open().await?;
        let fresh = RoleFixture::new("fresh")?;
        fresh.commit().await?;
        let bad = lab.code.join("alpha");
        let before = lab.console.config_text().await?;
        for location in [bad.display().to_string(), "/nonexistent/role".to_owned()] {
            lab.perform(Effect::AddRole { location }).await?;
            assert_eq!(lab.console.config_text().await?, before);
        }
        lab.perform(Effect::AddRole {
            location: fresh.root().as_path().display().to_string(),
        })
        .await?;
        let config = lab.config().await?;
        let added = config.role(&RoleName::parse("fresh")?).ok_or("role")?;
        assert_eq!(added.source, RoleSource::Path(fresh.root().clone()));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn saving_the_manifest_rewrites_only_the_edited_fields() -> TestResult {
    guard(async {
        let mut lab = Lab::open().await?;
        let record = lab
            .world()
            .surfaces
            .roles
            .as_ref()
            .and_then(|admin| admin.role("sentinel"))
            .cloned()
            .ok_or("role")?;
        let base = record.manifest.clone()?;
        let mut doc = base.clone();
        doc.docker = true;
        doc.codex_model = Some("glm-5.3".to_owned());
        lab.perform(Effect::SaveRole {
            role: "sentinel".to_owned(),
            base: Box::new(base.clone()),
            doc: Box::new(doc),
        })
        .await?;
        let root = lab.rig.loaded.root().as_path().join("jackin.role.toml");
        let manifest = RoleManifest::parse(&std::fs::read_to_string(root)?)?;
        assert!(manifest.docker.enabled);
        assert_eq!(
            manifest
                .agents
                .get(&jackin_core::Agent::Codex)
                .and_then(|s| s.model.as_ref())
                .map(|m| m.as_str().to_owned()),
            Some("glm-5.3".to_owned())
        );
        assert_eq!(manifest.hooks.setup.map(|p| p.to_string()), base.hook_setup);
        assert_eq!(manifest.env.len(), base.env.len());
        Ok(())
    })
    .await
}

fn sentinel_docs(
    lab: &mut Lab,
) -> Result<
    (
        jackin_console::domain::role::RoleManifestDoc,
        std::path::PathBuf,
    ),
    Box<dyn std::error::Error>,
> {
    let record = lab
        .world()
        .surfaces
        .roles
        .as_ref()
        .and_then(|admin| admin.role("sentinel"))
        .cloned()
        .ok_or("role")?;
    let base = record.manifest.clone()?;
    Ok((
        base,
        lab.rig.loaded.root().as_path().join("jackin.role.toml"),
    ))
}

#[tokio::test]
async fn two_saves_of_one_manifest_keep_both_edits() -> TestResult {
    guard(async {
        let mut lab = Lab::open().await?;
        let (base, file) = sentinel_docs(&mut lab)?;
        let mut docker = base.clone();
        docker.docker = true;
        let mut model = base.clone();
        model.codex_model = Some("glm-5.3".to_owned());
        for edited in [&docker, &model] {
            lab.world().perform(Effect::SaveRole {
                role: "sentinel".to_owned(),
                base: Box::new(base.clone()),
                doc: Box::new(edited.clone()),
            });
        }
        lab.console.settle().await?;
        let manifest = RoleManifest::parse(&std::fs::read_to_string(file)?)?;
        assert!(manifest.docker.enabled);
        assert_eq!(
            manifest
                .agents
                .get(&jackin_core::Agent::Codex)
                .and_then(|s| s.model.as_ref())
                .map(|m| m.as_str().to_owned()),
            Some("glm-5.3".to_owned())
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_manifest_save_holds_a_manifest_named_lock_in_the_config_directory() -> TestResult {
    guard(async {
        let mut lab = Lab::open().await?;
        let (base, _) = sentinel_docs(&mut lab)?;
        let mut doc = base.clone();
        doc.docker = true;
        lab.perform(Effect::SaveRole {
            role: "sentinel".to_owned(),
            base: Box::new(base),
            doc: Box::new(doc),
        })
        .await?;
        let dir = lab
            .console
            .config()
            .path()
            .as_path()
            .parent()
            .ok_or("config directory")?
            .to_owned();
        let locks: Vec<String> = std::fs::read_dir(dir)?
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect();
        let is_key = |text: &str| text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit());
        let role_locks = locks
            .iter()
            .filter(|name| {
                name.strip_prefix("jackin.role.")
                    .and_then(|rest| rest.strip_suffix(".lock"))
                    .is_some_and(is_key)
            })
            .count();
        let bare_locks = locks
            .iter()
            .filter(|name| name.strip_suffix(".lock").is_some_and(is_key))
            .count();
        assert_eq!((role_locks, bare_locks), (1, 0), "{locks:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_linked_manifest_is_neither_shown_nor_saved_through() -> TestResult {
    guard(async {
        let mut lab = Lab::open().await?;
        let (base, file) = sentinel_docs(&mut lab)?;
        let elsewhere = lab.code.join("elsewhere.toml");
        let text = std::fs::read_to_string(&file)?;
        std::fs::write(&elsewhere, &text)?;
        std::fs::remove_file(&file)?;
        std::os::unix::fs::symlink(&elsewhere, &file)?;
        lab.reopen().await?;
        let record = lab
            .world()
            .surfaces
            .roles
            .as_ref()
            .and_then(|admin| admin.role("sentinel"))
            .cloned()
            .ok_or("role")?;
        assert!(record.manifest.is_err(), "{:?}", record.manifest);
        let mut doc = base.clone();
        doc.docker = !base.docker;
        lab.perform(Effect::SaveRole {
            role: "sentinel".to_owned(),
            base: Box::new(base),
            doc: Box::new(doc),
        })
        .await?;
        assert_eq!(std::fs::read_to_string(&elsewhere)?, text);
        Ok(())
    })
    .await
}

async fn edited_check(
    lab: &mut Lab,
    to_field: &str,
    text: &str,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    lab.step("R e").await?;
    if !to_field.is_empty() {
        lab.step(to_field).await?;
        lab.console.type_text(text);
        lab.console.settle().await?;
        lab.step("enter").await?;
    }
    lab.step("F5").await?;
    Ok((lab.console.status_line(), lab.console.screen()))
}

const DOCKERFILE: &str = "enter tab";
const POLICY: &str = "enter tab tab tab";
const SETUP: &str = "] enter";
const PREFLIGHT: &str = "] enter tab tab";

#[tokio::test]
async fn check_reports_what_is_wrong_with_the_edited_manifest_not_the_saved_one() -> TestResult {
    guard(async {
        let rows = [
            (
                DOCKERFILE,
                "Missing.Dockerfile",
                "missing file Missing.Dockerfile",
            ),
            (DOCKERFILE, "Bad.Dockerfile", "the Dockerfile has no stages"),
            (
                POLICY,
                "missing-policy.yaml",
                "missing file missing-policy.yaml",
            ),
            (SETUP, "hooks/missing.sh", "missing file hooks/missing.sh"),
            (
                PREFLIGHT,
                "hooks/missing.sh",
                "missing file hooks/missing.sh",
            ),
            (DOCKERFILE, "dir//Dockerfile", "empty segment"),
            (POLICY, "dir//policy.yaml", "empty segment"),
            (SETUP, "hooks//setup.sh", "empty segment"),
            (PREFLIGHT, "hooks//setup.sh", "empty segment"),
        ];
        for (field, text, finding) in rows {
            let mut lab = Lab::open().await?;
            let root = lab.rig.loaded.root().as_path().to_path_buf();
            tokio::fs::write(root.join("Bad.Dockerfile"), "RUN true\n").await?;
            let manifest = tokio::fs::read(root.join("jackin.role.toml")).await?;
            let (status, screen) = edited_check(&mut lab, field, text).await?;
            assert_eq!(status, "1 error", "{field}: {text}: {screen}");
            assert!(screen.contains(finding), "{text}: {screen}");
            assert!(!screen.contains("Check passed"), "{text}: {screen}");
            assert_eq!(
                tokio::fs::read(root.join("jackin.role.toml")).await?,
                manifest
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn check_passes_a_manifest_that_was_not_edited() -> TestResult {
    guard(async {
        let mut lab = Lab::open().await?;
        let (status, screen) = edited_check(&mut lab, "", "").await?;
        assert_eq!(status, "Check passed", "{screen}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn check_passes_an_edit_that_points_at_a_good_file_when_the_saved_file_is_gone() -> TestResult
{
    guard(async {
        let mut lab = Lab::open().await?;
        let root = lab.rig.loaded.root().as_path().to_path_buf();
        tokio::fs::copy(root.join("Dockerfile"), root.join("Alt.Dockerfile")).await?;
        tokio::fs::remove_file(root.join("Dockerfile")).await?;
        let (status, screen) = edited_check(&mut lab, DOCKERFILE, "Alt.Dockerfile").await?;
        assert_eq!(status, "Check passed", "{screen}");
        Ok(())
    })
    .await
}

const REFRESH_WINDOW_SECS: u64 = 12;

#[tokio::test]
async fn a_check_that_sees_the_manifest_change_is_discarded_and_re_run() -> TestResult {
    guard(async {
        let mut lab = Lab::open().await?;
        lab.console.keys("R")?;
        lab.console.settle().await?;
        let file = HostPath::resolve(Path::new("jackin.role.toml"), lab.rig.loaded.root())?;
        let original = tokio::fs::read_to_string(file.as_path()).await?;
        let changed = format!("{original}\n[env.SWAPPED]\ndefault = \"mid-check\"\n");
        lab.rig
            .world
            .rewrite_fs_after_read(file.clone(), changed.into_bytes());
        lab.console.keys("v")?;
        lab.console.settle().await?;
        let status = lab.console.status_line();
        assert!(
            status.contains("changed while it was checked"),
            "the check of a manifest that changed under it reported {status}"
        );
        tokio::fs::write(file.as_path(), original).await?;
        lab.console.keys("v")?;
        lab.console.settle().await?;
        assert_eq!(lab.console.status_line(), "Role sentinel: check passed");
        Ok(())
    })
    .await
}

type Failure = Box<dyn std::error::Error>;

async fn after_refresh(lab: &mut Lab) -> TestResult {
    for _ in 0..REFRESH_WINDOW_SECS {
        lab.console.elapse(1);
        lab.console.tick(1);
        lab.console.settle().await?;
    }
    Ok(())
}

fn record(lab: &mut Lab, name: &str) -> Result<jackin_console::domain::role::RoleRecord, Failure> {
    lab.world()
        .surfaces
        .roles
        .as_ref()
        .and_then(|admin| admin.role(name))
        .cloned()
        .ok_or_else(|| format!("no role {name}").into())
}

fn docker(lab: &mut Lab, name: &str) -> Result<Option<bool>, Failure> {
    Ok(record(lab, name)?.manifest.ok().map(|doc| doc.docker))
}

fn check_state_is_done(lab: &mut Lab, name: &str) -> Result<bool, Failure> {
    Ok(matches!(
        record(lab, name)?.check,
        jackin_console::domain::role::RoleCheckState::Done(_)
    ))
}

fn check_state_is_unchecked(lab: &mut Lab, name: &str) -> Result<bool, Failure> {
    Ok(matches!(
        record(lab, name)?.check,
        jackin_console::domain::role::RoleCheckState::Unchecked
    ))
}

async fn edit_manifest(root: &HostPath, enabled: bool) -> TestResult {
    let file = root.as_path().join("jackin.role.toml");
    let text = tokio::fs::read_to_string(&file).await?;
    let (from, to) = if enabled {
        ("enabled = false", "enabled = true")
    } else {
        ("enabled = true", "enabled = false")
    };
    let edited = text.replace(from, to);
    assert_ne!(edited, text);
    tokio::fs::write(&file, edited).await?;
    Ok(())
}

#[tokio::test]
async fn a_local_role_manifest_edited_outside_the_console_shows_after_a_refresh() -> TestResult {
    guard(async {
        let mut lab = Lab::open().await?;
        let other = lab.add_role("other").await?;
        lab.reopen().await?;
        assert_eq!(docker(&mut lab, "sentinel")?, Some(false));
        let sentinel_root = lab.rig.loaded.root().clone();

        edit_manifest(&sentinel_root, true).await?;
        after_refresh(&mut lab).await?;
        assert_eq!(docker(&mut lab, "sentinel")?, Some(true));
        assert_eq!(docker(&mut lab, "other")?, Some(false));

        let file = sentinel_root.as_path().join("jackin.role.toml");
        let good = tokio::fs::read(&file).await?;
        tokio::fs::write(&file, b"not [ valid").await?;
        after_refresh(&mut lab).await?;
        let broken = record(&mut lab, "sentinel")?;
        assert!(
            matches!(&broken.manifest, Err(text) if !text.is_empty()),
            "{:?}",
            broken.manifest
        );
        assert_eq!(docker(&mut lab, "other")?, Some(false));

        tokio::fs::write(&file, good).await?;
        after_refresh(&mut lab).await?;
        assert_eq!(docker(&mut lab, "sentinel")?, Some(true));
        assert_eq!(docker(&mut lab, "other")?, Some(false));
        drop(other);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_manifest_edited_outside_the_console_clears_only_its_own_check() -> TestResult {
    guard(async {
        let mut lab = Lab::open().await?;
        let other = lab.add_role("other").await?;
        lab.reopen().await?;
        lab.console.keys("R v")?;
        lab.console.settle().await?;
        assert_eq!(lab.console.status_line(), "Role other: check passed");
        lab.console.keys("down v")?;
        lab.console.settle().await?;
        assert_eq!(lab.console.status_line(), "Role sentinel: check passed");
        assert!(check_state_is_done(&mut lab, "other")?);
        assert!(check_state_is_done(&mut lab, "sentinel")?);

        let file = lab.rig.loaded.root().as_path().join("jackin.role.toml");
        let same = tokio::fs::read(&file).await?;
        tokio::fs::write(&file, same).await?;
        edit_manifest(other.root(), true).await?;
        after_refresh(&mut lab).await?;
        assert_eq!(docker(&mut lab, "other")?, Some(true));
        assert!(
            check_state_is_unchecked(&mut lab, "other")?,
            "the check of the edited manifest stayed"
        );
        assert!(
            check_state_is_done(&mut lab, "sentinel")?,
            "a manifest rewritten with the same bytes lost its check"
        );
        assert_eq!(docker(&mut lab, "sentinel")?, Some(false));

        edit_manifest(lab.rig.loaded.root(), true).await?;
        after_refresh(&mut lab).await?;
        assert_eq!(docker(&mut lab, "sentinel")?, Some(true));
        assert!(
            check_state_is_unchecked(&mut lab, "sentinel")?,
            "the check of the old manifest stayed"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_manifest_that_becomes_invalid_outside_the_console_clears_its_check() -> TestResult {
    guard(async {
        let mut lab = Lab::open().await?;
        lab.console.keys("R v")?;
        lab.console.settle().await?;
        assert!(check_state_is_done(&mut lab, "sentinel")?);

        let file = lab.rig.loaded.root().as_path().join("jackin.role.toml");
        tokio::fs::write(&file, b"not [ valid").await?;
        after_refresh(&mut lab).await?;
        let broken = record(&mut lab, "sentinel")?;
        assert!(broken.manifest.is_err(), "{:?}", broken.manifest);
        assert!(check_state_is_unchecked(&mut lab, "sentinel")?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_role_repointed_to_an_equal_manifest_loses_the_check_of_the_old_source() -> TestResult {
    guard(async {
        let mut lab = Lab::open().await?;
        let _twin = lab.add_role("twin").await?;
        lab.reopen().await?;
        lab.console.keys("R v")?;
        lab.console.settle().await?;
        lab.console.keys("down v")?;
        lab.console.settle().await?;
        assert_eq!(lab.console.status_line(), "Role twin: check passed");
        assert!(check_state_is_done(&mut lab, "twin")?);

        let moved = RoleFixture::new("twin")?;
        moved.commit().await?;
        moved.remove("Dockerfile").await?;
        lab.edit(vec![
            ConfigEdit::RemoveRole(RoleName::parse("twin")?),
            ConfigEdit::AddRole {
                name: RoleName::parse("twin")?,
                source: RoleSource::Path(moved.root().clone()),
            },
        ])
        .await?;
        after_refresh(&mut lab).await?;
        assert!(
            check_state_is_unchecked(&mut lab, "twin")?,
            "the check of the old source stayed"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_local_role_manifest_deleted_and_restored_outside_the_console_follows_the_file()
-> TestResult {
    guard(async {
        let mut lab = Lab::open().await?;
        let other = lab.add_role("other").await?;
        lab.reopen().await?;
        lab.console.keys("R v")?;
        lab.console.settle().await?;
        lab.console.keys("down v")?;
        lab.console.settle().await?;
        assert!(check_state_is_done(&mut lab, "sentinel")?);
        assert_eq!(docker(&mut lab, "sentinel")?, Some(false));

        let root = lab.rig.loaded.root().clone();
        let file = root.as_path().join("jackin.role.toml");
        let original = tokio::fs::read_to_string(&file).await?;
        let restored = original.replace("enabled = false", "enabled = true");
        assert_ne!(restored, original);

        tokio::fs::remove_file(&file).await?;
        after_refresh(&mut lab).await?;
        let gone = record(&mut lab, "sentinel")?;
        assert!(
            matches!(&gone.manifest, Err(text) if !text.is_empty()),
            "a missing manifest kept its stale document: {:?}",
            gone.manifest
        );
        assert!(check_state_is_unchecked(&mut lab, "sentinel")?);
        assert_eq!(docker(&mut lab, "other")?, Some(false));

        tokio::fs::write(&file, restored).await?;
        after_refresh(&mut lab).await?;
        assert_eq!(docker(&mut lab, "sentinel")?, Some(true));
        assert_eq!(docker(&mut lab, "other")?, Some(false));
        drop(other);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_git_sourced_role_stays_cached_while_local_roles_are_reread_on_refresh() -> TestResult {
    guard(async {
        let mut lab = Lab::open().await?;
        let remote = RoleFixture::new("remote")?;
        remote.commit().await?;
        let url = "https://example.invalid/remote.git";
        tokio::fs::write(
            lab.rig.world.home().as_path().join(".gitconfig"),
            format!(
                "[url \"file://{}\"]\n\tinsteadOf = {url}\n",
                remote.root().as_path().display()
            ),
        )
        .await?;
        lab.edit(vec![ConfigEdit::AddRole {
            name: RoleName::parse("remote")?,
            source: RoleSource::Git {
                url: jackin_core::RoleUrl::parse(url)?,
                rev: None,
            },
        }])
        .await?;
        lab.reopen().await?;
        after_refresh(&mut lab).await?;
        assert_eq!(docker(&mut lab, "remote")?, Some(false));
        assert_eq!(docker(&mut lab, "sentinel")?, Some(false));

        edit_manifest(remote.root(), true).await?;
        let status = tokio::process::Command::new("/usr/bin/git")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .arg("-C")
            .arg(remote.root().as_path())
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-q",
                "-a",
                "-m",
                "enable docker",
            ])
            .status()
            .await?;
        assert!(status.success());
        edit_manifest(lab.rig.loaded.root(), true).await?;
        after_refresh(&mut lab).await?;
        assert_eq!(docker(&mut lab, "sentinel")?, Some(true));
        assert_eq!(
            docker(&mut lab, "remote")?,
            Some(false),
            "a refresh re-read the remote role"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_check_running_while_the_manifest_changes_does_not_restore_its_stale_result() -> TestResult
{
    guard(async {
        let mut lab = Lab::open().await?;
        let twin = lab.add_role("twin").await?;
        lab.reopen().await?;
        lab.console.keys("R v")?;
        lab.console.settle().await?;
        assert!(check_state_is_unchecked(&mut lab, "twin")?);

        let hold = lab.rig.world.hold_read("Dockerfile");
        lab.console.keys("down v")?;
        for _ in 0..500 {
            if hold.has_arrived() {
                break;
            }
            lab.console.pump(1).await;
        }
        assert!(hold.has_arrived(), "the check never reached its inspection");

        let manifest_reads = |lab: &Lab| lab.rig.world.reads_of(twin.root(), "jackin.role.toml");
        let before = manifest_reads(&lab);
        edit_manifest(twin.root(), true).await?;
        for _ in 0..500 {
            if manifest_reads(&lab) > before + 1 {
                break;
            }
            lab.console.elapse(1);
            lab.console.tick(1);
            lab.console.pump(2).await;
        }
        assert!(
            manifest_reads(&lab) > before + 1,
            "the refresh never reloaded the edited role while the check was parked"
        );
        hold.release();
        lab.console.settle().await?;
        after_refresh(&mut lab).await?;

        assert!(
            check_state_is_unchecked(&mut lab, "twin")?,
            "the result of the check that read the old manifest was restored"
        );
        Ok(())
    })
    .await
}
