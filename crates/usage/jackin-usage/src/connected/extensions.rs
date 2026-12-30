// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage_provider_core::{Http, ProviderError};
use jackin_usage_provider_kimi as kimi_api;
use serde_json::{Map, Value, json};

use crate::view::balances::MAX_BALANCE_RESOURCES;

pub(crate) async fn kimi(
    http: &Http,
    region: kimi_api::Region,
    key: &str,
) -> Result<Value, ProviderError> {
    let plan = kimi_api::fetch_plan(http, region, key).await?;
    let mut resources = Map::new();
    for window in plan.windows {
        let id = match window.label.as_str() {
            "5-hour" => "session",
            "weekly" => "weekly",
            "monthly" => "monthlyTotal",
            "monthly code" => "monthlyCode",
            _ => continue,
        };
        resources.insert(id.to_owned(),json!({"kind":"consumption","unit":"percent","limit":100,
            "window_seconds":match id {"session"=>Some(18_000),"weekly"=>Some(604_800),_=>None},
            "used":window.used_percent,"remaining":window.used_percent.map(|p|(100.0-p).max(0.0)), "resets_at":window.resets_at}));
    }
    if let Some(wallet) = plan.booster {
        resources.insert("booster".into(),json!({"kind":"balance","unit":"millionths_of_cent","available":wallet.remaining_millionths_of_cent,
            "limit":wallet.total_millionths_of_cent,"monthly_charge_limit_enabled":wallet.monthly_charge_limit_enabled}));
        for (id, value) in [
            ("monthlyChargeLimit", wallet.monthly_limit),
            ("monthlyChargeUsed", wallet.monthly_used),
        ] {
            if let Some(charge) = value {
                resources.insert(id.into(),json!({"kind":"amount","unit":"minor_currency","exponent":2,"currency":charge.currency,"amount":charge.cents}));
            }
        }
    }
    Ok(
        json!({"resources":resources,"authMethod":"key","region":match region {kimi_api::Region::Mainland=>"cn",kimi_api::Region::Global=>"global"}}),
    )
}

pub(super) async fn balance(http: &Http, key: &str) -> Result<Value, ProviderError> {
    let balance = jackin_usage_provider_mimo::fetch_balance(http, key).await?;
    let mut resources = Map::new();
    for item in balance.balances {
        if resources.len() >= MAX_BALANCE_RESOURCES {
            break;
        }
        for (id, amount) in [
            ("cash", item.cash_cents),
            ("gift", item.gift_cents),
            ("frozen", item.frozen_cents),
            ("creditLimit", item.credit_limit_cents),
            ("creditAvailable", item.available_credit_cents),
            ("totalAvailable", item.total_available_cents),
        ] {
            resources.insert(format!("{}/{id}",item.currency),json!({"kind":"balance","unit":"minor_currency","exponent":2,"currency":item.currency,"available":amount}));
        }
    }
    Ok(json!({"is_available":balance.available,"resources":resources}))
}
