// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct SchemaProbe {
    pub(crate) schema: u32,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct Document {
    pub(crate) generated_at: i64,
    #[serde(default)]
    pub(crate) accounts: Vec<Account>,
    #[serde(default)]
    pub(crate) spend_first: Vec<SpendFirst>,
    #[serde(default)]
    pub(crate) spend_priority: Vec<Spend>,
    #[serde(default)]
    pub(crate) expected_resets: Vec<ExpectedReset>,
    #[serde(default)]
    pub(crate) providers: Vec<Catalog>,
    pub(crate) summary: Option<Summary>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct Account {
    pub(crate) account: AccountRef,
    #[cfg_attr(test, schemars(with = "crate::model::Acquisition"))]
    pub(crate) acquisition: String,
    #[cfg_attr(test, schemars(with = "crate::model::Freshness"))]
    pub(crate) freshness: String,
    pub(crate) stale: bool,
    pub(crate) fetched_at: Option<i64>,
    pub(crate) expires_at: Option<i64>,
    pub(crate) outcome: Outcome,
    pub(crate) usage: Option<Usage>,
    #[serde(default)]
    pub(crate) observed_resets: Vec<ObservedReset>,
    pub(crate) details: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct ObservedReset {
    pub(crate) window: String,
    pub(crate) name: String,
    #[cfg_attr(test, schemars(with = "crate::model::ResetCause"))]
    pub(crate) cause: String,
    pub(crate) from: i64,
    pub(crate) until: i64,
    pub(crate) used_percent_before: u16,
    pub(crate) used_percent_after: u16,
    pub(crate) returned_percent: u16,
    pub(crate) resets_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct ExpectedReset {
    pub(crate) id: String,
    pub(crate) provider: String,
    #[serde(default)]
    pub(crate) accounts: Vec<String>,
    #[cfg_attr(test, schemars(with = "crate::model::HintKind"))]
    pub(crate) kind: String,
    #[cfg_attr(test, schemars(with = "crate::model::HintForm"))]
    pub(crate) form: String,
    pub(crate) at: i64,
    pub(crate) until: Option<i64>,
    #[cfg_attr(test, schemars(with = "crate::model::HintStatus"))]
    pub(crate) status: String,
    pub(crate) note: Option<String>,
    pub(crate) url: Option<String>,
    pub(crate) created_at: i64,
    pub(crate) zone: Option<String>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct ExpectedMark {
    pub(crate) id: String,
    #[cfg_attr(test, schemars(with = "crate::model::HintKind"))]
    pub(crate) kind: String,
    #[cfg_attr(test, schemars(with = "crate::model::HintForm"))]
    pub(crate) form: String,
    pub(crate) at: i64,
    pub(crate) until: Option<i64>,
    pub(crate) provider_resets_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct AccountRef {
    pub(crate) id: Uuid,
    pub(crate) provider: String,
    #[serde(default)]
    pub(crate) email: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, schemars(with = "Option<crate::model::EmailSource>"))]
    pub(crate) email_source: Option<String>,
    pub(crate) label: String,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Outcome {
    Ok,
    Failed {
        #[cfg_attr(test, schemars(with = "crate::model::FailureKind"))]
        kind: String,
        message: String,
        retry_at: Option<i64>,
        #[cfg_attr(test, schemars(with = "crate::model::Recovery"))]
        recovery: String,
    },
    Skipped {
        #[cfg_attr(test, schemars(with = "crate::model::SkipReason"))]
        reason: String,
        retry_at: Option<i64>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum Num {
    Number(f64),
    Text(String),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum OneOrMany {
    One(i64),
    Many(Vec<i64>),
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct Usage {
    pub(crate) plan: Option<String>,
    #[serde(default)]
    pub(crate) resources: BTreeMap<String, Reading>,
    #[serde(default)]
    pub(crate) resets: Vec<Reset>,
    pub(crate) history: Option<History>,
    pub(crate) period_spend: Option<PeriodSpend>,
    pub(crate) notice: Option<String>,
    #[serde(rename = "extraUsageCap")]
    pub(crate) extra_usage_cap: Option<ExtraUsageCap>,
    pub(crate) activity: Option<Activity>,
    #[cfg_attr(test, schemars(with = "Option<crate::model::KeyType>"))]
    pub(crate) key_type: Option<String>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct ExtraUsageCap {
    pub(crate) limit: f64,
    pub(crate) unit: String,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct Activity {
    pub(crate) expected_days: Option<u32>,
    pub(crate) observed_days: Option<u32>,
    pub(crate) as_of: Option<String>,
    #[serde(default)]
    pub(crate) days: BTreeMap<String, Range>,
    pub(crate) yesterday: Option<Range>,
    #[serde(rename = "prior30Days")]
    pub(crate) prior_30_days: Option<BTreeMap<String, Num>>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Consumption,
    Quota,
    Balance,
    Amount,
    Offer,
}

#[derive(Debug)]
pub(crate) enum Reading {
    Known(Box<Fields>),
    Unknown { kind: String },
}

#[derive(Deserialize)]
struct KindProbe {
    kind: String,
}

struct DistinctKeys;

impl<'de> Visitor<'de> for DistinctKeys {
    type Value = serde_json::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a reading object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut fields = serde_json::Map::new();
        while let Some((key, value)) = map.next_entry::<String, serde_json::Value>()? {
            if fields.insert(key, value).is_some() {
                return Err(A::Error::custom("a reading repeats a key"));
            }
        }
        Ok(serde_json::Value::Object(fields))
    }
}

impl<'de> Deserialize<'de> for Reading {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = deserializer.deserialize_map(DistinctKeys)?;
        let KindProbe { kind } = KindProbe::deserialize(&value).map_err(D::Error::custom)?;
        match Kind::deserialize(serde_json::Value::String(kind.clone())) {
            Ok(_) => Fields::deserialize(value)
                .map(|fields| Reading::Known(Box::new(fields)))
                .map_err(D::Error::custom),
            Err(_) => Ok(Reading::Unknown { kind }),
        }
    }
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct Fields {
    pub(crate) kind: Kind,
    pub(crate) unit: Option<String>,
    pub(crate) used: Option<Num>,
    pub(crate) limit: Option<Num>,
    pub(crate) remaining: Option<Num>,
    pub(crate) available: Option<Num>,
    pub(crate) amount: Option<Num>,
    pub(crate) value: Option<Num>,
    pub(crate) utilization: Option<f64>,
    pub(crate) remaining_percent: Option<f64>,
    pub(crate) base_remaining_percent: Option<f64>,
    pub(crate) remaining_fraction: Option<f64>,
    pub(crate) remaining_ms: Option<i64>,
    pub(crate) boost_permille: Option<i64>,
    pub(crate) starts_at: Option<i64>,
    pub(crate) resets_at: Option<i64>,
    pub(crate) window_seconds: Option<i64>,
    pub(crate) expires_at: Option<OneOrMany>,
    pub(crate) exponent: Option<i32>,
    pub(crate) currency: Option<String>,
    pub(crate) usd: Option<f64>,
    #[cfg_attr(test, schemars(with = "Option<crate::model::Status>"))]
    pub(crate) status: Option<String>,
    #[serde(default)]
    pub(crate) rolled_over: bool,
    pub(crate) state: Option<String>,
    pub(crate) label: Option<String>,
    pub(crate) detail: Option<String>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub(crate) struct Reset {
    pub(crate) kind: Option<String>,
    pub(crate) expires_at: Option<i64>,
    pub(crate) remaining: Option<u32>,
    pub(crate) usable: Option<bool>,
    #[serde(default)]
    pub(crate) clears: Vec<String>,
    pub(crate) gives_back_weekly: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct History {
    pub(crate) counts: Option<Days>,
    pub(crate) credits: Option<Days>,
    #[serde(default)]
    pub(crate) ranges: BTreeMap<String, Range>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct Days {
    #[serde(default)]
    pub(crate) days: BTreeMap<String, Range>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct Range {
    #[serde(rename = "observedDays")]
    pub(crate) observed_days: Option<u32>,
    #[serde(rename = "expectedDays")]
    pub(crate) expected_days: Option<u32>,
    #[serde(default)]
    pub(crate) totals: BTreeMap<String, Num>,
    #[serde(default)]
    pub(crate) by_model: BTreeMap<String, BTreeMap<String, Num>>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub(crate) struct PeriodSpend {
    pub(crate) today: Option<BTreeMap<String, Num>>,
    pub(crate) this_week: Option<BTreeMap<String, Num>>,
    pub(crate) this_month: Option<BTreeMap<String, Num>>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct SpendFirst {
    #[cfg_attr(test, schemars(with = "crate::model::SpendFirstKind"))]
    pub(crate) kind: String,
    pub(crate) provider: String,
    #[cfg_attr(test, schemars(with = "crate::model::SpendFirstSource"))]
    pub(crate) source: String,
    #[cfg_attr(test, schemars(with = "crate::model::SpendFirstPace"))]
    pub(crate) pace: String,
    pub(crate) account_ids: Vec<Uuid>,
    pub(crate) accounts: Vec<String>,
    pub(crate) window: Option<String>,
    pub(crate) window_label: Option<String>,
    pub(crate) reset_scope: Option<String>,
    #[cfg_attr(test, schemars(with = "Option<crate::model::SpendRoute>"))]
    pub(crate) route: Option<String>,
    pub(crate) balance_label: Option<String>,
    pub(crate) claim_after_prior_steps: Option<bool>,
    pub(crate) until: Option<i64>,
    pub(crate) start_by: Option<i64>,
    pub(crate) available_at: Option<i64>,
    pub(crate) target_used_percent: Option<u8>,
    pub(crate) used_percent: Option<f64>,
    pub(crate) required_pct_per_hour: Option<f64>,
    pub(crate) required_rate_from: Option<i64>,
    pub(crate) assumed_pct_per_hour: Option<f64>,
    pub(crate) hint_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct Spend {
    pub(crate) rank: u32,
    pub(crate) parallel_count: u32,
    pub(crate) account_id: Uuid,
    #[cfg_attr(test, schemars(with = "crate::model::SpendRoute"))]
    pub(crate) route: String,
    #[cfg_attr(test, schemars(with = "crate::model::StartState"))]
    pub(crate) start: String,
    pub(crate) start_by: i64,
    pub(crate) available_at: i64,
    #[cfg_attr(test, schemars(with = "crate::model::SpendKind"))]
    pub(crate) kind: String,
    pub(crate) provider: String,
    pub(crate) account: String,
    pub(crate) spendable: String,
    pub(crate) deadline: String,
    pub(crate) deadline_at: i64,
    pub(crate) run: String,
    pub(crate) recommendation: String,
    pub(crate) required_pct_per_hour: Option<f64>,
    #[serde(default)]
    pub(crate) spare: bool,
    #[serde(default)]
    pub(crate) steps: Vec<Step>,
    pub(crate) expected_reset: Option<ExpectedMark>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct Step {
    #[cfg_attr(test, schemars(with = "crate::model::SpendKind"))]
    pub(crate) kind: String,
    pub(crate) spendable: String,
    pub(crate) deadline: String,
    pub(crate) deadline_at: i64,
    pub(crate) recommendation: String,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct Catalog {
    pub(crate) id: String,
    pub(crate) name: String,
    #[cfg_attr(test, schemars(with = "crate::model::CatalogStatus"))]
    pub(crate) status: String,
    pub(crate) account_count: u32,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub(crate) struct Summary {
    pub(crate) total: u32,
    pub(crate) refreshed: u32,
    pub(crate) skipped: u32,
    pub(crate) failed: u32,
    pub(crate) hubs_failed: u32,
}

#[cfg(test)]
mod schema;
