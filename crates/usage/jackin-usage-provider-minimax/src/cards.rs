// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::HashSet;

use crate::Region;
use jackin_usage_provider_core::{
    Auth, Bucket, BucketKind, Http, Money, ProviderError, Remaining, json_integer,
};
use serde_json::Value;

const PAGE_SIZE: usize = 20;
const MAX_PAGES: usize = 5;
const REJECTED: &str = "MiniMax rejected the reset card request";
const PRINTABLE: std::ops::RangeInclusive<u8> = 0x20..=0x7e;

#[derive(Debug)]
pub struct ResetCard {
    pub id: String,
    pub source_type: String,
    pub out_biz_no: String,
    pub expires_at: i64,
}

#[must_use]
pub fn reset_cards_url(region: Region) -> &'static str {
    match region {
        Region::China => "https://platform.minimaxi.com/backend/account/reset_card/list",
        Region::Global => "https://platform.minimax.io/backend/account/reset_card/list",
    }
}

#[must_use]
pub fn use_reset_url(region: Region) -> &'static str {
    match region {
        Region::China => "https://platform.minimaxi.com/backend/account/reset_card/use",
        Region::Global => "https://platform.minimax.io/backend/account/reset_card/use",
    }
}

pub async fn fetch_reset_cards(
    http: &Http,
    region: Region,
    token: &str,
    now: i64,
) -> Result<Vec<ResetCard>, ProviderError> {
    let url = reset_cards_url(region);
    let mut cards = Vec::new();
    let mut seen = HashSet::new();
    for page in 1..=MAX_PAGES {
        let target = format!("{url}?page={page}&size={PAGE_SIZE}");
        let body = http.get(&target, Auth::Bearer(token), &[]).await?;
        if body
            .pointer("/base_resp/status_code")
            .and_then(json_integer)
            != Some(0)
        {
            return Err(ProviderError::Decode(REJECTED));
        }
        let listed = body
            .get("total")
            .and_then(json_integer)
            .and_then(|total| usize::try_from(total).ok())
            .ok_or(ProviderError::Decode(REJECTED))?;
        let mut added = 0;
        for card in body
            .get("cards")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let parsed = parse_card(card)?;
            if seen.insert(parsed.id.clone()) {
                cards.push(parsed);
                added += 1;
            }
        }
        if added == 0 || cards.len() >= listed {
            break;
        }
    }
    cards.retain(|card| card.expires_at > now);
    cards.sort_by(|a, b| (a.expires_at, a.id.as_str()).cmp(&(b.expires_at, b.id.as_str())));
    Ok(cards)
}

fn parse_card(card: &Value) -> Result<ResetCard, ProviderError> {
    let invalid = || ProviderError::Decode(REJECTED);
    let id = card
        .get("card_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(invalid)?;
    let source_type = card
        .get("source_type")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)?;
    let out_biz_no = card
        .get("out_biz_no")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| PRINTABLE.contains(&b)))
        .ok_or_else(invalid)?;
    let expires_at = card
        .get("expire_time")
        .and_then(json_integer)
        .ok_or_else(invalid)?
        / 1000;
    Ok(ResetCard {
        id: id.to_owned(),
        source_type: source_type.to_owned(),
        out_biz_no: out_biz_no.to_owned(),
        expires_at,
    })
}

#[must_use]
pub fn reset_bucket(cards: &[ResetCard]) -> Option<Bucket> {
    let earliest = cards.first()?.expires_at;
    let count = i64::try_from(cards.len()).ok()?;
    let resets = Money::new(count, 0, "resets")?;
    Some(
        Bucket::named(BucketKind::Other, "full resets")
            .left(Some(Remaining::Amount(resets)))
            .resets(Some(earliest)),
    )
}
