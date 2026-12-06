# Usage credit balances: extraction specification

Purpose: record exactly how prepaid / free / monthly credit balances were
extracted per provider on 2026-12-06, so `jackin usage` can be extended to
more providers, wallet types, and account kinds later. No secret value is
recorded here; only shapes, endpoints, and procedures.

## 1. Balance taxonomy to model

- Wallet kinds observed: purchased prepaid (no expiry), subscription promo
  tranche (expires at cycle end), credit-program promo (fixed date),
  subscription-linked API credit (OpenAI, monthly), free-trial welcome
  credit (Google, fixed window).
- Canonical resource emitted by a provider read:
  `{kind:"balance", unit:"<currency-lower>"|"usd"|"credits", available:<number>,
  exponent:<minor-unit exponent>, expires_at:<epoch seconds|null>,
  label:"<wallet label>"}`.
- View rule: `Note::Balance.expires_at` carries the earliest expiring
  tranche; `Attention::ExpiringBalance` fires when `amount > 0` and
  `0 < expires_at - now <= 14 days`. Already-expired handling and
  stale/failed grouping are still open design points.

## 2. Anthropic (Claude Console prepaid)

### Verified endpoint (browser session)

```
GET https://platform.claude.com/api/organizations/{orgUuid}/prepaid/credits
Cookie: sessionKey=<value>            (single cookie, no cookie dump)
anthropic-client-platform: web_console
x-organization-uuid: {orgUuid}
```

Scope rule (critical): the `.claude.ai` sessionKey reads the subscription
org; the `.platform.claude.com` sessionKey reads the prepaid API org.
Cross-use returns HTTP 403 `permission_error`.
`GET /api/organizations` (same auth headers) works with either session.

Canonical response shape (sanitized, example values only):

```json
{
  "amount": 10000,
  "currency": "USD",
  "amount_without_scoped_credits": 0,
  "tranches": [
    {"remaining_amount_minor_units": 5000,
     "granted_amount_minor_units": 10000,
     "granted_at": "2026-01-01T00:00:00Z",
     "expires_at": null,
     "program_id": "prepaid_additional_usage_individual",
     "currency": "USD"}
  ],
  "promo_tranches": [
    {"remaining_amount_minor_units": 10000,
     "granted_amount_minor_units": 10000,
     "granted_at": "2026-01-01T00:00:00Z",
     "expires_at": "2026-02-01T00:00:00Z",
     "program_id": "subscription_api_credit"}
  ],
  "next_expires_at": "2026-02-01T00:00:00Z"
}
```

Parsing rules used in jackin (commit 8bf9be2d): available = top-level
`amount` when present, else sum of `remaining_amount_minor_units` across
`tranches` + `promo_tranches`; earliest expiry = min non-null tranche
`expires_at` (ISO via `json_epoch`), else `next_expires_at`; aggregate
only (no per-program resources, to avoid double-counting).

Adjacent billing endpoints seen in the billing page JS, all 403 under a
wrong-scope session: `/prepaid/credit_expiry`, `/prepaid/auto_recharge`,
`/credit_offers?kind=api_credit_bundle`, `/billing_details`
(permission name `BillingCreditGet = "billing:credit:get"`).

### OAuth candidate (NOT verified live)

```
POST https://platform.claude.com/v1/oauth/token
{grant_type:"refresh_token", refresh_token, client_id:
 "<client-id>", scope:"user:profile user:inference"}
GET  https://api.anthropic.com/api/oauth/organizations/{orgUuid}/prepaid/credits
Authorization: Bearer <access_token>; anthropic-beta: oauth-2025-04-20
```

Rotation is single-use: on 200, write `refresh_token` back to the same
keychain slot (`security add-generic-password -U`, service
`org.jackin.usage.accounts`) and verify read-back before any other call.
Observed 2026-12-06: repeated HTTP 429 `rate_limit_error`; after a long
gap HTTP 400 `invalid_grant` ("Refresh token not found or invalid") for
the stored claude-account-2 token, so the OAuth prepaid shape is still unconfirmed.
Jackin therefore reads prepaid only when an org UUID is known
(`ctx.org`), restores the cached `prepaidCredits` resource on any failure,
and stamps `prepaidReadAt` (3600s throttle) on success/other errors,
not on network errors (mirrors the resets pattern in quota/claude.rs).

### Getting a Console session per account (magic link)

1. One isolated headful Chrome lifetime (CDP port 9223, loopback,
   throwaway `user-data-dir`). Gmail FIRST, then the magic link, because
   links expire in 10 minutes.
