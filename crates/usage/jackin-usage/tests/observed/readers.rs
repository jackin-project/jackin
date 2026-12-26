// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::time::Duration;

use jackin_core::{Provider, Secret, Timestamp};
use jackin_testkit::{Method, Route, UsageServer};
use jackin_usage::accounts::UsageProvider;
use jackin_usage::connected::KeyConnection;
use jackin_usage::quota::read_with_policy;
use jackin_usage_provider_core::Http;
use serde_json::{Value, json};

use super::story::{DAY, EMPTY, END, FULL, HOUR, PROVIDER, Reading, Result, Story, UNKNOWN};

const EXPIRES: i64 = FULL + 20 * DAY;

fn utc(at: i64) -> String {
    Timestamp(at).rfc3339()
}

fn ok(body: &Value) -> Route {
    Route::json(200, &body.to_string())
}

fn failed() -> Route {
    Route::status(500)
}

struct Reader {
    server: UsageServer,
    provider: Provider,
    usage: UsageProvider,
    story: Option<Story>,
}

impl Reader {
    async fn new(usage: UsageProvider, provider: Provider) -> Result<Reader> {
        Ok(Reader {
            server: UsageServer::start().await?,
            provider,
            usage,
            story: None,
        })
    }

    fn get(&self, path: &str, route: Route) {
        self.server.replace(self.provider, Method::Get, path, route);
    }

    async fn read(&mut self, at: i64) -> Result<()> {
        let previous = match &self.story {
            Some(story) => story.db.snapshots()?.pop().and_then(|(_, _, body)| body),
            None => None,
        };
        let key = Secret::new("tp-fixture".into());
        let key_connection = match self.usage {
            UsageProvider::Zai => Some(KeyConnection::Zai),
            UsageProvider::Mimo => Some(KeyConnection::Mimo(
                jackin_usage_provider_mimo::Region::Europe,
            )),
            _ => None,
        };
        let body = if let Some(connection) = key_connection {
            connection
                .read_with_policy(
                    &self.server.endpoints(),
                    &key,
                    Timestamp(at),
                    previous.as_ref(),
                    false,
                )
                .await?
        } else {
            let http = Http::new(Duration::from_secs(3))
                .with_base(&self.server.provider_base(self.provider))?;
            read_with_policy(
                self.usage,
                &http,
                &key,
                (self.usage == UsageProvider::OpenCode).then_some("work"),
                Timestamp(at),
                previous.as_ref(),
                false,
            )
            .await?
        };
        let reading = Reading(body);
        match &self.story {
            Some(story) => story.then(at, &reading)?,
            None => self.story = Some(Story::begin(self.usage, at, &reading)?),
        }
        Ok(())
    }

    fn cause(&self, now: i64) -> Result<Option<String>> {
        self.story.as_ref().ok_or("nothing was read")?.cause(now)
    }
}

const CLAUDE_USAGE: &str = "/api/oauth/usage";
const CLAUDE_RESETS: &str = "/api/oauth/usage?cedar_ember=1&skip_spend=1";
const CLAUDE_PROFILE: &str = "/api/oauth/profile";

fn claude_week(used: i64) -> Route {
    ok(&json!({"seven_day": {"utilization": used, "resets_at": utc(END)}}))
}

fn claude_resets(ids: &[(&str, i64)]) -> Route {
    let grants: Vec<Value> = ids
        .iter()
        .map(|(id, ends_at)| {
            json!({"id": id, "resets_left": 1, "type": "weekly", "ends_at": utc(*ends_at)})
        })
        .collect();
    ok(&json!({"cedar_ember": {"eligible": true, "grants": grants}}))
}

fn claude_plan(kind: &str) -> Route {
    ok(&json!({"organization": {"organization_type": kind}}))
}

