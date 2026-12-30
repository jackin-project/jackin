// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use jackin_core::{CriticalWrite, Provider, Secret, SecretBytes, Timestamp};
use jackin_testkit::{FakeClock, MemoryVault, Method, Route, UsageServer};
use jackin_usage::ProviderEndpoints;
use jackin_usage::accounts::{
    AccountPreferences, AccountRegistry, CandidateIdentity, UsageProvider,
};
use jackin_usage::browser_capture::extract::{
    CapturedResponse, ExtractOutcome, PageSnapshot, extract_openai_platform,
};
use jackin_usage::onboarding::OwnedLogin;
use jackin_usage::presentation::covered_keys;
use jackin_usage::view::{self, Attention, BalanceRow, Note, UsageView, ViewFilter};
use jackin_usage_provider_core::Http;
use serde_json::{Value, json};
use uuid::Uuid;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const CLOCK_START: i64 = 1_767_225_600;
const START: i64 = 1_800_000_000;
const DAY: i64 = 86_400;
const ATTENTION_DAYS: i64 = 14;
const USD_PER_EUR: f64 = 1.085;

const LEGEND: &str = "total | date, or passed+next | amount at risk | lost | history";

const PARTS: &str = "
list  list  | 199 3 49 - -   | 150 10 150 50@3 50@3 | 150 10 150 50@3 50@3
list  total | 199 3 ? - -    | 150 10 ? 50@3 50@3   | 150 10 ? 50@3 50@3
list  date  | 199 12 ? - -   | 150 12 ? 50@3 50@3   | 150 12 ? 50@3 50@3
list  none  | 200 3 50 - -   | 200 10 150 50@3 -    | 200 10 150 50@3 -
total list  | 199 3 49 - -   | 150 10 150 - -       | 150 10 150 - -
total total | 199 - - - -    | 150 - - - -          | 150 - - - -
total date  | 199 12 ? - -   | 150 12 ? - -         | 150 12 ? - -
total none  | 200 - - - -    | 200 - - - -          | 200 - - - -
date  list  | 199 3 49 - -   | 150 10 150 - -       | 150 10 150 - -
date  total | 199 3 ? - -    | 150 3 ? - -          | 150 3 ? - -
date  date  | 199 12 ? - -   | 150 12 ? - -         | 150 12 ? - -
date  none  | 200 3 ? - -    | 200 3 ? - -          | 200 3 ? - -
none  list  | 199 3 49 - -   | 150 10 150 - -       | 150 10 150 - -
none  total | 199 - - - -    | 150 - - - -          | 150 - - - -
none  date  | 199 12 ? - -   | 150 12 ? - -         | 150 12 ? - -
";

const MIXED: &str = "
list  list  | 199 3 49 - -   | 150 - - 50@3 50@3    | 150 - - 50@3 50@3
list  total | 199 3 ? - -    | 150 - - 50@3 50@3    | 150 - - 50@3 50@3
list  date  | 199 12 ? - -   | 150 12 ? 50@3 50@3   | 150 12 ? 50@3 50@3
list  none  | 200 3 50 - -   | 200 - - 50@3 -       | 200 - - 50@3 -
total list  | 199 3 49 - -   | 150 - - - -          | 150 - - - -
date  list  | 199 3 49 - -   | 150 - - - -          | 150 - - - -
none  list  | 199 3 49 - -   | 150 - - - -          | 150 - - - -
";

const WHOLE: &str = "
list  list  | 199 3 199 - -  | 120 20 120 200@3 200@3 | 120 20 120 200@3 200@3
list  total | 199 3 ? - -    | 120 - - 200@3 200@3    | 120 - - 200@3 200@3
list  date  | 199 12 ? - -   | 120 12 ? 200@3 200@3   | 120 12 ? 200@3 200@3
list  none  | 200 3 200 - -  | 200 3 lost 200@3 -     | 200 3 lost 200@3 -
total list  | 199 3 199 - -  | 120 20 120 - -         | 120 20 120 - -
date  list  | 199 3 199 - -  | 120 20 120 - -         | 120 20 120 - -
none  list  | 199 3 199 - -  | 120 20 120 - -         | 120 20 120 - -
";

const UNKNOWN_AMOUNT: &str = "
list  list  | 199 3 ? - -    | 120 20 ? - -         | 120 20 ? - -
list  total | 199 3 ? - -    | 120 3 ? - -          | 120 3 ? - -
list  date  | 199 12 ? - -   | 120 12 ? - -         | 120 12 ? - -
list  none  | 200 3 ? - -    | 200 3 ? - -          | 200 3 ? - -
total list  | 199 3 ? - -    | 120 20 ? - -         | 120 20 ? - -
date  list  | 199 3 ? - -    | 120 20 ? - -         | 120 20 ? - -
none  list  | 199 3 ? - -    | 120 20 ? - -         | 120 20 ? - -
";

