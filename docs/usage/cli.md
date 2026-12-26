# Usage connections from the CLI

Run `jackin account usage connect` with the provider ID. Interactive authentication needs a terminal. API keys, authorization responses, management keys and proxy credentials go into the prompts. Jackin stores credentials in the operating system credential store. On Linux, unlock a Secret Service collection in the host login session. On macOS, unlock the login Keychain.

On macOS, choosing **Always Allow** for Jackin in the Keychain dialog remembers access to the requested credential item. Each account has its own credential, and macOS can ask again after a local rebuild changes the executable. [Apple Keychain access controls](https://support.apple.com/guide/mac-help/kychn002/mac)

```sh
jackin account usage connect claude
jackin account usage connect codex
jackin account usage connect muse
jackin account usage connect grok
jackin account usage connect kimi --region global
jackin account usage connect kimi --auth device --region global
jackin account usage connect zai
jackin account usage connect minimax --region cn
jackin account usage connect minimax --auth device --region cn
jackin account usage connect mimo --region sgp
jackin account usage connect antigravity
jackin account usage connect opencode
jackin account usage connect openrouter
```

Claude and ChatGPT open a browser on the host. Finish sign-in there or paste the complete response that includes the state from this request. ChatGPT offers device authorization when its callback port is unavailable. Muse, Grok and OpenCode display a code. Press Enter to open the verification page. For OpenCode, choose the workspace in the provider's authorization flow. When using SSH, the browser must be able to reach the callback listener for a loopback flow.

For Grok, sign in with the xAI account linked to your eligible X subscription to read the Grok CLI billing pool. For Z.ai Global, use the Personal Coding Plan key. [Grok Build eligibility](https://x.ai/news/grok-build-cli) · [Z.ai key types](https://docs.z.ai/devpack/notice/api-key-management)

For Kimi and MiniMax, select `global` or `cn` to match the coding plan. For MiMo Token Plan, select `cn`, `sgp` or `ams` and enter a Token Plan key. Omit the MiMo region to connect the separate regular-key balance product. For an international MiMo personal Token Plan, match the endpoint in your console to Singapore (`sgp`) or Europe (`ams`). [MiMo cluster guide](https://mimo.mi.com/docs/en-US/tokenplan/Token%20Plan/quick-access)

For the Gemini and Claude quotas on your **Google AI Ultra** subscription, run `jackin account usage connect antigravity --status-line`. Follow the prompt to start the Antigravity CLI with the status-line hook and sign in to the Google account you entered. If your hook already runs `jackin usage antigravity-statusline` against the same usage database as the connect command, keep using Antigravity. Jackin completes enrollment after the first quota report and keeps recording reports as Antigravity sends them. [Antigravity CLI status line](https://antigravity.google/docs/cli/statusline)

If the same Google account has a direct sign-in connection with a missing credential, status-line enrollment converts that connection in place and keeps its ID. Jackin rejects the enrollment if the direct credential is present or the credential store returns another error. To move a status-line connection to direct sign-in when direct sign-in is available, use `jackin account usage connect antigravity` for the same Google account. Jackin updates the existing connection in place.

Direct sign-in follows the OpenUsage Antigravity browser flow with S256 PKCE, the same Google installed-app OAuth client, a loopback callback on port 51121, and identity, plan, and quota lookups. For connections made through direct sign-in, `jackin usage refresh` reads quotas from Google even after Jackin restarts or Antigravity closes. A failed refresh keeps the previous reading and shows its observation time and the error.

## Manage a connection

The listing gives the stable ID used by subsequent commands. Rename changes the display name. Reconnect or replace a key to keep the ID, ordering and metric preferences. Connect a second account when the identity or workspace differs.

```sh
jackin account usage ls
jackin account usage ls --wide
jackin account usage ls --json
jackin account usage ls --org chainargos
jackin account usage rename "$account_id" "Work account"
jackin account usage reconnect "$account_id"
jackin account usage replace-key "$account_id"
jackin account usage rm "$account_id"
```

Without `--json`, `ls` prints a table with the provider, account, plan, status and flags. A flag such as `duplicate` marks two connections for the same account. Stable IDs appear only with `--wide` or `--json`. `--wide` also adds the fetch time and the last error. The old tab-separated output is gone.

```text
PROVIDER                 ACCOUNT               PLAN                 STATUS         FLAGS
Claude                   work@example.com      Ultra                stale 13h 57m
ChatGPT / Codex          home@example.com      Pro 200              stale 13h 57m
Antigravity (Google AI)  personal@example.com  Google AI Ultra      stale 1d 7h    duplicate
Antigravity (Google AI)  personal@example.com  Google AI Ultra      failing 1d 5h  duplicate
```

An account that needs a new sign-in is listed with a pointer to `jackin account usage reconnect <id>`. Browser-capture accounts (`openai-platform`, `google-cloud-billing`) show `browser-capture` in `FLAGS`. Fresh snapshots have no warning banner or capture footnote. Stale and never-captured accounts show a `Browser` warning and the `jackin usage capture <id>` command.

Local removal deletes the usage connection. Workspace execution bindings and gateway credentials have their own lifecycle under `jackin account`.

## Read and refresh usage

```sh
jackin usage
jackin usage --json
jackin usage providers
jackin usage providers --json
jackin usage providers antigravity
jackin usage details --provider antigravity --json
jackin usage details
jackin usage details --provider claude
jackin usage details --account "$account_id" --json
jackin usage snapshot --provider codex
jackin usage snapshot --account "$account_id"
jackin usage snapshot --json
jackin usage refresh
jackin usage refresh --account "$account_id"
jackin usage refresh --json
jackin usage share
jackin usage --org chainargos
```

Use `jackin usage providers` to list products even before connecting your first account. Select **Antigravity (Google AI)** to track the Gemini and Claude quotas on a personal Google AI subscription. The output is a table with each product's ID, its account count and a note, such as a duplicate connection. An **Info** line explains that the Gemini app (web) has no usage source, because Jackin does not track chat limits and does not connect Gemini Code Assist.

```text
PROVIDER                 ID           ACCOUNTS  NOTE
Claude                   claude              2
Antigravity (Google AI)  antigravity         2  same account connected twice
OpenRouter               openrouter          1

Info  Gemini app (web): chat limits are not tracked; there is no usage source.
      Google AI plan quotas appear under Antigravity (Google AI).
```

In the catalog JSON, each product has an `id`, `name`, `account_count` and `status`. A status of `connected` means at least one account is saved. A product with no saved accounts is `not_connected` when Jackin supports a connection, or `unavailable` with an `unavailable_reason` when it cannot read that product. Listing the catalog succeeds on an empty installation.

Use `jackin usage details` to inspect all saved accounts side by side in text. Filter by provider or stable account ID. Add `--json` for numeric readings, quota reset times, and available model, day, and billing histories. The details command can run offline.

The usage dashboard opens with any saved announcements, then **Now** for immediate work and **Look at** for issues to check. **Needs attention** lists failed readings, claimable resets, duplicate connections, browser capture issues and expiring balances without a matching step in **Spend first**. Polled accounts show the retry time when recorded. If you need to sign in again, the report shows the reconnect command. Browser capture shows a manual recovery command and any active rate-limit hold. A **Stale** line summarizes old readings. **Spend first** shows the spending order. The details command expands the individual accounts. Accounts are grouped by provider. Below 120 columns, each account is a card. Wider terminals use tables. Each account shows its plan, its freshness, and a bar for its main limit with the percentage used and the reset as both a relative and a local time. Secondary windows, credits and reset inventory are indented below the main limit. The percentage is always the amount used, and a reading too close to a bound shows `>99%` or `<1%`. Color appears only on a terminal. `NO_COLOR` and `TERM=dumb` turn it off.

```text
Usage · Sat 19 Dec 2026 12:41 (+07) · 5 accounts · 3 providers

Announcements (your hints) · remove: jackin usage hint rm <id>
  Claude · assumed refill around Mon 21 Dec 07:00 · in about 1d 18h
    west@example.test
    87654321 · Estimate · https://status.example.test/estimate
  OpenAI · refill by Sun 20 Dec 07:00 · within 18h 19m
    north@example.test
    12345678 · First region · https://status.example.test/first
    north@example.test, south@example.test, east@example.test
    a1b2c3d4 · Capacity reset
      https://status.example.test/weekly/scheduled-maintenance-and-capacity
    e5f60718 · Maintenance ends · https://status.example.test/end

Now      OpenAI · north@example.test · Weekly · until Sun 07:00 · needs 3.7%/h
         OpenAI · south@example.test · Weekly · until Sun 07:00 · needs 3.5%/h
Look at  5 old readings

Stale  all 5 readings, fetched 1h 0m ago · jackin usage refresh

Spend first (4)
  1  OpenAI · north@example.test · Weekly 34% used
     Start now · until Sun 07:00 (hint) · 18h 19m left · needs ~16h
     pace 3.7%/h
  1  OpenAI · south@example.test · Weekly 36% used
     Start now · until Sun 07:00 (hint) · 18h 19m left · needs ~15h
     pace 3.5%/h
  2  Claude · west@example.test · Weekly >99% used
     Start by Mon 06:59 · until Mon 07:00 (hint) · 1d 18h left · needs ~1m
     pace 0.1%/h
     1. Burn weekly; needs ~1m
     └─ 1 ready weekly reset · in 6d 0h · Fri 12:41
        2. Keep until after the expected reset; claim at cap, before Fri 12:41
  3  OpenAI API · billing-with-a-long-identity@example.test · 500 USD Balance
     Start by 28 Dec 12:41 · until 29 Dec · 10d 0h left
     [API key] Spend before 29 Dec
  Ordered by latest safe start · Equal ranks can run in parallel
  Needs: burn time if a full weekly window takes 24h
  Pace: %/h that uses the window up in time
  until … hint: your hint, not the provider

Subscriptions (4)

Claude                                                                 1 account
  west@example.test                                    stale · fetched 1h 0m ago
    Weekly           ███████░ >99% used   3d 3h  Tue 16:00  hint Mon 07:00
    └─ Weekly reset  1 ready              6d 0h  Fri 12:41

OpenAI                                                                3 accounts
  north@example.test                                   stale · fetched 1h 0m ago
    Weekly           ███░░░░░  34% used   3d 3h  Tue 16:00  hint Sun 07:00
    └─ Session       █░░░░░░░  10% used   3h 0m  Today 15:41

  south@example.test                                   stale · fetched 1h 0m ago
    Weekly           ███░░░░░  36% used   3d 3h  Tue 16:00  hint Sun 07:00
    └─ Session       █░░░░░░░  10% used   3h 0m  Today 15:41

  east@example.test                                    stale · fetched 1h 0m ago
    Weekly           ████████ 100% used   3d 3h  Tue 16:00
                     at limit · hint Sun 07:00
    └─ Session       █░░░░░░░  10% used   3h 0m  Today 15:41

Balances (1)

OpenAI API                                                             1 account
  billing-with-a-long-identity@example.test                          stale 1h 0m
    Balance  500 USD  10d 0h · 29 Dec
```

`usage details` adds the window length and exact amounts. Per-day history is in its `--json` output. Add `--json` to any of these commands for the machine-readable form, which is the only JSON path. `jackin usage snapshot` and `jackin usage refresh` print text by default. A stale reading is labeled on its own card. Snapshot and share commands read persisted data using read-only SQLite WAL connections. Manual refresh contacts providers that support polling and batches browser-capture accounts through the Jackin browser extension bridge. Jackin skips browser capture when the extension is disconnected, the provider requires sign-in, or a refresh runs on a schedule. These skips leave the last refresh status intact. Accounts fed by the Antigravity status-line hook (`push_status_line`) also skip provider reads. Only a real refresh failure exits non-zero. A rejected refresh preserves the last successful reading and reports that reading's age with the error. Snapshots become stale ten minutes after polling and 24 hours after browser capture. The console updates polling accounts while it runs. For existing execution-account sources, request an explicit host read with `jackin usage host`.

## Announcements

When you save reset hints, `jackin usage` and `jackin usage snapshot` show **Announcements (your hints)** before **Now**. Each provider appears once. Hints share an event when their kind, timing, and status match. A reset due **by** a time can arrive earlier. A time range counts down to its start, then to its end. Check the affected accounts and follow the link beside each hint ID and note.

A refill hint can bring a spending deadline forward. In **Subscriptions**, the provider's reset time comes first. A marker such as `hint Sun 08:05` identifies the affected window. `at limit` means the reading reached the limit. A saved reset hint leaves the spending order alone.

Once Jackin observes a reset, that account drops out of the announcement. If the time passes without confirmation, refresh the readings or remove the hint with `jackin usage hint rm <id>`. Concealing names also hides notes and links.

## Spend first

`jackin usage` and `jackin usage snapshot` show a **Spend first** table when something expires within the horizon: weekly windows that reset within 14 days, expiring credit balances and reset cards. It orders the work by the latest safe start. For each row, jackin subtracts the time needed to burn the remaining quota from its deadline. Rows with the earliest start come first.

The burn time rests on one assumption: a full weekly window takes 24 hours to burn, so one seventh of the window. A 30-day window scales the same way, and a window with no stated length counts as a week. A balance counts as 24 hours of work due at its expiry. Work for one account forms a chain. A reset that expires soon after the window resets, or a second balance, adds to the work due by its expiry, so jackin starts early enough to burn, claim and burn again. A spare reset that expires well after the window resets adds no work and shows as "claim only at cap". A reset is sized by the window it restores, so a session reset adds no work, and a reset that restores nothing usable yet, such as a model reset while the overall weekly window is exhausted, adds none either. Its plan says when claiming becomes useful. A capped window with a reset that expires before the fresh window can burn to the cap is claimed now, because a claim after the rollover would come too late. A balance that expires before the burn after the rollover is due is spent before that burn. A chain of claims that crosses the rollover includes the refilled window in its work.

A window can also be limited by another one. A scoped pool, such as a model-specific weekly window, is capped by the account's overall weekly window. A short window, such as a five-hour session, that is exhausted delays the start until it unlocks. A row stays only when at least 10% of a window is usable.

| Column | Meaning |
| --- | --- |
| `#` | Rank. Rows with the same number start within two hours of the first row of their group and can run in parallel. Higher numbers come next. |
| `Start` | `now`, `by Sat 12:00` (available now; start no later than this) or `from Wed 03:29` (cannot start before this; `jackin usage plan` also shows the latest start). Only the first row of an account shows it. |
| `Account`, `Spend` | Provider and account, followed by the window and percentage used or the credit available. |
| `Until`, `Time left` | The local deadline and the time remaining. A `hint` beside the deadline identifies a saved hint. |
| `Needs`, `Pace` | Estimated burn time and the percentage of the window to use per hour. A dash means the figure is unavailable. |

A shortfall shows how much more time the work needs at full pace. Follow-up steps and reset instructions appear below the row. Below 120 columns, or when a timing column needs more room, Jackin stacks each row. A long identity in a wide table can occupy its own line. `jackin usage plan` lists the same accounts in the same order with more detail on the spending steps.

In JSON, each `spend_priority` and `spend_plan` entry carries `start` (`"now"`, `"by"` or `"from"`), `start_by` and `available_at` as Unix seconds. `start_by` is the latest safe start. `available_at` is the earliest start: now, the unlock time of a capped short window, or the rollover of a capped window. `start` is `from` whenever `available_at` is later than now, `by` when the work is available now but must start by `start_by`, and `now` when it should start at once. The rank still follows the later of `available_at` and `start_by`. Entries keep `rank`, `parallel_count`, `run` and `required_pct_per_hour`. Schema 4 removes `urgency` and `pace_ratio`.

A `spend_priority` row sets `deadline_at` from its earliest step that carries work or gates work, so a spare reset that expires sooner never sets the deadline. A claim that waits for a weekly window to reset and can still be made before the credit expires is mandatory: it sets the deadline and raises the alert. Only a reset that cannot be claimed before it expires, such as a claim that stays blocked until after the expiry, or a reset that no quota needs, is spare. A row whose steps are all spare resets sets `spare` to `true` (the field is absent otherwise), takes its deadline from its earliest step and raises no spend alert in the app.

One schedule produces `start_by`, the order of the steps and the lead step. A claim is due when it is made, so the burn after a claim does not have to finish before the credit expires, and `start_by` counts every wait before a rollover and every burn between claims. When no start meets every deadline, `start_by` equals now and the plan says to start at once. A phase of `spend_plan` that claims resets lists them in `reset_credits`, one `{number, count}` entry per reset number, so resets that share a kind and an expiry keep every number and how many were claimed. `reset_credits` replaces `reset_number`.

## Organizations

An organization groups usage accounts. Jackin keeps organizations in the jackin config under `[organizations.<name>]`, so `jackin usage` works without a config file.

```sh
jackin org create chainargos
jackin org assign chainargos alexey@example.com "$account_id"
jackin org unassign chainargos alexey@example.com
jackin org rename chainargos acme
jackin org rm acme
jackin org ls
jackin org ls --json
```

An account is an email or a stable usage account ID. An email covers every provider connected with that email, now and later. Emails compare without regard to case and match the email that `jackin usage` shows. An ID covers one connection and wins over an email assignment. An account belongs to at most one organization: assigning one that another organization holds moves it and says so on stderr. `org rm` leaves the accounts alone. `org ls` shows each organization, its members, how many connections each matches, and the connected accounts in no organization.

Add `--org <name>` to `jackin usage`, `snapshot`, `plan`, `details`, `refresh`, `providers` and `share`. It combines with `--provider` and `--account`. With `--org`, no output, count, error or refresh request involves an account of another organization, and a refresh skips hub sync. The text header names the organization, and the JSON report carries a top-level `organization` field. An unknown organization and an organization with no matching account exit 2.

## Capture browser usage

Build the Jackin Manifest V3 extension for Chromium browsers from the repository root.

```sh
(cd extensions/jackin-usage && bun run build)
```

Open `chrome://extensions`, enable **Developer mode**, and select **Load unpacked**. Choose `extensions/jackin-usage/dist`, copy the extension ID, and register it with `jackin usage browser-bridge install --extension-id <id>`. Reload the extension after registration.

With the provider account signed in, open or reload its OpenAI Platform billing page or Google Cloud Billing account page once. This lets the extension initialize the OpenAI session or learn the Google billing requests it needs for background refresh. Keep the browser and extension running for refreshes. You can close the billing tab once the page has loaded.

When connecting an account, enter its OpenAI organization ID beginning with `org-`, or its Google Cloud Billing ID in the form `012345-ABCDEF-678901`. You can also paste a Google resource name beginning with `billingAccounts/`.

Refresh all connected accounts or capture one OpenAI Platform or Google Cloud Billing account by its stable ID.

```sh
jackin usage refresh
jackin usage capture "$account_id"
```

To import a saved browser-capture payload, pipe its JSON to `jackin usage capture`. Claude prepaid-credit captures use this stdin import path.

```sh
cat capture.json | jackin usage capture "$account_id"
```

Use `jackin usage redeem` to redeem an eligible account reset. Select the displayed reset and confirm the prompt. Jackin checks eligibility again before submitting the request. A Z.AI reset the provider has not unlocked yet shows as queued, is left out of the ready count and cannot be redeemed until it becomes the next one. A MiniMax device account lists each unexpired reset card as a full reset. Redeeming a reset spends one card. A MiniMax key account lists no resets, because the card endpoint accepts a login token only. Reading, refreshing and exporting usage never redeems a reset.

## Connect a hub

```sh
jackin account usage hub connect hub.example.org:8317
jackin account usage hub ls
jackin account usage hub sync "$hub_id"
jackin account usage hub replace-key "$hub_id"
jackin account usage hub rm "$hub_id"
```

The connect prompt asks for the CLIProxyAPI management key. Jackin mirrors enabled Claude, ChatGPT and Grok logins that have an auth index. Sync updates membership and preserves local names. A management-key refusal stops further requests using that key. Replace it to reconnect. Removing the local hub also removes its mirrored usage accounts. Provider tokens stay on the server.

## Network proxy

Run `jackin usage proxy` and enter an HTTP, HTTPS or SOCKS5 proxy URL. Include proxy credentials in the hidden prompt when needed. The OS vault holds the URL. Run `jackin usage proxy --off` to remove the setting. Browser sign-in pages use the browser's own network settings.

See the [terminal walkthrough](terminal-walkthrough.md) for the keyboard controls and the [dashboard guide](dashboard.md) for display settings.

## Snapshot JSON schema 4

`jackin usage --json`, `jackin usage snapshot --json`, `jackin usage refresh --json`, and `jackin usage details --json` emit the same `schema: 4` JSON contract. Read-write registry opens enable SQLite `WAL` mode, while read-only commands (`usage`, `snapshot`, `details`, `share`) open the local SQLite database strictly read-only (`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NOFOLLOW`) without mutating journal mode or opening the credential store. Times are Unix seconds in UTC.

| Field | Meaning |
| --- | --- |
| `schema` | Integer schema version, currently 4. |
| `generated_at` | Time jackin read the database. |
| `organization` | Present only with `--org`: the organization name. |
| `accounts` | Array of matching accounts in saved order. |
| `providers` | In `jackin usage --json`, the same product inventory as `jackin usage providers --json`. |
| `account.id`, `account.provider`, `account.label` | Stable UUID, provider ID and user-visible name within each array entry. The snapshot export includes account labels. Use `usage share` for a redacted report. |
| `acquisition` | Acquisition mode: `"polled_api"`, `"push_status_line"`, or `"browser_capture"`. |
| `freshness` | Freshness state: `"never_read"`, `"fresh"`, `"stale"`, or `"past_reset"`. |
| `fetched_at`, `expires_at`, `stale` | Last successful fetch, its freshness deadline (10 minutes for `polled_api` and `push_status_line`; 24 hours for `browser_capture`), and whether that deadline has passed or a meter has rolled over. An account awaiting its first snapshot has `stale: true` and omits both timestamps. |
| `oldest_reset_at` | Present when `freshness` is `"past_reset"`; earliest expired `resets_at` among primary meters. |
| `outcome` | Structured last outcome: `{"state":"ok"}`, `{"state":"failed","kind":...,"message":...,"retry_at":...,"recovery":...}`, or `{"state":"skipped","reason":...,"retry_at":...}`. Skip reasons include `push_feed_only`, `within_poll_cooldown`, `rate_limit_hold`, `browser_not_connected`, `browser_sign_in_required`, and `browser_on_demand_only`; skipped accounts never emit `"failure"`. |
| `usage` | Null before the first successful fetch. Otherwise an object with optional `plan` and a `resources` map keyed by metric ID. |
| `resources.<id>` | A reading with `kind` (`consumption`, `balance`, `amount`, `quota`, or `offer`) and `unit`. Numeric fields depend on the metric. These may include `used`, `limit`, `available`, `remaining`, `amount`, `window_seconds`, `resets_at`, `expires_at`, and `rolled_over: true` when past reset. Monetary readings can include `currency`. |

A reported zero is a number. An omitted field or resource has no reported value. Utilization and remaining fractions use a scale of 0–1. Remaining percentages use 0–100. Currency readings in minor units include an exponent (2 means hundredths). OpenRouter USD readings are the exception: they are exact decimal strings in major units, described in the next section. A quota can report a provider status such as `unlimited`, `not_in_plan` or `exhausted`. Reset inventory can include an ordered `resources.rateLimitResets.expires_at` array. Grant identifiers and private history ledgers stay in the local account store.

### Exact amounts

OpenRouter amounts are exact decimals. Jackin reads each amount from the response text and never converts it to a floating-point number, so `0.004` and `0.10000000000000001` keep every digit through the stored snapshot, `jackin usage --json`, `jackin usage details`, `jackin usage host` and the host cache. USD amounts in a connected OpenRouter snapshot are decimal strings in major units, such as `"used":"0.0042"`, with no `exponent`. Counts and token totals stay numbers. Readers accept numbers and decimal strings.

| Case | Behavior |
| --- | --- |
| Precision | At most 38 digits after dropping leading and trailing zeros, and at most 38 digits after the decimal point. Adding or subtracting two amounts also refuses operands that need more than 128 bits to line up, even when the result would fit. |
| Exponent | JSON exponent notation is expanded exactly: `1.5e-7` is `0.00000015`. Zero with any exponent is `0`. |
| Overflow | A value or a sum beyond the precision, such as `1e-39` or `1e40`, fails the read with "a number in the response is out of range". Jackin never rounds, saturates or truncates an amount. |
| Not a number | `null`, booleans, empty text and text that is not a decimal (`n/a`, `NaN`, `inf`) count as not reported. Text such as `" 7.5 "` or `"2.5e-3"` is a number. |
| Negative amounts | A key remainder, balance, budget spend or connected period spend below zero is read as zero. `jackin usage host` shows a negative key, daily, weekly or monthly spend as reported. A negative or unreadable activity amount rejects that activity read. The days that did not need reading stay as they were. |
| Rounding | Only presentation rounds: percentages, pace marks, the `K`, `M`, `B` and `T` captions for amounts of 10,000 or more, and the text cards of `jackin usage` and `jackin usage details`, which read each amount as a floating-point number to draw it. `--json` keeps every digit. `jackin usage share` shows an integer amount as an integer and any other amount as a floating-point number. |

Exit 0 indicates at least one matching account has a stored snapshot. Exit 4 means the selected accounts have no stored snapshot, including an empty installation. Both can produce valid JSON. Invalid filters and filters matching zero accounts exit 2. Active refresh can return exit 1 with the last stored snapshot on stdout and the refresh error on stderr. Cancellation exits 130.
