// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use crate::view::Currency;

pub fn usd_rate(currency: Currency) -> Option<f64> {
    match currency.as_str() {
        "USD" => Some(1.0),
        "SGD" => Some(0.7421),
        "CNY" | "CNH" => Some(0.1379),
        "EUR" => Some(1.085),
        "GBP" => Some(1.27),
        "JPY" => Some(0.0066),
        "CAD" => Some(0.72),
        "AUD" => Some(0.65),
        "CHF" => Some(1.13),
        "INR" => Some(0.0118),
        "HKD" => Some(0.1285),
        "TWD" => Some(0.031),
        "KRW" => Some(0.00072),
        _ => None,
    }
}

pub fn to_usd(amount: f64, currency: Currency) -> Option<f64> {
    if !amount.is_finite() {
        return None;
    }
    usd_rate(currency).map(|rate| amount * rate)
}
