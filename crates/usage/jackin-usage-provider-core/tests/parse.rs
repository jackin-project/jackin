// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage_provider_core::json_number;
use serde_json::json;

#[test]
fn json_number_rejects_non_finite_numbers_and_strings() {
    for value in [
        json!("NaN"),
        json!("inf"),
        json!("-inf"),
        json!("Infinity"),
        json!("-Infinity"),
    ] {
        assert_eq!(json_number(&value), None, "{value}");
    }
    for (value, expected) in [
        (json!(1.5), 1.5),
        (json!(" 2.5 "), 2.5),
        (json!("1e3"), 1000.0),
    ] {
        assert_eq!(json_number(&value), Some(expected), "{value}");
    }
}