const SEQUENCES: &str = "
every  | 0 list 150 50@-1 150@30; 1 total 149                              | 1  | 149 30 ? 50@-1 50@-1
every  | 0 list 500 200@1; 2 total 300                                     | 2  | 300 - - 200@1 200@1
every  | 0 list 500 200@1; 2 list 300                                      | 2  | 300 - - 200@1 200@1
import | 0 whole 200 1; 2 whole 120 90                                     | 2  | 120 90 120 200@1 200@1
import | 0 whole 200 1; 2 whole 120 90; 3 total 120                        | 3  | 120 90 ? 200@1 200@1
every  | 0 list 200 50@3 150@10; 2 total 199                               | 4  | 199 3+10 ? - -
every  | 0 list 200 50@3 150@10; 2 total 199; 4 total 199                  | 4  | 199 3+10 ? - -
every  | 0 list 200 50@3 150@10; 2 total 199; 4 total 199; 5 list 149 149@10 | 5 | 149 10 149 - -
every  | 0 list 200 50@3 150@10; 4 list 150 150@10; 5 total 150            | 5  | 150 10 ? 50@3 50@3
every  | 0 list 200 50@3 150@10; 4 list 150 150@10; 5 date 150 3           | 5  | 150 10 ? 50@3 50@3
every  | 0 list 200 50@3 150@10; 4 list 150 150@10; 5 total 150; 6 date 150 3 | 6 | 150 10 ? 50@3 50@3
every  | 0 list 200 50@3 150@10; 4 list 100 90@10 60@20; 5 date 100 3 | 5  | 100 10 ? 50@3 50@3
every  | 0 list 200 50@3 150@10; 1 date 199 5; 6 total 199                 | 6  | 199 5+10 ? - -
every  | 0 list 200 50@3 150@10                                            | 11 | 200 - - 50@3,150@10 -
every  | 0 list 200 50@3 150@10; 12 total 10                               | 12 | 10 - - 50@3,150@10 50@3,150@10
every  | 0 list 200 200@3                                                  | 4  | 200 3 lost 200@3 -
every  | 0 list 200 200@3; 1 total 0; 2 total 90                           | 2  | 90 - - - -
every  | 0 list 50 10@3 40@3                                               | 0  | 50 3 50 - -
every  | 0 list 199 49@3 150@10; 1 list 199 100@11                         | 1  | 199 11 100 - -
every  | 0 list 100 90@3 60@10                                             | 0  | 100 3 ? - -
every  | 0 list 100 90@3 60@10; 4 total 100                                | 4  | 100 3+10 ? - -
every  | 0 list 20 50@-1                                                    | 0  | 20 - - 50@-1 -
every  | 0 list 50 50@-1                                                    | 0  | 50 - - 50@-1 -
every  | 0 list 20 50@-1; 1 total 19                                        | 1  | 19 - - 50@-1 50@-1
every  | 0 list 200 50@3 150@10; also 1 list 150 150@10                     | 2  | 150 10 150 - -
euro   | 0 list 100 10@3 90@10                                              | 0  | 100 3 10 - -
hidden | 0 grant 75 25@3                                                    | 0  | 75 3 25 - -
openai | 0 cents 199992 99996@3 99996@10                                    | 0  | 199.99 3 100 - -
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wallet {
    ClaudeApi,
    ClaudeImport,
    OpenAiPlatform,
    GoogleCloud,
}

const WALLETS: [Wallet; 4] = [
    Wallet::ClaudeApi,
    Wallet::ClaudeImport,
    Wallet::OpenAiPlatform,
    Wallet::GoogleCloud,
];

#[derive(Clone, Debug)]
enum Grants {
    Listed(Vec<(i64, i64)>),
    WholeWallet(i64),
    UnknownAmount(i64),
    NotRead,
    OwnDate(i64),
    SubscriptionGrant(Vec<(i64, i64)>),
    Thousandths(Vec<(i64, i64)>),
}

#[derive(Clone, Debug)]
struct Reading {
    second_connection: bool,
    day: i64,
    total: i64,
    grants: Grants,
}

#[derive(Debug)]
struct Case {
    column: &'static str,
    name: String,
    readings: Vec<Reading>,
    viewed: i64,
    expected: String,
}

fn at(day: i64) -> i64 {
    START + day * DAY
}

fn tranche(text: &str) -> Result<(i64, i64)> {
    let (amount, day) = text.split_once('@').ok_or("a part is amount@day")?;
    Ok((amount.parse()?, day.parse()?))
}

fn reading(text: &str) -> Result<Reading> {
    let mut words: Vec<_> = text.split_whitespace().collect();
    let second_connection = words.first() == Some(&"also");
    if second_connection {
        words.remove(0);
    }
    let [day, kind, total, rest @ ..] = words.as_slice() else {
        return Err(format!("not a reading: {text}").into());
    };
    let date = || -> Result<i64> { Ok(rest.first().ok_or("a date is missing")?.parse()?) };
    let tranches = || -> Result<Vec<_>> { rest.iter().map(|part| tranche(part)).collect() };
    Ok(Reading {
        second_connection,
        day: day.parse()?,
        total: total.parse()?,
        grants: match *kind {
            "list" => Grants::Listed(tranches()?),
            "grant" => Grants::SubscriptionGrant(tranches()?),
            "cents" => Grants::Thousandths(tranches()?),
            "whole" => Grants::WholeWallet(date()?),
            "unknown" => Grants::UnknownAmount(date()?),
            "total" => Grants::NotRead,
            "date" => Grants::OwnDate(date()?),
            _ => return Err(format!("unknown reading: {kind}").into()),
        },
    })
}

struct Block {
    title: &'static str,
    table: &'static str,
    old: &'static str,
    before: &'static str,
    after: &'static str,
    left: i64,
}

impl Block {
    fn readings(&self, old: &str, new: &str, day: i64) -> Result<Vec<Reading>> {
        let (list, left) = if day < 3 {
            (self.before, 199)
        } else {
            (self.after, self.left)
        };
        [
            match old {
                "list" => Some(format!("0 {}", self.old)),
                "total" => Some("0 total 200".to_owned()),
                "date" => Some("0 date 200 3".to_owned()),
                _ => None,
            },
            match new {
                "list" => Some(format!("{day} {list}")),
                "total" => Some(format!("{day} total {left}")),
                "date" => Some(format!("{day} date {left} 12")),
                _ => None,
            },
        ]
        .iter()
        .flatten()
        .map(|text| reading(text))
        .collect()
    }
}

const BLOCKS: [Block; 4] = [
    Block {
        title: "dated parts",
        table: PARTS,
        old: "list 200 50@3 150@10",
        before: "list 199 49@3 150@10",
        after: "list 150 150@10",
        left: 150,
    },
    Block {
        title: "mixed with undated money",
        table: MIXED,
        old: "list 200 50@3",
        before: "list 199 49@3",
        after: "list 150",
        left: 150,
    },
    Block {
        title: "one date for the whole wallet",
        table: WHOLE,
        old: "whole 200 3",
        before: "whole 199 3",
        after: "whole 120 20",
        left: 120,
    },
    Block {
        title: "a date without its amount",
        table: UNKNOWN_AMOUNT,
        old: "unknown 200 3",
        before: "unknown 199 3",
        after: "unknown 120 20",
        left: 120,
    },
];