2. Gmail: import Google cookies (see §5) or password-login
   (account chooser → password from `op` → Next). A 2SV/passkey screen
   stops the flow for a human.
3. `platform.claude.com/login` → type email → "Continue with email" →
   page says "click the link sent to <email>".
4. Poll Gmail up to 90s for subject "Your secure link to the Claude
   Console is here"; click the FIRST (newest) row with a real CDP mouse
   click; the anchor is in an iframe — collect anchors from the main
   document and every iframe `contentDocument`, match
   `/magic-link|magic_link/` or claude host + /sign in/i text. Print only
   `origin + pathname` of the link, never the full URL.
5. Follow the link in the same profile, then in-page `fetch` the
   organizations + prepaid endpoints with `credentials:"include"`.
   Screenshot `platform.claude.com/spending/billing` as second evidence.
Aliases for claude-account-2/3/4 deliver into the claude-account-1
Gmail mailbox, so one mailbox serves all four logins (example mapping).

Failure modes recorded: Chrome cookie snapshots are revoked after first
reuse in another browser ("Signed out" account chooser); copying a whole
Chrome profile does not preserve the Gmail session (device-bound
cookies); the 1Password Google password for claude-account-1 was
rejected by Google ("Wrong password") during verification while the
google-account-1 password worked in the same harness.

## 3. OpenAI (Platform API credits, subscription-linked)

What does NOT work:
- `GET https://api.openai.com/v1/dashboard/billing/credit_grants` with a
  normal API key: 403. With a ChatGPT `accessToken` (from
  `GET https://chatgpt.com/api/auth/session` with the decrypted ChatGPT
  cookie jar): 401 `invalid_api_key`. Cookie-mode auth also fails.
- Platform login page JS-click on the account chip does nothing; a real
  CDP mouse click (`Input.dispatchMouseEvent`) at the chip rect (found
  by filtering elements containing the email to width 200–800,
  height 30–140, smallest area) completes SSO silently when the
  auth.openai.com unified session exists in the imported cookies.

Working extraction (CDP, isolated Chrome):
1. Import decrypted cookies for `%openai%`, `%chatgpt%`, `%google%`
   hosts from the account's Chrome profile (see §5).
2. Navigate `https://platform.openai.com/settings/organization/billing/overview`,
   mouse-click the account chip, wait for the billing page.
3. Read DOM text: overview shows `API credit balance $X`,
   `Next expiration: $X on <date>`, and `Subscription benefit /
   ChatGPT subscription linked` when the org is linked.
4. Navigate `/settings/organization/billing/credit-grants` and read the
   grants table text: per row Received / State (Available|Inactive) /
   Balance `$remaining / $granted` / Expires. Header shows
   `$used / $total-granted` for the wallet.
Example (illustrative values only): openai-account-1 $200 (example)
exp <expiry-date> (prior $50 (example) grant inactive),
openai-account-2 $200 (example) exp <expiry-date> (prior $100
(example) inactive). Pro subscription credits are monthly, expire at cycle end,
no rollover; purchased credits expire ~1 year.

Provider design note: ChatGPT/Codex OAuth vault accounts already exist
in jackin (provider `codex`), but Platform billing has no token API;
any jackin support needs a browser-session account kind (precedents:
MiniMax/Kimi dual-kind onboarding, OpenRouter key-class detection), or
an org admin key (`sk-admin-...`) which only yields spend
(`GET /v1/organization/costs`), never balance.

## 4. Google Cloud (free-trial / welcome credit)

No balance API exists: `cloudbilling.googleapis.com/v1` billingAccounts
methods are get/list/patch/create + subAccounts/projects; `gcloud
billing` exposes accounts/projects only; responses carry name/open/
displayName/currencyCode and per-project `billingEnabled`, never credit.
Verified by gcloud + API discovery document for google-account-1,
billing account <billing-account-id> (example currency SGD, open).

Working extraction (CDP, isolated Chrome):
1. Password-login via explicit identifier URL so the right account is
   chosen among remembered ones:
   `https://accounts.google.com/v3/signin/identifier?continue=<console-url>&Email=<account-email>&flowName=GlifWebSignIn&flowEntry=ServiceLogin`,
   password from `op`, Next.
2. Multiple signed-in accounts shift `authuser` indexes; after login the
   session landed at `authuser=2`. Always pin `?authuser=<n>` matching
   the target account, otherwise a different account's passkey
   challenge (`challenge/pk`) hijacks the navigation.
