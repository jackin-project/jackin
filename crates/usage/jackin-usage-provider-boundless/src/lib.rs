// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage_provider_core::{
    Auth, Bucket, BucketKind, Decimal, Exact, Http, Money, ProviderError, Remaining,
    parse_iso_epoch,
};

const US_BASE: &str = "https://api.inference.boundless.network";
const EU_BASE: &str = "https://api.eu.inference.boundless.network";
const BILLING_PREFIX: &str = "sk-bill-";
const QUOTA_PATH: &str = "/v1/quota";
const CREDITS_PATH: &str = "/v1/credits";
const INVALID_QUOTA: &str = "invalid Boundless quota response";
const INVALID_CREDITS: &str = "invalid Boundless credits response";
const INVALID_PERCENT: &str = "invalid Boundless quota percentage";
const INVALID_RENEWAL: &str = "invalid Boundless plan renewal time";
pub const FALLBACK_WINDOW_ID: &str = "window";
pub const FALLBACK_WINDOW_LABEL: &str = "Unlimited refill";
const MAX_MINOR: u64 = 9_007_199_254_740_992;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    Us,
    Eu,
}

impl Region {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Us => "us",
            Self::Eu => "eu",
        }
    }

    pub const fn api_url(self) -> &'static str {
        match self {
            Self::Us => US_BASE,
            Self::Eu => EU_BASE,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub id: String,
    pub label: String,
    pub used_percent: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuotaAccount {
    pub label: Option<String>,
    pub windows: Vec<Window>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub name: Option<String>,
    pub status: Option<String>,
    pub period_end: Option<i64>,
    pub overage: Option<bool>,
    pub team_credits: Option<Decimal>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Credits {
    pub balance: Decimal,
    pub currency: String,
    pub plan: Option<Plan>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    pub accounts: Vec<QuotaAccount>,
    pub credits: Credits,
}

pub async fn read(http: &Http, region: Region, key: &str) -> Result<Usage, ProviderError> {
    if key.starts_with(BILLING_PREFIX) {
        return Err(ProviderError::Unsupported(
            "Boundless billing keys cannot read usage; use an inference key",
        ));
    }
    let base = region.api_url();
    let quota = http
        .get_exact(&format!("{base}{QUOTA_PATH}"), Auth::Bearer(key), &[])
        .await?;
    let accounts = parse_quota(&quota)?;
    let credits = http
        .get_exact(&format!("{base}{CREDITS_PATH}"), Auth::Bearer(key), &[])
        .await?;
    let credits = parse_credits(&credits)?;
    Ok(Usage { accounts, credits })
}

pub async fn fetch(http: &Http, region: Region, key: &str) -> Result<Vec<Bucket>, ProviderError> {
    read(http, region, key).await?.buckets()
}

impl Credits {
    pub fn balance_minor(&self) -> Result<i64, ProviderError> {
        let minor = self
            .balance
            .rounded_i64(2)
            .ok_or(ProviderError::OUT_OF_RANGE)?;
        if minor.unsigned_abs() > MAX_MINOR {
            return Err(ProviderError::OUT_OF_RANGE);
        }
        Ok(minor)
    }
}

impl Usage {
    pub fn buckets(&self) -> Result<Vec<Bucket>, ProviderError> {
        let deadline = self.credits.plan.as_ref().and_then(|plan| plan.period_end);
        let mut out = Vec::new();
        for account in &self.accounts {
            for window in &account.windows {
                let label = if window.label.is_empty() {
                    FALLBACK_WINDOW_LABEL.to_owned()
                } else {
                    window.label.clone()
                };
                out.push(
                    Bucket::named(BucketKind::Other, label)
                        .used(Some(window.used_percent))
                        .resets(deadline),
                );
            }
        }
        let balance = self.credits.balance;
        if !balance.is_zero() {
            let money = Money::new(
                self.credits.balance_minor()?,
                2,
                self.credits.currency.clone(),
            )
            .ok_or(ProviderError::OUT_OF_RANGE)?;
            out.push(
                Bucket::named(BucketKind::Credits, "Balance").left(Some(Remaining::Amount(money))),
            );
        }
        Ok(out)
    }
}

fn parse_quota(body: &Exact) -> Result<Vec<QuotaAccount>, ProviderError> {
    let accounts = body["accounts"]
        .as_list()
        .ok_or(ProviderError::Decode(INVALID_QUOTA))?;
    let hundred = Decimal::from_parts(100, 0).ok_or(ProviderError::Decode(INVALID_PERCENT))?;
    let mut out = Vec::with_capacity(accounts.len());
    for account in accounts {
        if !account.is_object() {
            return Err(ProviderError::Decode(INVALID_QUOTA));
        }
        let label = optional_text(&account["label"])?;
        let windows = account["windows"]
            .as_list()
            .ok_or(ProviderError::Decode(INVALID_QUOTA))?;
        let mut parsed = Vec::with_capacity(windows.len());
        for window in windows {
            if !window.is_object() {
                return Err(ProviderError::Decode(INVALID_QUOTA));
            }
            let used = window["usedPercent"]
                .decimal()?
                .ok_or(ProviderError::Decode(INVALID_PERCENT))?;
            if used < Decimal::ZERO || used > hundred {
                return Err(ProviderError::Decode(INVALID_PERCENT));
            }
            let used_percent = used.to_f64();
            parsed.push(Window {
                id: optional_text(&window["id"])?.unwrap_or_default(),
                label: optional_text(&window["label"])?.unwrap_or_default(),
                used_percent,
            });
        }
        out.push(QuotaAccount {
            label,
            windows: parsed,
        });
    }
    Ok(out)
}

fn parse_credits(body: &Exact) -> Result<Credits, ProviderError> {
    if !body.is_object() {
        return Err(ProviderError::Decode(INVALID_CREDITS));
    }
    let balance = body["balance"]
        .decimal()?
        .ok_or(ProviderError::Decode("missing Boundless balance"))?;
    let currency = optional_text(&body["currency"])?
        .filter(|text| text.len() == 3 && text.bytes().all(|byte| byte.is_ascii_alphabetic()))
        .ok_or(ProviderError::Decode("invalid Boundless currency"))?
        .to_ascii_uppercase();
    let plan = if body["plan"].is_null() {
        None
    } else if body["plan"].is_object() {
        let plan = &body["plan"];
        let period_end = if plan["period_end"].is_null() {
            None
        } else {
            let text = plan["period_end"]
                .as_str()
                .ok_or(ProviderError::Decode(INVALID_RENEWAL))?;
            Some(parse_iso_epoch(text).ok_or(ProviderError::Decode(INVALID_RENEWAL))?)
        };
        let overage = if plan["overage"].is_null() {
            None
        } else {
            Some(
                plan["overage"]
                    .as_bool()
                    .ok_or(ProviderError::Decode("invalid Boundless overage flag"))?,
            )
        };
        Some(Plan {
            name: optional_text(&plan["name"])?,
            status: optional_text(&plan["status"])?,
            period_end,
            overage,
            team_credits: if plan["team_credits"].is_null() {
                None
            } else {
                Some(
                    plan["team_credits"]
                        .decimal()?
                        .ok_or(ProviderError::Decode(INVALID_CREDITS))?,
                )
            },
        })
    } else {
        return Err(ProviderError::Decode(INVALID_CREDITS));
    };
    Ok(Credits {
        balance,
        currency,
        plan,
    })
}

fn optional_text(value: &Exact) -> Result<Option<String>, ProviderError> {
    if value.is_null() {
        return Ok(None);
    }
    let text = value
        .as_str()
        .ok_or(ProviderError::Decode("invalid Boundless text field"))?;
    let trimmed = text.trim();
    Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::{
        Credits, EU_BASE, INVALID_CREDITS, INVALID_PERCENT, QuotaAccount, Region, US_BASE,
        parse_credits, parse_quota,
    };
    use jackin_usage_provider_core::{Exact, ProviderError};

    fn parse_credits_body(body: &str) -> Result<Credits, ProviderError> {
        parse_credits(&Exact::parse(body.as_bytes())?)
    }

    fn parse_quota_body(body: &str) -> Result<Vec<QuotaAccount>, ProviderError> {
        parse_quota(&Exact::parse(body.as_bytes())?)
    }

    #[test]
    fn regions_name_their_api_origins() {
        assert_eq!(Region::Us.as_str(), "us");
        assert_eq!(Region::Eu.as_str(), "eu");
        assert_eq!(Region::Us.api_url(), US_BASE);
        assert_eq!(Region::Eu.api_url(), EU_BASE);
    }

    #[test]
    fn balance_minor_rounds_half_away_from_zero_from_the_exact_decimal() -> Result<(), ProviderError>
    {
        for (balance, cents) in [
            ("1.005", 101),
            ("0.005", 1),
            ("2.675", 268),
            ("-1.005", -101),
        ] {
            let credits = parse_credits_body(&format!(
                r#"{{"balance":"{balance}","currency":"usd","plan":null}}"#
            ))?;
            assert_eq!(credits.balance_minor()?, cents, "{balance}");
        }
        Ok(())
    }

    #[test]
    fn team_credits_is_absent_when_the_key_is_missing_or_null() -> Result<(), ProviderError> {
        for body in [
            r#"{"balance":0,"currency":"usd","plan":{}}"#,
            r#"{"balance":0,"currency":"usd","plan":{"team_credits":null}}"#,
        ] {
            let credits = parse_credits_body(body)?;
            assert!(
                credits.plan.and_then(|plan| plan.team_credits).is_none(),
                "{body}"
            );
        }
        Ok(())
    }

    #[test]
    fn malformed_team_credits_is_rejected() -> Result<(), ProviderError> {
        for body in [
            r#"{"balance":0,"currency":"usd","plan":{"team_credits":true}}"#,
            r#"{"balance":0,"currency":"usd","plan":{"team_credits":"oops"}}"#,
        ] {
            let parsed = parse_credits_body(body);
            assert!(
                matches!(parsed, Err(ProviderError::Decode(INVALID_CREDITS))),
                "{body}: {parsed:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn out_of_range_used_percent_is_rejected_as_an_exact_decimal() -> Result<(), ProviderError> {
        for used in ["100.0000000000000000000001", "-0.0000000000000000000001"] {
            let body = format!(
                r#"{{"accounts":[{{"id":"org_1","windows":[{{"usedPercent":{used}}}]}}]}}"#
            );
            let parsed = parse_quota_body(&body);
            assert!(
                matches!(parsed, Err(ProviderError::Decode(INVALID_PERCENT))),
                "{used}: {parsed:?}"
            );
        }
        Ok(())
    }
}