fn grid(wallet: Wallet) -> Result<Vec<Case>> {
    let mut cases = Vec::new();
    for block in &BLOCKS {
        if block.title == "one date for the whole wallet" && wallet == Wallet::ClaudeApi {
            continue;
        }
        for line in block.table.lines().filter(|line| !line.is_empty()) {
            let cells: Vec<_> = line.split('|').map(str::trim).collect();
            let kinds: Vec<_> = cells[0].split_whitespace().collect();
            for ((time, day), expected) in [("before", 2), ("on", 3), ("after", 4)]
                .into_iter()
                .zip(&cells[1..])
            {
                cases.push(Case {
                    column: "every",
                    name: format!("{}: {} then {}, {time}", block.title, kinds[0], kinds[1]),
                    readings: block.readings(kinds[0], kinds[1], day)?,
                    viewed: day,
                    expected: (*expected).to_owned(),
                });
            }
        }
    }
    for line in SEQUENCES.lines().filter(|line| !line.is_empty()) {
        let cells: Vec<_> = line.split('|').map(str::trim).collect();
        let applies = match cells[0] {
            "import" => wallet != Wallet::ClaudeApi,
            "hidden" => wallet == Wallet::ClaudeApi,
            "openai" => wallet == Wallet::OpenAiPlatform,
            _ => true,
        };
        if !applies {
            continue;
        }
        let text = cells[1].split_whitespace().collect::<Vec<_>>().join(" ");
        cases.push(Case {
            column: cells[0],
            name: if cells[0] == "euro" {
                format!("euro: {text}")
            } else {
                text
            },
            readings: cells[1].split(';').map(reading).collect::<Result<_>>()?,
            viewed: cells[2].parse()?,
            expected: cells[3].to_owned(),
        });
    }
    Ok(cases)
}

struct Bench {
    wallet: Wallet,
    db: AccountRegistry,
    service: OwnedLogin,
    clock: Arc<FakeClock>,
    server: UsageServer,
    http: Http,
    _home: tempfile::TempDir,
}

fn ok(body: &Value) -> Route {
    Route::json(200, &body.to_string()).requires_header("authorization", "Bearer fixture-access")
}

impl Bench {
    async fn new(wallet: Wallet) -> Result<Self> {
        let home = tempfile::tempdir()?;
        let path = home.path().join("usage/accounts.db");
        let clock = Arc::new(FakeClock::new());
        let server = UsageServer::start().await?;
        for (path, body) in [
            ("/api/oauth/usage", json!({})),
            ("/api/oauth/profile", json!({})),
            (
                "/api/oauth/usage?cedar_ember=1&skip_spend=1",
                json!({"cedar_ember":{"eligible":false,"grants":[]}}),
            ),
        ] {
            server.serve(Provider::Claude, Method::Get, path, ok(&body));
        }
        Ok(Self {
            wallet,
            db: AccountRegistry::with_vault(&path, MemoryVault::shared())?,
            service: OwnedLogin::new(
                path,
                ProviderEndpoints::real(),
                Arc::<FakeClock>::clone(&clock),
                MemoryVault::shared(),
            ),
            clock,
            http: Http::new(Duration::from_secs(3))
                .with_base(&server.provider_base(Provider::Claude))?,
            server,
            _home: home,
        })
    }

    fn identity(&self, index: usize) -> String {
        match self.wallet {
            Wallet::ClaudeApi | Wallet::ClaudeImport => {
                format!("00000000-0000-4000-8000-{index:012x}")
            }
            Wallet::OpenAiPlatform => format!("org-fixture{index}"),
            Wallet::GoogleCloud => format!("012345-ABCDEF-{index:06X}"),
        }
    }

    fn register(&mut self, index: usize) -> Result<Uuid> {
        self.register_with_primary(index, index)
    }

    fn register_with_primary(&mut self, index: usize, primary: usize) -> Result<Uuid> {
        let identity = self.identity(index);
        let primary_identity = self.identity(primary);
        let label = format!("wallet {index}");
        let provider = match self.wallet {
            Wallet::OpenAiPlatform => UsageProvider::OpenAiPlatform,
            Wallet::GoogleCloud => UsageProvider::GoogleCloudBilling,
            Wallet::ClaudeApi | Wallet::ClaudeImport => {
                return Ok(self.db.add_with_snapshot(
                    &CriticalWrite::begin(),
                    UsageProvider::Claude,
                    None,
                    &label,
                    &CandidateIdentity::OAuth(Some(format!(
                        "11111111-1111-4111-8111-{index:012x}"
                    ))),
                    &SecretBytes::new(b"fixture".to_vec()),
                    (
                        at(-2),
                        &json!({"prepaidPrimary": primary_identity, "resources": {}}),
                    ),
                )?);
            }
        };
        Ok(self
            .db
            .add_browser_snapshot_account(provider, None, &label, &identity)?)
    }

    async fn record(
        &self,
        id: Uuid,
        index: usize,
        currency: &str,
        reading: &Reading,
    ) -> Result<()> {
        if let Grants::Thousandths(parts) = &reading.grants {
            self.capture(id, index, currency, reading, parts).await
        } else if self.wallet == Wallet::ClaudeApi && !matches!(reading.grants, Grants::OwnDate(_))
        {
            self.poll(id, index, currency, reading).await
        } else {
            self.import(id, index, currency, reading).await
        }
    }

    async fn capture(
        &self,
        id: Uuid,
        index: usize,
        currency: &str,
        reading: &Reading,
        parts: &[(i64, i64)],
    ) -> Result<()> {
        let dollars = |amount: i64| json!(f64::from(i32::try_from(amount).unwrap_or(0)) / 1000.0);
        let grants: Vec<_> = parts
            .iter()
            .map(|(amount, day)| json!({"remaining_amount": dollars(*amount), "expires_at": at(*day)}))
            .collect();
        let org = self.identity(index);
        let page: PageSnapshot = serde_json::from_value(json!({
            "url": "https://platform.openai.com/settings/organization/billing/overview",
        }))?;
        let response: CapturedResponse = serde_json::from_value(json!({
            "url": "https://api.openai.com/v1/dashboard/billing/credit_grants",
            "status": 200,
            "request_method": "GET",
            "request_org_header": org,
            "request_billing_account_id": null,
            "body": json!({
                "total_available": dollars(reading.total),
                "currency": currency,
                "grants": grants,
            })
            .to_string(),
        }))?;
        let outcome = extract_openai_platform(&org, &page, &[response], at(reading.day));
        let ExtractOutcome::Ready(payload) = outcome else {
            return Err(format!("no capture: {outcome:?}").into());
        };
        self.service.import_browser_snapshot(id, &payload).await?;
        Ok(())
    }