3. Read `https://console.cloud.google.com/billing/{accountId}/credits?authuser=<n>`
   DOM: banner `Free trial status: $X credit and N days remaining`, table
   columns Credit name / Status / Percent remaining / Remaining value /
   Original value / Type / Credit ID / Start / End.
Example (illustrative values only): Welcome credit 300.00 SGD
(example), 100% remaining, <start-date> → <end-date>, Credit ID
`FreeTrial:Credit-<billing-account-id>`.
Jackin guidance: honest metadata only (billing account + browser-only
note) until an official API exists; never fabricate a balance.

## 5. Chrome cookie decryption (macOS, Chrome 158)

```
cp "<profile>/Cookies" /tmp/copy.db        (DB is locked while Chrome runs)
key = PBKDF2-HMAC-SHA1(password = `security find-generic-password
      -s "Chrome Safe Storage" -a "Chrome" -w`,
      salt "saltysalt", 1003 iterations, 16 bytes)
value = AES-128-CBC(key, IV = 16 space bytes).decrypt(ct[3:])
        where ct = encrypted_value and ct starts with "v10"
plaintext has a 32-byte prefix; cookie value = plaintext[32:]
```

Profiles (example mapping): Profile 2 = openai-account-1 ChatGPT
session holder (Google identity google-account-1), Default =
google-account-2, Profile 1 = google-account-3. Always re-map profile→account from
live session probes (e.g. `chatgpt.com/api/auth/session` user email),
not from folder names alone.

CDP harness facts: `--remote-debugging-port=9223
--remote-debugging-address=127.0.0.1 --user-data-dir=<throwaway>
--no-first-run --window-size=1400,950`; kill leftovers with
`pkill -f remote-debugging-port=9223` between runs; Google cookie
snapshot import is single-use (revoked afterwards); `Input.insertText`
types passwords, but fetch secrets without `.trim()` beyond the
trailing newline (passphrases may contain spaces).

## 6. Jackin seams for future wallet types

- Provider read: `crates/usage/jackin-usage/src/quota/<provider>.rs`
  emits `resources["<walletKey>"] = {kind:"balance", ...}`; throttle
  with a `<wallet>ReadAt` top-level stamp; restore the prior nested
  resource explicitly (restore() only copies top-level keys).
- Org/identity: `ctx.org` is the organization UUID already
  (`identity = "<accountUuid>/<orgUuid>"`); skip the wallet read
  silently when absent.
- Hub egress: `HubProvider::allows` in
  `crates/usage/jackin-usage-provider-core/src/http/relay.rs` — exact
  path-segment + UUID validation, reject query/fragment; mirror any new
  endpoint here or hub accounts starve.
- View: `Note::Balance { expires_at }` in view/model.rs, built in
  view/build.rs `balance()`; renderers in view/card.rs, view/detail.rs,
  view/report.rs, presentation.rs, dashboard/reading.rs, TUI board.rs
  must all show expiry; `EXPIRY_ATTENTION_SECS = 14 days`.
- Currency exponent: zero-decimal JPY/KRW/VND/CLP/ISK/UGX/BIF/DJF/GNF/
  KMF/PYG/RWF/VUV/XAF/XOF/XPF → 0; three-decimal BHD/IQD/JOD/KWD/LYD/
  OMR/TND → 3; else 2; non-3-letter currency drops the resource.
- Tests: harness tests through the public read path (jackin-testkit
  `UsageHarness` routes), canonical sanitized fixtures pinned to the
  real API shape; independent reviewer must approve the test plan
  (AGENTS.md) and see tests fail on broken code.
- Commits on `feature/openshell-native`: bc20d797 (feature), 8bf9be2d
  (review amendments). Live-verification status per provider is in the
  session table of 2026-12-06; Anthropic OAuth prepaid and all
  session-cookie wallet reads remain unverified against live APIs.

## 7. Addendum 2026-12-06 (passkey unblock, final verified balances)

Gmail access was recovered via passkey, not password: Google offers
"Use your passkey" under "Try another way" for claude-account-1.
Flow: identifier URL with `Email=` prefilled -> Next -> Try another way
-> Use your passkey -> human approves (Touch ID) in the isolated CDP
Chrome -> Gmail session persists in that throwaway profile. In the
SAME Chrome lifetime, all Claude magic-link flows then succeed; between
Claude accounts, delete only claude-domain cookies
(`Network.getAllCookies` + `Network.deleteCookies` for /claude/
domains) and POST `/api/auth/logout`, keeping the Gmail session.
The subscription org returns prepaid HTTP 403 under the prepaid API
org session (scope rule in §2); the Individual Org reads 200.