async fn claude_fallen() -> Result<Reader> {
    let mut claude = Reader::new(UsageProvider::Claude, Provider::Claude).await?;
    claude.get("/api/oauth/organizations", Route::status(403));
    claude.get(CLAUDE_USAGE, claude_week(90));
    claude.get(CLAUDE_RESETS, claude_resets(&[("one", EXPIRES)]));
    claude.get(CLAUDE_PROFILE, claude_plan("claude_max"));
    claude.read(FULL).await?;
    claude.get(CLAUDE_USAGE, claude_week(0));
    for path in [CLAUDE_RESETS, CLAUDE_PROFILE] {
        claude.get(path, ok(&json!({})).requires_header("x-not-asked", "1"));
    }
    claude.read(EMPTY).await?;
    assert_eq!(claude.server.mismatches(), Vec::<String>::new());
    assert_eq!(claude.cause(EMPTY + 60)?.as_deref(), UNKNOWN);
    Ok(claude)
}

#[tokio::test]
async fn claude_decides_with_its_ordinary_readings_and_asks_nothing_more() -> Result<()> {
    let resets_due = FULL + 2 * HOUR;
    let plan_due = FULL + DAY;

    let mut claude = claude_fallen().await?;
    claude.get(CLAUDE_RESETS, claude_resets(&[("one", EXPIRES)]));
    claude.read(resets_due).await?;
    assert_eq!(claude.cause(resets_due + 60)?.as_deref(), UNKNOWN);
    claude.get(CLAUDE_PROFILE, claude_plan("claude_max"));
    claude.read(plan_due).await?;
    assert_eq!(claude.cause(plan_due + 60)?.as_deref(), PROVIDER);

    let mut claude = claude_fallen().await?;
    claude.get(CLAUDE_RESETS, claude_resets(&[("two", EXPIRES + DAY)]));
    claude.read(resets_due).await?;
    assert_eq!(claude.cause(resets_due + 60)?, None);
    Ok(())
}

#[tokio::test]
async fn claude_failed_side_readings_confirm_nothing() -> Result<()> {
    let plan_due = FULL + DAY;
    for broken in [CLAUDE_RESETS, CLAUDE_PROFILE] {
        let mut claude = claude_fallen().await?;
        claude.get(CLAUDE_RESETS, claude_resets(&[("one", EXPIRES)]));
        claude.get(CLAUDE_PROFILE, claude_plan("claude_max"));
        claude.get(broken, failed());
        claude.read(plan_due).await?;
        assert_eq!(
            claude.cause(plan_due + 60)?.as_deref(),
            UNKNOWN,
            "{broken} failed"
        );
    }
    Ok(())
}

const OPENAI_USAGE: &str = "/backend-api/wham/usage";
const OPENAI_RESETS: &str = "/backend-api/wham/rate-limit-reset-credits";

fn openai_resets(expiries: &[i64], count: usize) -> Value {
    let credits: Vec<Value> = expiries
        .iter()
        .map(|at| json!({"id": format!("reset-{at}"), "status": "available", "expires_at": utc(*at)}))
        .collect();
    json!({"available_count": count, "credits": credits})
}

fn openai_week(used: i64, resets: Option<Value>) -> Route {
    let mut body = json!({"plan_type": "pro", "rate_limit": {"primary_window":
        {"limit_window_seconds": 604_800, "used_percent": used, "reset_at": END}}});
    if let Some(resets) = resets {
        body["rate_limit_reset_credits"] = resets;
    }
    ok(&body)
}

