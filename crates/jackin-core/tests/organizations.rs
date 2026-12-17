// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use jackin_core::{
    Clock, Config, ConfigEdit, ConfigError, ConfigStore, HostPath, OrganizationMember,
    OrganizationName, StdFileSystem, Timestamp,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type Fallible<T> = Result<T, Box<dyn std::error::Error>>;
type TestResult = Fallible<()>;

const ONE: Uuid = Uuid::from_u128(0x1111_1111_1111_4111_8111_1111_1111_1111);
const TWO: Uuid = Uuid::from_u128(0x2222_2222_2222_4222_8222_2222_2222_2222);

#[derive(Debug)]
struct Still;

#[async_trait]
impl Clock for Still {
    fn now(&self) -> Timestamp {
        Timestamp(0)
    }

    fn utc_offset_secs(&self) -> i32 {
        0
    }

    async fn sleep(&self, _duration: Duration) {}
}

struct Home {
    _dir: tempfile::TempDir,
    path: HostPath,
    store: ConfigStore,
}

impl Home {
    fn new(text: Option<&str>) -> Fallible<Home> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("jackin").join("config.toml");
        if let Some(text) = text {
            std::fs::create_dir_all(dir.path().join("jackin"))?;
            std::fs::write(&file, text)?;
        }
        let path = HostPath::parse(&file)?;
        let store = ConfigStore::new(
            Arc::new(StdFileSystem::default()),
            Arc::new(Still),
            path.clone(),
        );
        Ok(Home {
            _dir: dir,
            path,
            store,
        })
    }

    async fn apply(&self, edits: Vec<ConfigEdit>) -> Result<Config, ConfigError> {
        self.store.edit(edits, &CancellationToken::new()).await
    }

    async fn reread(&self) -> Fallible<Config> {
        Ok(self.store.load().await?)
    }

    fn file(&self) -> Fallible<String> {
        Ok(std::fs::read_to_string(Path::new(self.path.as_path()))?)
    }
}

fn name(text: &str) -> Fallible<OrganizationName> {
    Ok(OrganizationName::parse(text)?)
}

fn member(text: &str) -> Fallible<OrganizationMember> {
    Ok(OrganizationMember::parse(text)?)
}

fn create(text: &str) -> Fallible<ConfigEdit> {
    Ok(ConfigEdit::AddOrganization(name(text)?))
}

fn assign(org: &str, members: &[&str]) -> Fallible<ConfigEdit> {
    Ok(ConfigEdit::AssignOrganizationMembers {
        organization: name(org)?,
        members: members
            .iter()
            .map(|m| member(m))
            .collect::<Result<_, _>>()?,
    })
}

fn unassign(org: &str, members: &[&str]) -> Fallible<ConfigEdit> {
    Ok(ConfigEdit::UnassignOrganizationMembers {
        organization: name(org)?,
        members: members
            .iter()
            .map(|m| member(m))
            .collect::<Result<_, _>>()?,
    })
}

fn held(config: &Config, org: &str) -> Fallible<Vec<String>> {
    Ok(config
        .organizations()
        .members(&name(org)?)
        .map_or_else(Vec::new, |members| {
            members.iter().map(ToString::to_string).collect()
        }))
}

fn invalid_key(error: &ConfigError) -> Option<&str> {
    match error {
        ConfigError::InvalidValue { key, .. } | ConfigError::UnknownField { key } => Some(key),
        _ => None,
    }
}

const FULL: &str = r#"default_gateway = "g1"

[gateways.g1]
openshell_workspace = "default"
builder = "default"
platform = "linux/arm64"

[organizations.alpha]
accounts = ["alpha@example.com", "11111111-1111-4111-8111-111111111111"]

[organizations.beta]
accounts = []
"#;

#[tokio::test]
async fn organizations_survive_a_load_and_rewrite_of_the_real_file() -> TestResult {
    let home = Home::new(Some(FULL))?;
    let loaded = home.reread().await?;
    assert_eq!(
        held(&loaded, "alpha")?,
        ["alpha@example.com", "11111111-1111-4111-8111-111111111111"]
    );
    assert!(loaded.organizations().contains(&name("beta")?));
    assert!(held(&loaded, "beta")?.is_empty());
    let rewritten = home.apply(Vec::new()).await?;
    assert_eq!(rewritten, loaded);
    assert_eq!(home.reread().await?, loaded);
    let text = home.file()?;
    assert!(
        text.contains("[organizations.beta]\naccounts = []"),
        "{text}"
    );
    assert!(text.contains("default_gateway"), "{text}");
    Ok(())
}