    async fn import(
        &self,
        id: Uuid,
        index: usize,
        currency: &str,
        reading: &Reading,
    ) -> Result<()> {
        let mut balance = json!({"available_minor": reading.total * 100, "currency": currency});
        let listed = match &reading.grants {
            Grants::Listed(parts) => {
                if let Some(day) = parts
                    .iter()
                    .map(|(_, day)| *day)
                    .filter(|day| *day > reading.day)
                    .min()
                {
                    balance["expires_at"] = json!(at(day));
                }
                balance["credit_parts"] = parts
                    .iter()
                    .map(|(amount, day)| json!({"available": amount * 100, "expires_at": at(*day)}))
                    .collect();
                true
            }
            Grants::WholeWallet(day) => {
                balance["expires_at"] = json!(at(*day));
                true
            }
            Grants::UnknownAmount(day) => {
                balance["expires_at"] = json!(at(*day));
                balance["credit_parts"] = json!([]);
                true
            }
            Grants::NotRead => false,
            Grants::SubscriptionGrant(_) | Grants::Thousandths(_) => {
                return Err("no import states this".into());
            }
            Grants::OwnDate(day) => {
                balance["expires_at"] = json!(at(*day));
                false
            }
        };
        let payload = json!({
            "source": "browser-snapshot",
            "identity": self.identity(index),
            "captured_at": at(reading.day),
            "grants_verified": listed,
            "balance": balance,
        });
        self.service
            .import_browser_snapshot(id, &serde_json::to_vec(&payload)?)
            .await?;
        Ok(())
    }

    async fn poll(&self, id: Uuid, index: usize, currency: &str, reading: &Reading) -> Result<()> {
        let mut body = json!({"amount": reading.total * 100, "currency": currency});
        match &reading.grants {
            Grants::Listed(parts) | Grants::SubscriptionGrant(parts) => {
                let mut rows: Vec<_> = parts
                    .iter()
                    .map(|(amount, day)| {
                        json!({"remaining_amount_minor_units": amount * 100, "expires_at": at(*day)})
                    })
                    .collect();
                let open: i64 = parts
                    .iter()
                    .filter(|(_, day)| *day > reading.day)
                    .map(|(amount, _)| amount)
                    .sum();
                if open < reading.total {
                    rows.push(
                        json!({"remaining_amount_minor_units": (reading.total - open) * 100}),
                    );
                }
                if matches!(reading.grants, Grants::SubscriptionGrant(_)) {
                    for row in rows.iter_mut().take(parts.len()) {
                        row["program_id"] = json!("subscription_api_credit");
                    }
                }
                body["tranches"] = json!(rows);
            }
            Grants::UnknownAmount(day) => {
                body["tranches"] = json!([{"expires_at": at(*day)}]);
            }
            Grants::NotRead => {}
            Grants::WholeWallet(_) | Grants::OwnDate(_) | Grants::Thousandths(_) => {
                return Err("the provider never answers this way".into());
            }
        }
        let org = self.identity(index);
        let profile = if matches!(reading.grants, Grants::SubscriptionGrant(_)) {
            json!({"organization": {"organization_type": "claude_max"}})
        } else {
            json!({})
        };
        self.server.replace(
            Provider::Claude,
            Method::Get,
            "/api/oauth/profile",
            ok(&profile),
        );
        self.server.replace(
            Provider::Claude,
            Method::Get,
            "/api/oauth/organizations",
            ok(&json!([{"uuid": org}])),
        );
        self.server.replace(
            Provider::Claude,
            Method::Get,
            &format!("/api/oauth/organizations/{org}/prepaid/credits"),
            ok(&body),
        );
        let prior = self
            .db
            .snapshots()?
            .into_iter()
            .find_map(|(account, _, snapshot)| (account.id == id).then_some(snapshot))
            .flatten();
        let snapshot = jackin_usage::quota::read(
            UsageProvider::Claude,
            &self.http,
            &Secret::new("fixture-access".into()),
            Some(&org),
            Timestamp(at(reading.day)),
            prior.as_ref(),
        )
        .await?;
        self.db
            .put_snapshot(id, self.db.version(id)?, at(reading.day), &snapshot)?;
        Ok(())
    }
}

fn day_of(value: &Value) -> Option<i64> {
    Some((value.as_i64()? - START) / DAY)
}

fn usd(value: &Value) -> String {
    format!("{}", value.as_f64().unwrap_or(f64::NAN) / 100.0)
}

fn losses<'a>(rows: impl Iterator<Item = &'a Value>) -> String {
    let rows: BTreeMap<_, _> = rows
        .map(|row| (day_of(&row["expires_at"]), usd(&row["available"])))
        .collect();
    if rows.is_empty() {
        return "-".to_owned();
    }
    rows.iter()
        .map(|(day, amount)| format!("{amount}@{}", day.unwrap_or_default()))
        .collect::<Vec<_>>()
        .join(",")
}

fn shown(usage: &Value, snapshot: &Value) -> std::result::Result<String, String> {
    let wallets = usage["credit_balances"]
        .as_array()
        .ok_or("no wallet at all")?;
    let [row] = wallets.as_slice() else {
        return Err(format!("{} entries for one wallet", wallets.len()));
    };
    let date = match (day_of(&row["expires_at"]), day_of(&row["next_expires_at"])) {
        (None, None) => "-".to_owned(),
        (Some(day), None) => day.to_string(),
        (day, Some(next)) => format!("{}+{next}", day.unwrap_or_default()),
    };
    let risk = if row["amount_at_risk_verified"] == false {
        "?".to_owned()
    } else if row["lost"] == true {
        "lost".to_owned()
    } else if row["expires_at"].is_null() {
        "-".to_owned()
    } else if row["parts"].is_array() {
        usd(&row["parts"][0]["available"])
    } else {
        usd(&row["available"])
    };
    if row["per_day"].is_number() != risk.parse::<f64>().is_ok() {
        return Err(format!("a daily amount goes with a verified risk: {row}"));
    }
    Ok(format!(
        "{} {date} {risk} {} {}",
        usd(&row["available"]),
        losses(usage["expired_credits"].as_array().into_iter().flatten()),
        losses(
            snapshot["expiredCreditHistory"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|entry| &entry["resource"])
        ),
    ))
}

