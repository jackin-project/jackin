// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};

use jackin_core::{
    Config, ConfigEdit, ConfigError, Hint, HintBaseline, HintId, HintKind, HintNote, HintRange,
    HintTime, HintUrl, HintZone, OrganizationName, Provider, Timestamp, WindowBaseline,
};
use uuid::Uuid;

type Fallible<T> = Result<T, Box<dyn std::error::Error>>;
type TestResult = Fallible<()>;

const ONE: Uuid = Uuid::from_u128(0x1111_1111_1111_4111_8111_1111_1111_1111);
const TWO: Uuid = Uuid::from_u128(0x2222_2222_2222_4222_8222_2222_2222_2222);
const T: Timestamp = Timestamp(1_797_724_800);
const CREATED: Timestamp = Timestamp(1_797_658_860);

fn hint(time: HintTime) -> Hint {
    Hint {
        provider: Provider::Codex,
        accounts: BTreeSet::from([ONE, TWO]),
        time,
        zone: None,
        kind: HintKind::Unknown,
        note: None,
        url: None,
        created_at: CREATED,
        observed: BTreeMap::new(),
    }
}

fn full_hint(time: HintTime) -> Fallible<Hint> {
    let observed = HintBaseline {
        ready_resets: BTreeMap::from([(Timestamp(T.0 + 86_400), 2)]),
        windows: BTreeMap::from([
            (
                "general/weekly".to_owned(),
                WindowBaseline::new(4_200, Some(Timestamp(T.0 + 200_000))),
            ),
            ("weekly".to_owned(), WindowBaseline::new(100, None)),
        ]),
    };
    Ok(Hint {
        zone: Some(HintZone::parse("America/Los_Angeles")?),
        kind: HintKind::Refill,
        note: Some(HintNote::parse("Reset \"landing\" tomorrow by 4pm PST")?),
        url: Some(HintUrl::parse(
            "https://x.com/thsottiaux/status/2134162240869916889",
        )?),
        observed: BTreeMap::from([(ONE, observed), (TWO, HintBaseline::default())]),
        ..hint(time)
    })
}

#[test]
fn hints_round_trip_through_the_rendered_config_in_every_form() -> TestResult {
    let range = HintRange::new(T, Timestamp(T.0 + 3_600)).ok_or("range")?;
    let cases = [
        ("at", full_hint(HintTime::At(T))?),
        ("by", full_hint(HintTime::By(T))?),
        ("between", full_hint(HintTime::Between(range))?),
        ("around", full_hint(HintTime::Around(T))?),
        ("bare", hint(HintTime::By(Timestamp(100)))),
    ];
    let mut config = Config::empty();
    for (name, value) in &cases {
        config.apply(ConfigEdit::AddHint {
            id: HintId::parse(name)?,
            hint: Box::new(value.clone()),
        })?;
    }
    let parsed = Config::parse(&config.render())?;
    for (name, value) in &cases {
        assert_eq!(
            parsed.hints().get(&HintId::parse(name)?),
            Some(value),
            "{name}: {}",
            config.render()
        );
    }
    assert_eq!(parsed, config);
    Ok(())
}

const VALID: &str = r#"[hints.one]
provider = "codex"
accounts = ["11111111-1111-4111-8111-111111111111"]
by = "2026-12-20T00:00:00Z"
kind = "unknown"
created_at = "2026-12-19T05:41:00Z"
"#;

#[test]
fn a_malformed_hint_table_is_rejected() -> TestResult {
    assert_eq!(Config::parse(VALID)?.hints().iter().count(), 1);
    let cases = [
        (
            "two time keys",
            "by = ",
            "at = \"2026-12-20T00:00:00Z\"\nby = ",
        ),
        ("no time key", "by = \"2026-12-20T00:00:00Z\"\n", ""),
        (
            "unknown key",
            "kind = \"unknown\"",
            "kind = \"unknown\"\nextra = 1",
        ),
        ("bad kind", "\"unknown\"", "\"maybe\""),
        ("offset time", "00:00:00Z\"\nkind", "00:00:00+07:00\"\nkind"),
        ("impossible date", "2026-12-20T", "2026-02-30T"),
        (
            "reversed range",
            "by = \"2026-12-20T00:00:00Z\"",
            "between = [\"2026-12-21T00:00:00Z\", \"2026-12-20T00:00:00Z\"]",
        ),
        (
            "no accounts",
            "[\"11111111-1111-4111-8111-111111111111\"]",
            "[]",
        ),
        ("unknown provider", "\"codex\"", "\"openai\""),
    ];
    for (name, from, to) in cases {
        let text = VALID.replacen(from, to, 1);
        assert_ne!(text, VALID, "{name}: the case changes nothing");
        assert!(
            matches!(
                Config::parse(&text),
                Err(ConfigError::InvalidValue { .. }
                    | ConfigError::UnknownField { .. }
                    | ConfigError::MissingField { .. })
            ),
            "{name}: {:?}",
            Config::parse(&text)
        );
    }
    Ok(())
}

#[test]
fn hint_edits_refuse_a_duplicate_or_unknown_id_and_keep_other_tables() -> TestResult {
    let mut config = Config::empty();
    let organization = OrganizationName::parse("alpha")?;
    config.apply(ConfigEdit::AddOrganization(organization.clone()))?;
    let id = HintId::parse("3f9a1c2e")?;
    config.apply(ConfigEdit::AddHint {
        id: id.clone(),
        hint: Box::new(hint(HintTime::By(T))),
    })?;
    let duplicate = config.apply(ConfigEdit::AddHint {
        id: id.clone(),
        hint: Box::new(hint(HintTime::At(T))),
    });
    assert!(
        matches!(duplicate, Err(ConfigError::DuplicateName { .. })),
        "{duplicate:?}"
    );
    assert_eq!(
        config.hints().get(&id).map(|hint| hint.time),
        Some(HintTime::By(T))
    );
    config.apply(ConfigEdit::RemoveHint(id.clone()))?;
    assert!(config.hints().is_empty());
    assert!(config.organizations().contains(&organization));
    let missing = config.apply(ConfigEdit::RemoveHint(id));
    assert!(
        matches!(missing, Err(ConfigError::MissingReference { .. })),
        "{missing:?}"
    );
    Ok(())
}