#[tokio::test]
async fn a_config_without_organizations_stays_without_them() -> TestResult {
    let home = Home::new(Some(
        "[gateways.g1]\nopenshell_workspace = \"default\"\nbuilder = \"default\"\nplatform = \"linux/arm64\"\n",
    ))?;
    let config = home.apply(Vec::new()).await?;
    assert!(config.organizations().is_empty());
    assert!(!home.file()?.contains("organizations"));
    Ok(())
}

#[tokio::test]
async fn an_invalid_unknown_or_misnamed_organization_entry_is_refused() -> TestResult {
    let cases = [
        (
            "[organizations.a]\naccounts = [\"not-an-account\"]\n",
            "organizations.a.accounts",
        ),
        (
            "[organizations.a]\naccounts = [7]\n",
            "organizations.a.accounts",
        ),
        (
            "[organizations.a]\naccounts = []\ncolor = \"red\"\n",
            "organizations.a.color",
        ),
        (
            "[organizations.\"bad name\"]\naccounts = []\n",
            "organizations.bad name",
        ),
    ];
    for (text, key) in cases {
        let home = Home::new(Some(text))?;
        let error = home.store.load().await.err().ok_or(text)?;
        assert_eq!(invalid_key(&error), Some(key), "{text}: {error}");
    }
    Ok(())
}

#[tokio::test]
async fn one_member_in_two_organizations_is_refused_naming_both() -> TestResult {
    let home = Home::new(Some(
        "[organizations.a]\naccounts = [\"Shared@Example.com\"]\n[organizations.b]\naccounts = [\"shared@example.com\"]\n",
    ))?;
    let error = home.store.load().await.err().ok_or("loaded")?;
    let text = error.to_string();
    assert!(
        text.contains("organizations.a") && text.contains("organization b"),
        "{text}"
    );
    assert!(text.contains("shared@example.com"), "{text}");
    Ok(())
}

#[tokio::test]
async fn create_rename_and_remove_are_visible_after_a_reread() -> TestResult {
    let home = Home::new(None)?;
    home.apply(vec![create("alpha")?, create("beta")?]).await?;
    home.apply(vec![assign("alpha", &["a@example.com"])?])
        .await?;
    home.apply(vec![ConfigEdit::RenameOrganization {
        from: name("alpha")?,
        to: name("gamma")?,
    }])
    .await?;
    let config = home.reread().await?;
    assert!(!config.organizations().contains(&name("alpha")?));
    assert_eq!(held(&config, "gamma")?, ["a@example.com"]);
    home.apply(vec![ConfigEdit::RemoveOrganization(name("gamma")?)])
        .await?;
    let config = home.reread().await?;
    let names: Vec<String> = config
        .organizations()
        .names()
        .map(ToString::to_string)
        .collect();
    assert_eq!(names, ["beta"]);
    Ok(())
}

#[tokio::test]
async fn assign_moves_a_member_and_repeating_it_changes_nothing() -> TestResult {
    let home = Home::new(None)?;
    home.apply(vec![
        create("alpha")?,
        create("beta")?,
        assign("alpha", &["a@example.com", "keep@example.com"])?,
    ])
    .await?;
    let moved = home
        .apply(vec![assign("beta", &["A@Example.com"])?])
        .await?;
    assert_eq!(held(&moved, "alpha")?, ["keep@example.com"]);
    assert_eq!(held(&moved, "beta")?, ["a@example.com"]);
    let before = home.file()?;
    home.apply(vec![assign("beta", &["a@example.com"])?])
        .await?;
    assert_eq!(home.file()?, before);
    assert_eq!(home.reread().await?, moved);
    Ok(())
}

#[tokio::test]
async fn unassign_removes_a_member_and_ignores_a_non_member() -> TestResult {
    let home = Home::new(None)?;
    home.apply(vec![
        create("alpha")?,
        create("beta")?,
        assign("alpha", &["a@example.com"])?,
        assign("beta", &["b@example.com"])?,
    ])
    .await?;
    home.apply(vec![unassign(
        "alpha",
        &["a@example.com", "b@example.com", "nobody@example.com"],
    )?])
    .await?;
    let config = home.reread().await?;
    assert!(held(&config, "alpha")?.is_empty());
    assert_eq!(held(&config, "beta")?, ["b@example.com"]);
    Ok(())
}