fn currency(column: &str) -> &'static str {
    if column == "euro" { "EUR" } else { "USD" }
}

fn rendered(
    view: &UsageView,
    rows: &[BalanceRow],
    ids: &[Uuid],
    case: &Case,
    stored: &Value,
) -> std::result::Result<(), String> {
    let id = *ids.last().ok_or("no account")?;
    let currency = currency(case.column);
    let words: Vec<_> = case.expected.split_whitespace().collect();
    let [total, dates, risk, ..] = words.as_slice() else {
        return Err("the expected cell is not complete".to_owned());
    };
    let rows: Vec<_> = rows
        .iter()
        .filter(|row| ids.contains(&row.account_id))
        .collect();
    let [row] = rows.as_slice() else {
        return Err(format!("{} rows for one wallet", rows.len()));
    };
    let (_, account) = view.account(id).ok_or("no account in the view")?;
    let covered = covered_keys(account);
    if let Some(key) = stored["resources"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, _)| key.as_str())
        .find(|key| {
            (matches!(*key, "platformCredits" | "cloudCredits")
                || key.starts_with("prepaidCredits"))
                && !covered.contains(key)
        })
    {
        return Err(format!("the board would show {key} a second time"));
    }
    if case.column == "hidden"
        && account
            .notes
            .iter()
            .any(|note| matches!(note, Note::SubscriptionCredit { .. }))
    {
        return Err("the hidden entry is shown".to_owned());
    }
    if !row.balance.starts_with(&format!("{total} {currency}")) {
        return Err(format!("balance shows {}", row.balance));
    }
    let days: Vec<i64> = dates
        .split('+')
        .filter_map(|day| day.parse().ok())
        .collect();
    if row.expires_at.map(|date| date.0) != days.first().map(|day| at(*day)) {
        return Err(format!("the row is dated {:?}", row.expires_at));
    }
    let raised = view
        .attention
        .iter()
        .any(|item| matches!(item, Attention::ExpiringBalance { account, .. } if *account == id));
    let due = *risk != "lost"
        && days
            .first()
            .is_some_and(|day| day - case.viewed <= ATTENTION_DAYS);
    if raised != due {
        return Err(format!("needs attention is {raised}, not {due}"));
    }
    let steps: Vec<_> = view::spend_priority_rows(view)
        .into_iter()
        .filter(|step| ids.contains(&step.account_id))
        .collect();
    let advised: BTreeSet<_> = steps.iter().map(|step| step.deadline_at.0).collect();
    let open: BTreeSet<_> = days
        .iter()
        .filter(|day| **day > case.viewed && **day - case.viewed <= ATTENTION_DAYS)
        .map(|day| at(*day))
        .collect();
    if !open.is_subset(&advised) || (ids.len() > 1 && advised != open) {
        return Err(format!("spend first shows {advised:?}, not {open:?}"));
    }
    if let (Ok(due), Some(day)) = (risk.parse::<f64>(), open.first()) {
        let dollars = match currency {
            "EUR" => format!("≈ {:.2} USD", due * USD_PER_EUR),
            _ => String::new(),
        };
        for step in steps.iter().flat_map(|row| &row.steps) {
            if step.deadline_at.0 == *day
                && !(step.spendable.starts_with(&format!("{risk} {currency}"))
                    && step.spendable.contains(&dollars))
            {
                return Err(format!(
                    "spend first names {}, not {risk} {currency} {dollars}",
                    step.spendable
                ));
            }
        }
    }
    Ok(())
}

async fn check(wallet: Wallet) -> Result<()> {
    let mut bench = Bench::new(wallet).await?;
    let cases = grid(wallet)?;
    let mut accounts = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let mut connections = vec![(bench.register(index)?, index)];
        if case
            .readings
            .iter()
            .any(|reading| reading.second_connection)
        {
            let other = cases.len() + index;
            let (id, record_index) = match wallet {
                Wallet::ClaudeApi | Wallet::ClaudeImport => {
                    (bench.register_with_primary(other, index)?, index)
                }
                Wallet::OpenAiPlatform | Wallet::GoogleCloud => (bench.register(other)?, other),
            };
            connections.push((id, record_index));
        }
        if case.column == "hidden" {
            let mut preferences = AccountPreferences::default();
            preferences
                .hidden
                .insert("subscriptionApiCredits".to_owned());
            bench.db.set_preferences(connections[0].0, &preferences)?;
        }
        accounts.push(connections);
    }
    let days: BTreeSet<_> = cases
        .iter()
        .flat_map(|case| {
            case.readings
                .iter()
                .map(|reading| reading.day)
                .chain([case.viewed])
        })
        .collect();
    let mut wrong = Vec::new();
    let mut clock = CLOCK_START;
    for day in days {
        bench
            .clock
            .advance(Duration::from_secs(u64::try_from(at(day) - clock)?));
        clock = at(day);
        for (index, case) in cases.iter().enumerate() {
            for reading in case.readings.iter().filter(|reading| reading.day == day) {
                let (id, identity) = accounts[index][usize::from(reading.second_connection)];
                bench
                    .record(id, identity, currency(case.column), reading)
                    .await?;
            }
        }
        let stored: BTreeMap<_, _> = bench
            .db
            .snapshots()?
            .into_iter()
            .map(|(account, fetched, snapshot)| (account.id, (account, fetched, snapshot)))
            .collect();
        let mut view = view::build(&bench.db, &ViewFilter::default(), Timestamp(at(day)), 0)?;
        for account in view.groups.iter_mut().flat_map(|group| &mut group.accounts) {
            if let Some(connections) = accounts.iter().find(|connections| {
                connections.len() > 1 && connections.iter().any(|(id, _)| *id == account.id)
            }) {
                account.duplicates = connections
                    .iter()
                    .map(|(id, _)| *id)
                    .filter(|id| *id != account.id)
                    .collect();
            }
        }
        let rows = view::balance_rows(&view);
        for (index, case) in cases.iter().enumerate() {
            if case.viewed != day {
                continue;
            }
            let ids: Vec<_> = accounts[index].iter().map(|(id, _)| *id).collect();
            let (account, fetched, snapshot) = ids
                .last()
                .and_then(|id| stored.get(id))
                .ok_or("no account")?;
            let data = jackin_usage::export::snapshot_account(
                account,
                *fetched,
                snapshot.as_ref(),
                at(day),
            );
            let expected = case
                .expected
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let result =
                shown(&data["usage"], snapshot.as_ref().unwrap_or(&Value::Null)).and_then(|cell| {
                    if case.column == "hidden"
                        && data["usage"]["subscription_api_credit"]["linked"] != true
                    {
                        Err("there is no subscription entry to hide".to_owned())
                    } else if cell == expected {
                        rendered(
                            &view,
                            &rows,
                            &ids,
                            case,
                            snapshot.as_ref().unwrap_or(&Value::Null),
                        )
                    } else {
                        Err(format!("got {cell}"))
                    }
                });
            if let Err(problem) = result {
                wrong.push(format!("{}\n    want {expected}\n    {problem}", case.name));
            }
        }
    }
    let mismatches = bench.server.mismatches();
    if !mismatches.is_empty() {
        return Err(format!("{mismatches:?}").into());
    }
    if !wrong.is_empty() {
        return Err(format!(
            "{} of {} cells are wrong ({LEGEND})\n{}",
            wrong.len(),
            cases.len(),
            wrong.join("\n")
        )
        .into());
    }
    Ok(())
}