#[tokio::test]
async fn openai_needs_the_full_list_of_saved_resets_not_only_their_number() -> Result<()> {
    let kept = [EXPIRES, EXPIRES + DAY];
    let swapped = [EXPIRES + DAY, EXPIRES + 2 * DAY];
    let due = FULL + 2 * HOUR;
    let list = |expiries: &[i64]| ok(&openai_resets(expiries, 2));
    let mut replaced = openai_resets(&kept, 2);
    replaced["credits"][0]["id"] = json!("another");
    let mut unnamed = openai_resets(&kept, 2);
    for credit in unnamed["credits"].as_array_mut().ok_or("credits")? {
        credit["id"] = Value::Null;
    }
    let mut moved = unnamed.clone();
    moved["credits"][0]["expires_at"] = json!(utc(EXPIRES + 3 * DAY));
    for (name, body, detail, expected) in [
        ("fresh list, all kept", None, list(&kept), PROVIDER),
        ("fresh list, one swapped", None, list(&swapped), None),
        (
            "same number, list failed",
            Some(openai_resets(&[], 2)),
            failed(),
            UNKNOWN,
        ),
        (
            "part of the list, list failed",
            Some(openai_resets(&kept[..1], 2)),
            failed(),
            UNKNOWN,
        ),
        (
            "part of the list with the usage, fresh list complete",
            Some(openai_resets(&kept[..1], 2)),
            list(&kept),
            PROVIDER,
        ),
        (
            "no names with the usage, fresh list complete",
            Some(unnamed),
            list(&kept),
            PROVIDER,
        ),
        (
            "full list with the usage",
            Some(openai_resets(&kept, 2)),
            failed(),
            PROVIDER,
        ),
        (
            "the usage lists two, the fresh list one",
            Some(openai_resets(&kept, 2)),
            ok(&openai_resets(&kept[..1], 1)),
            UNKNOWN,
        ),
        (
            "the usage lists two, the fresh list none",
            Some(openai_resets(&kept, 2)),
            ok(&openai_resets(&[], 0)),
            UNKNOWN,
        ),
        (
            "the fresh list counts one and still holds two",
            Some(openai_resets(&kept, 2)),
            ok(&openai_resets(&kept, 1)),
            UNKNOWN,
        ),
        (
            "part of another list with the usage, fresh list complete",
            Some(openai_resets(&swapped[1..], 2)),
            list(&kept),
            UNKNOWN,
        ),
        (
            "no names and another end with the usage, fresh list complete",
            Some(moved),
            list(&kept),
            UNKNOWN,
        ),
        (
            "two complete lists that disagree",
            Some(replaced.clone()),
            list(&kept),
            UNKNOWN,
        ),
        (
            "another grant with the same end in the usage",
            Some(replaced),
            failed(),
            UNKNOWN,
        ),
    ] {
        let mut openai = Reader::new(UsageProvider::ChatGpt, Provider::Codex).await?;
        openai.get(OPENAI_USAGE, openai_week(90, None));
        openai.get(OPENAI_RESETS, list(&kept));
        openai.read(FULL).await?;
        openai.get(OPENAI_USAGE, openai_week(0, body));
        openai.get(OPENAI_RESETS, detail);
        for at in [due, due + 600] {
            openai.read(at).await?;
            assert_eq!(openai.cause(at + 60)?.as_deref(), expected, "{name}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn openai_with_too_many_saved_resets_fails_the_reading() -> Result<()> {
    let list = |count: usize| openai_resets(&vec![EXPIRES; count], count);
    for (name, embedded, detail, expected) in [
        ("at the limit", 256, 256, true),
        ("too many with the usage", 257, 256, false),
        ("too many in the list", 256, 257, false),
    ] {
        let mut openai = Reader::new(UsageProvider::ChatGpt, Provider::Codex).await?;
        openai.get(OPENAI_USAGE, openai_week(90, Some(list(embedded))));
        openai.get(OPENAI_RESETS, ok(&list(detail)));
        let read = openai.read(FULL).await;
        assert_eq!(read.is_ok(), expected, "{name}: {read:?}");
        if let Err(error) = read {
            assert!(error.to_string().contains("too many"), "{name}: {error}");
        }
    }
    Ok(())
}

const ZAI_PLAN: &str = "/api/biz/subscription/list";
const ZAI_RESETS: &str = "/api/biz/customer-package-reset/list?targetType=PERSONAL";

#[tokio::test]
async fn zai_needs_both_the_plan_and_the_saved_resets() -> Result<()> {
    let week = |used: i64| {
        ok(
            &json!({"success": true, "code": 200, "data": {"limits": [{"type": "TOKENS_LIMIT",
            "unit": 6, "number": 1, "percentage": used, "nextResetTime": END * 1000}]}}),
        )
    };
    let plan = || ok(&json!({"data": [{"productName": "GLM Coding Pro"}]}));
    let resets = || {
        ok(
            &json!({"success": true, "data": {"weekResets": [{"available": true, "recordId": 7,
            "grantType": "monthly", "expireTime": "2027-01-20 23:59:59"}]}}),
        )
    };
    let due = FULL + 2 * HOUR;
    for (name, plan_reply, resets_reply, expected) in [
        ("both read", plan(), resets(), PROVIDER),
        ("plan failed", failed(), resets(), UNKNOWN),
        ("saved resets failed", plan(), failed(), UNKNOWN),
    ] {
        let mut zai = Reader::new(UsageProvider::Zai, Provider::Zai).await?;
        zai.get("/api/biz/boosterPack/usage/remaining", failed());
        zai.get("/api/monitor/usage/quota/limit", week(90));
        zai.get(ZAI_PLAN, plan());
        zai.get(ZAI_RESETS, resets());
        zai.read(FULL).await?;
        zai.get("/api/monitor/usage/quota/limit", week(0));
        zai.get(ZAI_PLAN, plan_reply);
        zai.get(ZAI_RESETS, resets_reply);
        zai.read(due).await?;
        assert_eq!(zai.cause(due + 60)?.as_deref(), expected, "{name}");
    }
    Ok(())
}

#[tokio::test]
async fn muse_takes_the_plan_from_the_usage_reply() -> Result<()> {
    let reply = |used: i64, plan: Value| {
        ok(
            &json!({"is_subs_active": true, "subs_tier_name": plan, "subs_usage":
            {"weekly": {"used_percent": used, "resets_at": END}}}),
        )
    };
    for (plan, expected) in [
        (json!("Plus"), PROVIDER),
        (json!("Max"), None),
        (Value::Null, UNKNOWN),
    ] {
        let mut muse = Reader::new(UsageProvider::Muse, Provider::Muse).await?;
        for (at, used, plan) in [(FULL, 90, json!("Plus")), (EMPTY, 0, plan.clone())] {
            muse.server.replace(
                Provider::Muse,
                Method::Post,
                "/muse-code/key",
                reply(used, plan),
            );
            muse.read(at).await?;
        }
        assert_eq!(muse.cause(EMPTY + 60)?.as_deref(), expected, "{plan}");
    }
    Ok(())
}

#[tokio::test]
async fn mimo_with_a_new_paid_period_leaves_the_cause_open() -> Result<()> {
    let reply = |used: i64, start: &str, plan: &str| {
        ok(&json!({"object": "token_plan", "plan_code": plan,
            "period": {"start_at": start, "end_at": "2027-01-10 00:00:00"},
            "quota": {"total_credits": 100, "used_credits": used, "remaining_credits": 100 - used},
            "auto_renew": true, "claw_enabled": false}))
    };
    let start = "2026-12-10 00:00:00";
    for (name, start_after, plan, expected) in [
        ("same period", start, "lite", PROVIDER),
        ("new period", "2026-12-24 23:00:00", "lite", UNKNOWN),
        ("other plan", start, "max", None),
    ] {
        let mut mimo = Reader::new(UsageProvider::Mimo, Provider::Mimo).await?;
        mimo.get("/v1/platform/token_plan", reply(90, start, "lite"));
        mimo.read(FULL).await?;
        mimo.get("/v1/platform/token_plan", reply(0, start_after, plan));
        mimo.read(EMPTY).await?;
        assert_eq!(mimo.cause(EMPTY + 60)?.as_deref(), expected, "{name}");
    }
    Ok(())
}

#[tokio::test]
async fn grok_and_opencode_need_a_good_plan_reading() -> Result<()> {
    let due = FULL + DAY;
    for (good, expected) in [(true, PROVIDER), (false, UNKNOWN)] {
        let plan = |body: Value| if good { ok(&body) } else { failed() };

        let billing = |used: i64| {
            ok(
                &json!({"config": {"currentPeriod": {"type": "USAGE_PERIOD_TYPE_WEEKLY",
                "start": utc(END - 7 * DAY), "end": utc(END)}, "creditUsagePercent": used}}),
            )
        };
        let tier = json!({"subscription_tier_display": "SuperGrok"});
        let mut grok = Reader::new(UsageProvider::Grok, Provider::Grok).await?;
        grok.get("/v1/billing?format=credits", billing(90));
        grok.get("/v1/settings", ok(&tier));
        grok.read(FULL).await?;
        grok.get("/v1/billing?format=credits", billing(0));
        grok.get("/v1/settings", plan(tier));
        grok.read(due).await?;
        assert_eq!(grok.cause(due + 60)?.as_deref(), expected, "Grok {good}");

        let usage = |used: i64| {
            let window = json!({"percent": used, "resetsAt": utc(END)});
            ok(&json!({"usage": {"rolling": window, "weekly": window, "monthly": window}}))
        };
        let product = json!({"product": "go"});
        let mut open = Reader::new(UsageProvider::OpenCode, Provider::Opencode).await?;
        open.get("/console/api/user", failed());
        open.get("/zen/go/v1/usage", usage(90));
        open.get("/console/api/go/status", ok(&product));
        open.read(FULL).await?;
        open.get("/zen/go/v1/usage", usage(0));
        open.get("/console/api/go/status", plan(product));
        open.read(due).await?;
        assert_eq!(
            open.cause(due + 60)?.as_deref(),
            expected,
            "OpenCode {good}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn muse_without_usage_in_the_reply_repeats_no_reading() -> Result<()> {
    let reply = |usage: Value| {
        ok(&json!({"is_subs_active": true, "subs_tier_name": "Plus", "subs_usage": usage}))
    };
    let used = |percent: i64| reply(json!({"weekly": {"used_percent": percent, "resets_at": END}}));
    for (missing, expected) in [(0, PROVIDER), (1, UNKNOWN), (2, UNKNOWN)] {
        let mut muse = Reader::new(UsageProvider::Muse, Provider::Muse).await?;
        let mut replies = vec![(FULL, used(90))];
        for step in 1..=missing {
            replies.push((FULL + step * 600, reply(Value::Null)));
        }
        replies.push((EMPTY, used(0)));
        for (at, route) in replies {
            muse.server
                .replace(Provider::Muse, Method::Post, "/muse-code/key", route);
            muse.read(at).await?;
        }
        assert_eq!(
            muse.cause(EMPTY + 60)?.as_deref(),
            expected,
            "{missing} replies without usage"
        );
        let seen = muse
            .story
            .as_ref()
            .ok_or("nothing was read")?
            .exported(EMPTY + 60)?;
        assert_eq!(seen[0]["from"], FULL);
    }
    Ok(())
}

#[tokio::test]
async fn claude_confirms_only_a_reply_that_lists_the_saved_resets() -> Result<()> {
    for (block, expected) in [
        (json!({"eligible": true, "grants": []}), PROVIDER),
        (json!({"eligible": false}), PROVIDER),
        (json!({"eligible": true}), UNKNOWN),
        (
            json!({"eligible": false, "grants": [{"id": "one", "resets_left": 1}]}),
            UNKNOWN,
        ),
        (json!({"grants": []}), UNKNOWN),
    ] {
        let due = FULL + DAY;
        let mut claude = Reader::new(UsageProvider::Claude, Provider::Claude).await?;
        claude.get("/api/oauth/organizations", Route::status(403));
        claude.get(CLAUDE_USAGE, claude_week(90));
        claude.get(CLAUDE_RESETS, claude_resets(&[]));
        claude.get(CLAUDE_PROFILE, claude_plan("claude_max"));
        claude.read(FULL).await?;
        claude.get(CLAUDE_USAGE, claude_week(0));
        claude.get(CLAUDE_RESETS, ok(&json!({"cedar_ember": block})));
        claude.read(due).await?;
        assert_eq!(claude.cause(due + 60)?.as_deref(), expected, "{block}");
    }
    Ok(())
}

#[tokio::test]
async fn grok_without_a_used_share_leaves_the_cause_open() -> Result<()> {
    let due = FULL + DAY;
    let mut config = json!({"currentPeriod": {"type": "USAGE_PERIOD_TYPE_WEEKLY",
        "start": utc(END - 7 * DAY), "end": utc(END)}, "creditUsagePercent": 90});
    let mut grok = Reader::new(UsageProvider::Grok, Provider::Grok).await?;
    grok.get(
        "/v1/settings",
        ok(&json!({"subscription_tier_display": "SuperGrok"})),
    );
    grok.get("/v1/billing?format=credits", ok(&json!({"config": config})));
    grok.read(FULL).await?;
    config
        .as_object_mut()
        .ok_or("config")?
        .remove("creditUsagePercent");
    grok.get("/v1/billing?format=credits", ok(&json!({"config": config})));
    grok.read(due).await?;
    assert_eq!(grok.cause(due + 60)?.as_deref(), UNKNOWN);
    Ok(())
}

#[tokio::test]
async fn claude_keeps_the_known_saved_resets_over_a_reply_without_a_list() -> Result<()> {
    let (partial, fallen) = (FULL + 3 * HOUR, FULL + DAY);
    let mut claude = Reader::new(UsageProvider::Claude, Provider::Claude).await?;
    claude.get("/api/oauth/organizations", Route::status(403));
    claude.get(CLAUDE_USAGE, claude_week(90));
    claude.get(CLAUDE_RESETS, claude_resets(&[("one", EXPIRES)]));
    claude.get(CLAUDE_PROFILE, claude_plan("claude_max"));
    claude.read(FULL).await?;
    claude.get(
        CLAUDE_RESETS,
        ok(&json!({"cedar_ember": {"eligible": true}})),
    );
    claude.read(partial).await?;
    claude.get(CLAUDE_USAGE, claude_week(0));
    claude.get(CLAUDE_RESETS, claude_resets(&[]));
    claude.read(fallen).await?;
    assert_eq!(claude.cause(fallen + 60)?, None);
    Ok(())
}

#[tokio::test]
async fn a_disputed_list_of_saved_resets_is_no_ground_for_a_gift() -> Result<()> {
    let empty = || Some(openai_resets(&[], 0));
    let mut openai = Reader::new(UsageProvider::ChatGpt, Provider::Codex).await?;
    openai.get(OPENAI_USAGE, openai_week(90, empty()));
    openai.get(OPENAI_RESETS, ok(&openai_resets(&[EXPIRES], 1)));
    openai.read(FULL).await?;
    let due = FULL + 2 * HOUR;
    openai.get(OPENAI_USAGE, openai_week(0, empty()));
    openai.get(OPENAI_RESETS, ok(&openai_resets(&[], 0)));
    openai.read(due).await?;
    assert_eq!(openai.cause(due + 60)?.as_deref(), UNKNOWN);
    Ok(())
}

#[tokio::test]
async fn a_new_grant_in_the_usage_confirms_against_an_undisputed_older_list() -> Result<()> {
    let three = [EXPIRES, EXPIRES + DAY, EXPIRES + 2 * DAY];
    let due = FULL + 2 * HOUR;
    let mut openai = Reader::new(UsageProvider::ChatGpt, Provider::Codex).await?;
    openai.get(OPENAI_USAGE, openai_week(90, None));
    openai.get(OPENAI_RESETS, ok(&openai_resets(&three[..2], 2)));
    openai.read(FULL).await?;
    openai.get(OPENAI_USAGE, openai_week(0, Some(openai_resets(&three, 3))));
    openai.get(OPENAI_RESETS, failed());
    openai.read(due).await?;
    assert_eq!(openai.cause(due + 60)?.as_deref(), PROVIDER);
    Ok(())
}

#[tokio::test]
async fn an_unread_list_of_saved_resets_can_still_be_confirmed_later() -> Result<()> {
    let kept = [EXPIRES, EXPIRES + DAY];
    let due = FULL + 2 * HOUR;
    let mut openai = Reader::new(UsageProvider::ChatGpt, Provider::Codex).await?;
    openai.get(OPENAI_USAGE, openai_week(90, None));
    openai.get(OPENAI_RESETS, ok(&openai_resets(&kept, 2)));
    openai.read(FULL).await?;
    openai.get(OPENAI_USAGE, openai_week(0, None));
    openai.get(OPENAI_RESETS, failed());
    openai.read(due).await?;
    assert_eq!(openai.cause(due + 60)?.as_deref(), UNKNOWN);
    openai.get(OPENAI_RESETS, ok(&openai_resets(&kept, 2)));
    openai.read(due + 2 * HOUR).await?;
    assert_eq!(openai.cause(due + 2 * HOUR + 60)?.as_deref(), PROVIDER);
    Ok(())
}