#[tokio::test]
async fn duplicate_names_and_unknown_organizations_are_refused_and_leave_the_file() -> TestResult {
    let home = Home::new(None)?;
    home.apply(vec![create("alpha")?, create("beta")?]).await?;
    let before = home.file()?;
    let duplicate = home
        .apply(vec![create("alpha")?])
        .await
        .err()
        .ok_or("created")?;
    assert!(
        matches!(&duplicate, ConfigError::DuplicateName { kind: "organization", name } if name == "alpha"),
        "{duplicate:?}"
    );
    let onto = home
        .apply(vec![ConfigEdit::RenameOrganization {
            from: name("alpha")?,
            to: name("beta")?,
        }])
        .await
        .err()
        .ok_or("renamed")?;
    assert!(
        matches!(&onto, ConfigError::DuplicateName { name, .. } if name == "beta"),
        "{onto:?}"
    );
    for edit in [
        ConfigEdit::RemoveOrganization(name("ghost")?),
        ConfigEdit::RenameOrganization {
            from: name("ghost")?,
            to: name("fresh")?,
        },
        assign("ghost", &["a@example.com"])?,
        unassign("ghost", &["a@example.com"])?,
    ] {
        let error = home.apply(vec![edit]).await.err().ok_or("edited")?;
        assert!(
            matches!(&error, ConfigError::MissingReference { kind: "organization", name } if name == "ghost"),
            "{error:?}"
        );
    }
    assert_eq!(home.file()?, before);
    Ok(())
}

fn owner(config: &Config, id: Uuid, email: Option<&str>) -> Option<String> {
    config
        .organizations()
        .owner_of(id, email)
        .map(ToString::to_string)
}

#[test]
fn an_email_covers_every_provider_without_regard_to_case() -> TestResult {
    let config = Config::parse("[organizations.a]\naccounts = [\"Mixed.Case@Example.COM\"]\n")?;
    for id in [ONE, TWO, Uuid::from_u128(3)] {
        assert_eq!(
            owner(&config, id, Some("mixed.case@example.com")).as_deref(),
            Some("a")
        );
        assert_eq!(
            owner(&config, id, Some("MIXED.CASE@EXAMPLE.COM")).as_deref(),
            Some("a")
        );
    }
    let scope = config.organizations().scope(&name("a")?).ok_or("scope")?;
    assert!(scope.admits(ONE, Some("mixed.case@example.com")));
    assert_eq!(scope.name().as_str(), "a");
    Ok(())
}

#[test]
fn a_uuid_beats_an_email_held_by_another_organization() -> TestResult {
    let config = Config::parse(&format!(
        "[organizations.a]\naccounts = [\"x@example.com\"]\n[organizations.b]\naccounts = [\"{ONE}\"]\n"
    ))?;
    assert_eq!(
        owner(&config, ONE, Some("x@example.com")).as_deref(),
        Some("b")
    );
    assert_eq!(
        owner(&config, TWO, Some("x@example.com")).as_deref(),
        Some("a")
    );
    let a = config.organizations().scope(&name("a")?).ok_or("a")?;
    let b = config.organizations().scope(&name("b")?).ok_or("b")?;
    assert!(!a.admits(ONE, Some("x@example.com")));
    assert!(b.admits(ONE, Some("x@example.com")));
    assert!(a.admits(TWO, Some("x@example.com")));
    Ok(())
}

#[test]
fn an_email_and_the_uuid_of_the_same_account_in_one_organization_admit_it_once() -> TestResult {
    let config = Config::parse(&format!(
        "[organizations.a]\naccounts = [\"x@example.com\", \"{ONE}\"]\n"
    ))?;
    let scope = config.organizations().scope(&name("a")?).ok_or("a")?;
    assert!(scope.admits(ONE, Some("x@example.com")));
    assert!(scope.admits(ONE, None));
    assert!(scope.admits(TWO, Some("x@example.com")));
    Ok(())
}

#[test]
fn an_account_without_an_email_is_admitted_by_its_uuid_only() -> TestResult {
    let config = Config::parse(&format!(
        "[organizations.a]\naccounts = [\"{ONE}\", \"x@example.com\"]\n"
    ))?;
    let scope = config.organizations().scope(&name("a")?).ok_or("a")?;
    assert!(scope.admits(ONE, None));
    assert!(!scope.admits(TWO, None));
    assert_eq!(owner(&config, TWO, None), None);
    Ok(())
}

#[test]
fn an_email_of_another_organization_or_of_nobody_is_not_admitted() -> TestResult {
    let config = Config::parse(
        "[organizations.a]\naccounts = [\"a@example.com\"]\n[organizations.b]\naccounts = [\"b@example.com\"]\n",
    )?;
    let a = config.organizations().scope(&name("a")?).ok_or("a")?;
    assert!(!a.admits(TWO, Some("b@example.com")));
    assert!(!a.admits(TWO, Some("c@example.com")));
    assert!(config.organizations().scope(&name("ghost")?).is_none());
    Ok(())
}