#[test]
fn oversized_label_and_expired_tranches_stay_bounded_in_snapshot_and_losses() -> Result<()> {
    use jackin_usage::accounts::{AcquisitionMode, ConnectedAccount};
    use jackin_usage::export::snapshot_account;

    let now = START;
    let org = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    let label = format!("Label X{}", "é".repeat(512 * 1024));
    let parts: Vec<Value> = (0..256_i64)
        .map(|index| json!({"available": 100.0, "expires_at": now - 1 - index}))
        .collect();
    let payload = json!({
        "source": "browser-snapshot",
        "identity": org,
        "captured_at": now,
        "grants_verified": true,
        "balance": {
            "available_minor": 25_600.0,
            "currency": "USD",
            "label": label,
            "credit_parts": parts,
        },
    });
    let (_, snapshot) = jackin_usage::snapshot::build_snapshot(
        UsageProvider::Claude,
        org,
        &serde_json::to_vec(&payload)?,
        now,
        None,
        Some(Uuid::parse_str(org)?),
    )?;
    let wallet = &snapshot["resources"]["prepaidCredits"];
    let stored = wallet["label"].as_str().ok_or("missing label")?;
    assert!(stored.len() <= 256, "{}", stored.len());
    assert_eq!(stored.len(), 255);
    assert!(stored.starts_with("Label X"));
    assert_eq!(wallet["expired_parts"].as_array().map(Vec::len), Some(256));
    assert!(serde_json::to_vec(&snapshot)?.len() < 128 * 1024);

    let account = ConnectedAccount {
        id: Uuid::new_v4(),
        provider: UsageProvider::Claude,
        email: None,
        email_source: None,
        label: "Capped".into(),
        position: 0,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::BrowserCapture,
    };
    let exported = snapshot_account(&account, Some(now), Some(&snapshot), now);
    let losses = exported["usage"]["expired_credits"]
        .as_array()
        .ok_or("missing losses")?;
    assert_eq!(losses.len(), 256);
    let total: f64 = losses
        .iter()
        .filter_map(|entry| entry["available"].as_f64())
        .sum();
    assert_eq!(total, 25_600.0);
    assert!(serde_json::to_vec(&exported)?.len() < 256 * 1024);
    Ok(())
}

#[test]
fn huge_finite_part_amounts_do_not_corrupt_credit_outputs() -> Result<()> {
    let now = START;
    let org = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
    let big = 1e308_f64;
    let payload = json!({
        "source": "browser-snapshot",
        "identity": org,
        "captured_at": now,
        "grants_verified": true,
        "balance": {
            "available_minor": f64::MAX,
            "currency": "USD",
            "label": "Prepaid credits",
            "credit_parts": [
                {"available": big, "expires_at": now - 100},
                {"available": big, "expires_at": now - 100},
                {"available": big, "expires_at": now + 900},
                {"available": big, "expires_at": now + 900},
                {"available": big, "expires_at": now + 1000},
            ],
        },
    });
    let (_, snapshot) = jackin_usage::snapshot::build_snapshot(
        UsageProvider::Claude,
        org,
        &serde_json::to_vec(&payload)?,
        now,
        None,
        Some(Uuid::parse_str(org)?),
    )?;
    let wallet = &snapshot["resources"]["prepaidCredits"];
    assert!(
        wallet["expired_parts"].as_array().is_none_or(Vec::is_empty),
        "{wallet}"
    );
    let open = wallet["credit_parts"]
        .as_array()
        .ok_or("missing open parts")?;
    assert_eq!(open.len(), 0);
    assert_eq!(wallet["amount_at_risk_verified"], false);
    assert_eq!(wallet["expires_at"], now + 900);
    assert_eq!(wallet["known_dates"], json!([now + 900, now + 1000]));
    Ok(())
}

#[test]
fn duplicate_expired_tranches_do_not_emit_a_reduced_loss() -> Result<()> {
    use jackin_usage::export::snapshot_account;

    let now = START;
    let org = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";
    let big = 1e308_f64;
    let payload = json!({
        "source": "browser-snapshot",
        "identity": org,
        "captured_at": now,
        "grants_verified": true,
        "balance": {
            "available_minor": big,
            "currency": "USD",
            "label": "Prepaid credits",
            "credit_parts": [
                {"available": big, "expires_at": now - 100},
                {"available": big, "expires_at": now - 100},
            ],
        },
    });
    let (_, snapshot) = jackin_usage::snapshot::build_snapshot(
        UsageProvider::Claude,
        org,
        &serde_json::to_vec(&payload)?,
        now,
        None,
        Some(Uuid::parse_str(org)?),
    )?;
    let wallet = &snapshot["resources"]["prepaidCredits"];
    assert!(
        wallet["expired_parts"].as_array().is_none_or(Vec::is_empty),
        "{wallet}"
    );
    let account = account(UsageProvider::Claude, "Duplicate expired");
    let exported = snapshot_account(&account, Some(now), Some(&snapshot), now);
    let losses = exported["usage"]["expired_credits"].as_array();
    assert!(losses.is_none_or(Vec::is_empty), "{exported}");
    Ok(())
}

