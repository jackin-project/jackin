// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage_client::{ClientError, Label, Reading, Snapshot, decode_snapshot};

const USAGE: &str = include_str!("fixtures/usage.json");
const ACCOUNT_LABEL: &str = "user1@example.com";
const SPEND_LABEL: &str = "user6@example.com";
const OFFER_LABEL: &str = "Free trial upgrade";
const UNNAMED: &str = "(unnamed)";

fn decoded(account: &str, spend: &str, offer: &str) -> Result<Snapshot, ClientError> {
    let json = |text: &str| serde_json::Value::String(text.to_owned()).to_string();
    let document = USAGE
        .replace(&json(ACCOUNT_LABEL), &json(account))
        .replace(&json(SPEND_LABEL), &json(spend))
        .replace(&json(OFFER_LABEL), &json(offer));
    decode_snapshot(document.as_bytes())
}

fn offer_labels(snapshot: &Snapshot) -> Vec<Option<String>> {
    snapshot
        .accounts
        .iter()
        .filter_map(|account| account.usage.as_ref())
        .flat_map(|usage| &usage.resources)
        .filter_map(|resource| match &resource.reading {
            Reading::Offer(offer) => Some(offer.label.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_decoded_label_with_invisible_characters_shows_them_as_replacements() -> Result<(), ClientError>
{
    let snapshot = decoded("a\u{202e}b\u{200b}c\u{3164}d", "x\u{2800}y", "o\u{feff}k")?;
    let first = &snapshot.accounts[0];
    assert_eq!(first.label, "a\u{fffd}b\u{fffd}c\u{fffd}d");
    assert!(
        snapshot
            .spend_priority
            .iter()
            .any(|row| row.account_label == "x\u{fffd}y")
    );
    assert!(offer_labels(&snapshot).contains(&Some("o\u{fffd}k".to_owned())));
    Ok(())
}

#[test]
fn a_decoded_label_that_renders_blank_is_unnamed_and_a_blank_offer_label_is_absent()
-> Result<(), ClientError> {
    for blank in [
        " ",
        "\u{3164}",
        "\u{2800}\u{2800}",
        "\u{115f}\u{1160}\u{ffa0}",
        "\u{200b}",
        " \u{00a0}\u{2003} ",
        "\u{200d}",
        "\u{fe0f}",
        "\u{034f}",
        "\u{180b}",
        "\u{e0100}",
        " \u{200d}\u{fe0f}\u{034f} ",
    ] {
        let snapshot = decoded(blank, blank, blank)?;
        assert_eq!(snapshot.accounts[0].label, UNNAMED, "{blank:?}");
        assert!(
            snapshot
                .spend_priority
                .iter()
                .any(|row| row.account_label == UNNAMED),
            "{blank:?}"
        );
        assert!(offer_labels(&snapshot).contains(&None), "{blank:?}");
    }
    Ok(())
}

#[test]
fn an_ordinary_decoded_label_is_unchanged_including_emoji_sequences() -> Result<(), ClientError> {
    let family = "\u{1f468}\u{200d}\u{1f469}\u{fe0f} Café 東京";
    let snapshot = decoded(family, family, family)?;
    assert_eq!(snapshot.accounts[0].label, family);
    assert!(offer_labels(&snapshot).contains(&Some(family.to_owned())));
    Ok(())
}

#[test]
fn typed_and_decoded_labels_agree_on_what_is_hidden() -> Result<(), ClientError> {
    for text in [
        "a\u{3164}b",
        "a\u{2800}b",
        "a\u{115f}b",
        "a\u{1160}b",
        "a\u{ffa0}b",
        "a\u{200b}b",
        "a\u{202e}b",
        "a\u{2028}b",
        "a\u{85}b",
        "a\tb",
    ] {
        assert!(Label::parse(text).is_err(), "{text:?}");
        let snapshot = decoded(text, SPEND_LABEL, OFFER_LABEL)?;
        let shown = &snapshot.accounts[0].label;
        assert!(shown.contains('\u{fffd}'), "{text:?} -> {shown:?}");
    }
    for blank in [
        "",
        " ",
        "   ",
        "\u{3164}",
        "\u{2800}",
        " \u{00a0} ",
        "\u{200b}",
        "\u{200d}",
        "\u{fe0f}",
        "\u{034f}",
        "\u{180b}",
        "\u{e0100}",
        " \u{200d}\u{fe0f}\u{034f} ",
    ] {
        assert!(Label::parse(blank).is_err(), "{blank:?}");
    }
    Ok(())
}

#[test]
fn typed_labels_with_a_visible_part_are_accepted() {
    for text in ["a b", " x ", "東京"] {
        assert!(Label::parse(text).is_ok(), "{text:?}");
    }
}