Verified balance shapes (amounts/dates below are round example
values marked as examples, not live account data; granted / spent /
remaining, expiry):
- Anthropic claude-account-1 (<org-uuid>): 600.00/100.00/500.00 SGD
  (example) purchased, no expiry; example-org (<org-uuid>):
  200/0/200 USD (example), exp <expiry-date>.
- Anthropic claude-account-2 (<org-uuid>): 200/0/200 USD (example)
  granted <grant-date>, exp <expiry-date>. Subscription org
  <org-uuid> prepaid 403.
- Anthropic claude-account-4 (<org-uuid>): 200/0/200 USD (example)
  granted <grant-date>, exp <expiry-date>. Subscription org
  <org-uuid> prepaid 403.
- Anthropic claude-account-3 (<org-uuid>): 200/0/200 USD (example)
  granted <grant-date>, exp <expiry-date>. Subscription org
  <org-uuid> prepaid 403.
- OpenAI openai-account-1 Personal (<org-uuid>): 200/0/200 USD
  (example) exp <expiry-date> (prior $0 (example) grant inactive;
  wallet header example only). A second API org exists in the org
  chooser but is not the subscription-linked org; its prepaid
  balance was not separately read.
- OpenAI openai-account-2 Personal (<org-uuid>): 200/0/200 (example)
  exp <expiry-date> (prior grant inactive, example).
- OpenAI openai-account-3 Personal (<org-uuid>): 200/0/200 (example)
  exp <expiry-date> (prior grant inactive, example).
- Google google-account-1 (<billing-account-id>): Welcome
  300.00/0/300.00 SGD (example), <start-date> -> <end-date>.
OpenAI org lesson (example org names): at first Platform login an org chooser appears
(example-org vs Personal); subscription credits live only on the
ChatGPT-linked Personal org.

## 8. Claimables registry (claim / setup / redeem surfaces)

Track every surface where value must be claimed, enrolled, redeemed,
or set up - not only balances. Jackin capability (commit 7d5dfba2):
resource `{kind:"offer", state:"eligible|claimed|enrolled", value,
unit, expires_at, detail}` -> `Note::Offer` + `Attention::Claimable`
for eligible offers. Providers should emit offers alongside balances.

Known surfaces (status 2026-12-06):
- OpenAI data-sharing free tokens: Platform -> Data controls ->
  Sharing -> "Share inputs and outputs" = Enabled for all projects
  (ANY_ROLE) -> Save -> Content Sharing Agreement checkbox -> Submit.
  Reward: 1M tokens/day flagship + 10M/day mini/nano on shared
  traffic. Page then reads "You're enrolled for complimentary daily
  tokens." Save without the agreement modal silently reverts.
  openai-account-1 (<org-id>) and openai-account-2
  (<org-id>) enrolled during verification with user consent
  (verified: enrolled banner + ANY_ROLE persists after reload).
  openai-account-3 Personal org: enrolment attempted, Google SSO passkey
  ceremony in the isolated profile did not complete; enrol manually
  via Platform -> Data controls -> Sharing when next signed in.
- OpenAI subscription API credits: auto-granted monthly to the ONE
  ChatGPT-linked org (Personal); org chooser appears at first login.
- OpenAI Promotions + "Free trial" pages under Billing: check for
  promo codes / trial offers per org (none claimed).
- Anthropic Ultra/Max API credit: claimable 7 days after subscribing,
  one linked Console org, cycle-end expiry. Billing page calls
  GET /credit_offers?kind=api_credit_bundle and exposes
  settings.oc_overage_credit_claimed (claude-account-1 = true/claimed, example).
- Anthropic prepaid auto-recharge (/prepaid/auto_recharge) and
  credit_expiry policy: setup surfaces that change balance behaviour;
  record state, do not toggle without consent.
- Redeemable reset grants (already tracked): Claude cedar_ember,
  Codex rate-limit resets, Z.AI resets - same claimable pattern with
  expires_at; redeem is a state-changing POST, track only.
- Google free trial: Upgrade button converts trial to full account;
  remaining credit usable after upgrade - track days/value remaining.
- Google committed use discounts (CUDs): purchase/commit surface,
  Credits page excludes active CUDs (Commitments page).
Rule: never claim/enrol/redeem automatically; surface CLAIMABLE with
expiry and let the human decide, exactly like EXPIRING balances.