#[test]
fn overflowing_coalesced_expired_tranches_are_omitted() -> Result<()> {
    use jackin_usage::export::snapshot_account;

    let now = START;
    let org = "ffffffff-ffff-4fff-8fff-ffffffffffff";
    let parts: Vec<Value> = (0..300_i64)
        .map(|index| {
            let available = match index {
                0 | 1 => 1e308,
                2 => 50.0,
                _ => 1.0,
            };
            json!({"available": available, "expires_at": now - 300 + index})
        })
        .collect();
    let payload = json!({
        "source": "browser-snapshot",
        "identity": org,
        "captured_at": now,
        "grants_verified": true,
        "balance": {
            "available_minor": 255.0,
            "currency": "USD",
            "label": "Prepaid credits",
            "credit_parts": parts,
        },
    });
    let (_, snapshot) = jackin_usage::snapshot::build_snapshot(
        UsageProvider::Claude,
        org,
        &serde_json::to_vec(&payload)?,
        now,
        None,
        Some(Uuid::parse_str(org)?),
    )?;
    let wallet = &snapshot["resources"]["prepaidCredits"];
    let expired = wallet["expired_parts"]
        .as_array()
        .ok_or("missing expired parts")?;
    assert_eq!(expired.len(), 255);
    assert!(
        expired.iter().all(|part| part["available"] == 1.0),
        "{expired:?}"
    );
    assert!(
        expired.iter().all(|part| part["expires_at"] != now - 300),
        "{expired:?}"
    );
    let account = account(UsageProvider::Claude, "Coalesced expired");
    let exported = snapshot_account(&account, Some(now), Some(&snapshot), now);
    let losses = exported["usage"]["expired_credits"]
        .as_array()
        .ok_or("missing losses")?;
    assert!(
        losses.iter().all(|loss| loss["available"] == 1.0),
        "{losses:?}"
    );
    Ok(())
}

fn account(provider: UsageProvider, label: &str) -> jackin_usage::accounts::ConnectedAccount {
    use jackin_usage::accounts::{AcquisitionMode, ConnectedAccount};

    ConnectedAccount {
        id: Uuid::new_v4(),
        provider,
        email: None,
        email_source: None,
        label: label.to_owned(),
        position: 0,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::PolledApi,
    }
}

#[test]
fn split_sums_duplicate_expiry_dates_across_credit_and_expired_parts() -> Result<()> {
    use jackin_usage::export::snapshot_account;

    let now = START;
    let account = account(UsageProvider::Claude, "Split");
    let snapshot = json!({
        "resources": {
            "prepaidCredits": {
                "kind": "balance",
                "label": "Prepaid credits",
                "unit": "usd",
                "currency": "USD",
                "available": 40.0,
                "credit_parts": [{"available": 20.0, "expires_at": now}],
                "expired_parts": [{"available": 10.0, "expires_at": now}],
            }
        }
    });
    let exported = snapshot_account(&account, Some(now), Some(&snapshot), now);
    let losses = exported["usage"]["expired_credits"]
        .as_array()
        .ok_or("missing losses")?;
    assert_eq!(losses.len(), 1);
    assert_eq!(losses[0]["available"], 30.0);
    assert_eq!(losses[0]["expires_at"], now);
    Ok(())
}

#[test]
fn losses_omit_parent_totals_from_expanded_expired_tranches() -> Result<()> {
    use jackin_usage::export::snapshot_account;

    let now = START;
    let account = account(UsageProvider::Claude, "Losses");
    let snapshot = json!({
        "resources": {
            "prepaidCredits": {
                "kind": "balance",
                "label": "Prepaid credits",
                "unit": "usd",
                "currency": "USD",
                "exponent": 2,
                "available": 50.0,
                "amount": 50.0,
                "remaining": 50.0,
                "usd": 50.0,
                "expired_parts": [{"available": 20.0, "expires_at": now - 10}],
            }
        }
    });
    let exported = snapshot_account(&account, Some(now), Some(&snapshot), now);
    let losses = exported["usage"]["expired_credits"]
        .as_array()
        .ok_or("missing losses")?;
    let loss = losses
        .iter()
        .find(|entry| entry["expires_at"] == now - 10)
        .ok_or("missing expired tranche")?;
    assert_eq!(loss["available"], 20.0);
    assert!(loss.get("usd").is_none(), "{loss}");
    assert!(loss.get("amount").is_none(), "{loss}");
    assert!(loss.get("remaining").is_none(), "{loss}");
    assert_eq!(loss["kind"], "balance");
    assert_eq!(loss["unit"], "usd");
    assert_eq!(loss["currency"], "USD");
    assert_eq!(loss["exponent"], 2);
    assert!(loss["label"].is_string(), "{loss}");
    Ok(())
}

#[test]
fn expired_report_skips_hidden_and_unselected_wallets() -> Result<()> {
    use jackin_usage::accounts::SnapshotBundle;
    use jackin_usage::view::build_from_bundle;
    use jackin_usage::view::report::expired_balances;

    let now = START;
    let visible = account(UsageProvider::Claude, "Visible");
    let hidden = account(UsageProvider::Claude, "Hidden");
    let unselected = account(UsageProvider::Claude, "Unselected");
    let mut hidden = hidden;
    hidden
        .preferences
        .hidden
        .insert("prepaidCredits".to_owned());
    let snapshot = json!({
        "resources": {
            "prepaidCredits": {
                "kind": "balance",
                "label": "Prepaid credits",
                "unit": "usd",
                "currency": "USD",
                "available": 20.0,
                "expired_parts": [{"available": 20.0, "expires_at": now - 10}],
            }
        }
    });
    let bundle = SnapshotBundle {
        entries: vec![
            ((visible.clone(), Some(now), Some(snapshot.clone())), None),
            ((hidden, Some(now), Some(snapshot.clone())), None),
            ((unselected, Some(now), Some(snapshot)), None),
        ],
        ..SnapshotBundle::default()
    };
    let view_filter = ViewFilter {
        account: Some(visible.id),
        ..ViewFilter::default()
    };
    let view = build_from_bundle(&bundle, &view_filter, Timestamp(now), 0);
    let losses = expired_balances(&view, &bundle, &ViewFilter::default());
    assert_eq!(losses.len(), 1);
    Ok(())
}

