// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::time::Duration;

use jackin_testkit::{TestResult, guard};
use jackin_usage::accounts::UsageProvider;
use serde_json::{Value, json};

use super::usage_hints::{Desk, weekly};

const FULL: i64 = 1_798_152_060;
const EMPTY: i64 = 1_798_154_400;
const END: i64 = 1_798_402_200;

fn google(used: f64) -> Value {
    let mut reading = weekly(used, END);
    let window = reading["resources"]["weekly"].take();
    reading["resources"] = json!({"gemini-weekly": window});
    reading["confirmed"] = json!({"plan": true});
    reading
}

#[tokio::test]
async fn a_reset_nobody_announced_stands_in_text_and_json() -> TestResult {
    guard(async {
        let desk = Desk::at(FULL)?;
        desk.world.clock.set_utc_offset(25_200);
        let id = desk.connect(UsageProvider::Antigravity, "one", &google(93.9))?;
        let commands = [&["usage"][..], &["usage", "details"]];
        for args in commands {
            let text = desk.run(args).await?.stdout;
            assert!(!text.contains("Resets seen"), "{text}");
            let mut args = args.to_vec();
            args.push("--json");
            let report = desk.run(&args).await?.value()?;
            assert!(report["accounts"][0].get("observed_resets").is_none());
        }

        let db = desk.db()?;
        let version = db.version(id)?;
        db.put_snapshot(id, version, EMPTY, &google(0.0))?;
        drop(db);
        desk.world
            .clock
            .advance(Duration::from_secs((EMPTY + 60 - FULL).try_into()?));
        for args in commands {
            let text = desk.run(args).await?.stdout;
            let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(line.contains("reset by the provider between"), "{text}");
            assert!(line.contains("94 percent came back"), "{text}");
            assert_eq!(
                line.contains("Resets seen (1)"),
                args == commands[0],
                "{text}"
            );
            let mut args = args.to_vec();
            args.push("--json");
            let report = desk.run(&args).await?.value()?;
            assert_eq!(report["schema"], 4);
            let seen = &report["accounts"][0]["observed_resets"];
            assert_eq!(seen.as_array().map(Vec::len), Some(1));
            for (field, value) in [
                ("window", json!("gemini-weekly")),
                ("cause", json!("provider")),
                ("from", json!(FULL)),
                ("until", json!(EMPTY)),
                ("used_percent_before", json!(94)),
                ("used_percent_after", json!(0)),
                ("returned_percent", json!(94)),
                ("resets_at", json!(END)),
            ] {
                assert_eq!(seen[0][field], value, "{field}");
            }
        }
        Ok(())
    })
    .await
}