#[test]
fn oversized_expired_tranche_list_is_capped_preserving_lost_total() -> Result<()> {
    use jackin_usage::accounts::{AcquisitionMode, ConnectedAccount};
    use jackin_usage::export::snapshot_account;

    let now = START;
    let org = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let parts: Vec<Value> = (0..300_i64)
        .map(|index| json!({"available": 100.0, "expires_at": now - 1 - index}))
        .collect();
    let payload = json!({
        "source": "browser-snapshot",
        "identity": org,
        "captured_at": now,
        "grants_verified": true,
        "balance": {
            "available_minor": 30_000.0,
            "currency": "USD",
            "label": "Prepaid credits",
            "credit_parts": parts,
        },
    });
    let (_, snapshot) = jackin_usage::snapshot::build_snapshot(
        UsageProvider::Claude,
        org,
        &serde_json::to_vec(&payload)?,
        now,
        None,
        Some(Uuid::parse_str(org)?),
    )?;
    let wallet = &snapshot["resources"]["prepaidCredits"];
    let expired = wallet["expired_parts"]
        .as_array()
        .ok_or("missing expired parts")?;
    assert_eq!(expired.len(), 256);
    assert_eq!(expired[0]["expires_at"], now - 300);
    let total: f64 = expired
        .iter()
        .filter_map(|part| part["available"].as_f64())
        .sum();
    assert_eq!(total, 30_000.0);

    let account = ConnectedAccount {
        id: Uuid::new_v4(),
        provider: UsageProvider::Claude,
        email: None,
        email_source: None,
        label: "Capped".into(),
        position: 0,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::BrowserCapture,
    };
    let exported = snapshot_account(&account, Some(now), Some(&snapshot), now);
    let losses = exported["usage"]["expired_credits"]
        .as_array()
        .ok_or("missing losses")?;
    assert_eq!(losses.len(), 256);
    let exported_total: f64 = losses
        .iter()
        .filter_map(|entry| entry["available"].as_f64())
        .sum();
    assert_eq!(exported_total, 30_000.0);
    Ok(())
}

#[test]
fn oversized_open_tranche_list_is_marked_unverified_and_capped() -> Result<()> {
    let now = START;
    let org = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    let parts: Vec<Value> = (0..300_i64)
        .map(|index| json!({"available": 100.0, "expires_at": now + 1 + index}))
        .collect();
    let payload = json!({
        "source": "browser-snapshot",
        "identity": org,
        "captured_at": now,
        "grants_verified": true,
        "balance": {
            "available_minor": 30_000.0,
            "currency": "USD",
            "label": "Prepaid credits",
            "credit_parts": parts,
        },
    });
    let (_, snapshot) = jackin_usage::snapshot::build_snapshot(
        UsageProvider::Claude,
        org,
        &serde_json::to_vec(&payload)?,
        now,
        None,
        Some(Uuid::parse_str(org)?),
    )?;
    let wallet = &snapshot["resources"]["prepaidCredits"];
    assert_eq!(wallet["amount_at_risk_verified"], false);
    assert_eq!(wallet["expires_at"], now + 1);
    let known = wallet["known_dates"]
        .as_array()
        .ok_or("missing known dates")?;
    assert_eq!(known.len(), 256);
    assert_eq!(known[0], now + 1);
    assert_eq!(known[255], now + 256);
    assert!(
        wallet["credit_parts"]
            .as_array()
            .is_none_or(|parts| parts.len() <= 256)
    );
    Ok(())
}

#[tokio::test]
async fn every_wallet_keeps_its_total_dates_and_losses_through_every_reading() -> Result<()> {
    let mut failures = Vec::new();
    for wallet in WALLETS {
        if let Err(error) = check(wallet).await {
            failures.push(format!("{wallet:?}: {error}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

#[test]
fn partial_expiry_losses_stay_visible_in_details_while_whole_wallet_losses_stay_excluded()
-> Result<()> {
    use jackin_usage::accounts::SnapshotBundle;
    use jackin_usage::view::build_from_bundle;
    use jackin_usage::view::render::{self, Ctx};
    use jackin_usage::view::report::{expired_balances, historical_credit_lines};

    let now = START;
    let partial = account(UsageProvider::Claude, "Partial");
    let partial_snapshot = json!({
        "resources": {
            "prepaidCredits": {
                "kind": "balance",
                "label": "Prepaid credits",
                "unit": "usd",
                "currency": "USD",
                "available": 50.0,
                "credit_parts": [{"available": 40.0, "expires_at": now + 100}],
                "expired_parts": [{"available": 10.0, "expires_at": now - 10}],
            }
        }
    });
    let whole = account(UsageProvider::Claude, "Whole");
    let whole_snapshot = json!({
        "resources": {
            "prepaidCredits": {
                "kind": "balance",
                "label": "Prepaid credits",
                "unit": "usd",
                "currency": "USD",
                "available": 20.0,
                "expires_at": now - 10,
            }
        }
    });
    let bundle = SnapshotBundle {
        entries: vec![
            ((partial.clone(), Some(now), Some(partial_snapshot)), None),
            ((whole.clone(), Some(now), Some(whole_snapshot)), None),
        ],
        ..SnapshotBundle::default()
    };
    let view = build_from_bundle(&bundle, &ViewFilter::default(), Timestamp(now), 0);
    let losses = expired_balances(&view, &bundle, &ViewFilter::default());
    let ctx = Ctx::new(100);
    let (_, partial_quota) = view.account(partial.id).ok_or("missing partial account")?;
    let partial_lines = historical_credit_lines(&view, &ctx, partial_quota, &losses);
    let partial_text = render::plain(&partial_lines);
    assert!(partial_text.contains("lost: 10 USD"), "{partial_text}");
    assert!(
        !partial_text.contains("last known balance"),
        "{partial_text}"
    );
    let (_, whole_quota) = view.account(whole.id).ok_or("missing whole account")?;
    let whole_lines = historical_credit_lines(&view, &ctx, whole_quota, &losses);
    assert!(whole_lines.is_empty(), "{}", render::plain(&whole_lines));
    Ok(())
}
