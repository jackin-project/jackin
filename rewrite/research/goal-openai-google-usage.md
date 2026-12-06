# Goal prompt: OpenAI + Google balances in `jackin usage`

Paste the block below into `/goal`.

```text
GOAL: Brainstorm, design, and then IMPLEMENT how to add OpenAI Platform
API-credit balances and Google Cloud credit balances to `jackin usage` (repo
/Users/donbeave/Projects/jackin, branch feature/openshell-native).
Phase 0 (land and verify what exists, BEFORE any research/brainstorming
or new implementation):
a) Make branch feature/openshell-native green (touched-crate nextest,
   clippy, fmt, plus xtask ci if quick), open/update its PR, and merge it
   into main once green - following repo rules (the operator merges PRs;
   prepare everything, surface the PR, and merge only as the repo process
   allows; never force-push).
b) Install the resulting latest jackin on this computer, replacing the
   old installed binary; verify the installed binary is the new build
   (version/path) and that the previous one is gone or shadowed nowhere.
c) Verify end-to-end on the installed binary: `jackin usage` runs,
   Claude prepaid balances + EXPIRING warnings and CLAIMABLE offer
   rendering appear correctly, CLI output is clean and intuitive,
   and the TUI opens with a properly designed, intuitive layout
   (check alignment, expiry/claimable visibility, stale/failed states).
   Fix design/UX defects found here first; this verification is the
   baseline the new OpenAI/Google work must match.
Only after Phase 0 is green and installed do Phase 1.

Phase 1 (brainstorm/design): produce a ranked set of implementable options
per provider with a recommended design, recorded in
rewrite/research/usage-credit-balances.md.
CONFIRMATION GATE (mandatory): before writing any implementation code,
present the recommended design to me and ask whether it looks weird,
awkward, or bad to implement (fragile hacks, ugly account kinds, dishonest
numbers, heavy maintenance). If I object or it smells bad, redesign with my
feedback; only implement after I confirm the design looks sane.
Phase 2 (implementation): implement the confirmed design per AGENTS.md,
with reviewer-approved tests, repo gates, Conventional Commits (commit -s),
push after each commit. Never force-push or merge to main.
Never fabricate balances from APIs that do not expose them.

ESTABLISHED FACTS (verify cheaply, do not re-derive):
- OpenAI Platform credit balance has NO token API: credit_grants returns 403
  for API keys and 401 for ChatGPT access tokens. It is readable only from an
  authenticated browser session (Platform billing + credit-grants pages).
  Verified balance shapes exist for openai-account-1, openai-account-2,
  openai-account-3 Personal orgs ($200 (example) monthly Pro credits, cycle expiry).
  ChatGPT/Codex OAuth vault accounts already exist in jackin (provider codex).
  An org admin key (sk-admin-...) exposes spend (/v1/organization/costs) only.
  Data-sharing free tokens (1M+10M/day) are enrolment state on the same
  Platform org; openai-account-1/2 enrolled (example), openai-account-3 pending.
- Google Cloud Billing has NO credit/balance endpoint (gcloud + API
  discovery verified). The only read is console.cloud.google.com Billing ->
  Credits (google-account-1, account <billing-account-id>, Welcome credit
  300.00 SGD (example) to <end-date>, console-only, authuser-pinned CDP read).
- Jackin already has: Note::Balance{expires_at} + EXPIRING attention
  (bc20d797/8bf9be2d), Note::Offer + CLAIMABLE attention (7d5dfba2),
  browser onboarding flows, hub relay allowlist in provider-core
  http/relay.rs, MiniMax/Kimi dual-credential-kind precedents, OpenRouter
  management-key balance precedent. AGENTS.md rules apply (no comments,
  nextest via mise exec -- mbx, reviewer-approved test plans, commit -s).

BRAINSTORM SCOPE per provider, evaluating at least:
1. Browser-session account kind: store a Platform/Console session via the
   existing onboarding browser flow; poll the billing/credits pages or
   their XHR endpoints headlessly on refresh. Cover session lifetime,
   revocation (Google cookie snapshots are single-use/revoked), passkey/2SV
   re-auth UX, hub relay egress changes, and failure honesty (stale vs
   fabricated readings).
2. Spend-derived estimate: admin-key spend (OpenAI costs API) subtracted
   from known grants; Google billing export / cost reports. State exactly
   what precision is lost and label estimates as estimates in the view.
3. Manual/snapshot import: user-triggered browser capture that writes a
   timestamped snapshot jackin renders with age + expiry. Cover staleness
   warnings so old snapshots never look live.
4. Honest metadata-only: billing-account/org metadata + "browser-only"
   note + claimable offer surface, no balance number.
Score each option on: correctness, staleness, credential risk, maintenance
surface, AGENTS.md fit. Flag explicitly any option that feels weird,
awkward, or bad to implement (session-scraping brittleness, misleading
estimates, credential storage risk) - naming the smell is part of the
design. Recommend one per provider (hybrids allowed) and sketch the
account-kind, snapshot schema, view rendering, attention rules, test plan,
and rollout order. Then STOP at the confirmation gate and ask me:
does this design look sane, or weird/awkward/bad anywhere? Implement only
after my confirmation.

SUBAGENT MODEL POLICY (mandatory): always use the cheapest model and lowest
effort demonstrably good enough; escalate only with evidence.
- muse-spark-1.3 (low): grepping, inventorying existing account kinds,
  onboarding flows, relay rules, and prior provider patterns.
- muse-ember-1.0 (medium): probing Platform/Console XHR endpoints and
  session behaviour, evaluating spend-derived estimation accuracy.
- muse-wonder-1.0 (high): option scoring, recommended architecture,
  snapshot/schema/test-plan design.
- muse-wonder-full-1.0 (last resort only): credential-handling security
  review of any browser-session storage design.
Use a different subagent to review each design draft. Keep prompts free of
secrets (reference keychain slots and 1Password item IDs, never values).
Never print tokens, passwords, session cookies, or magic-link URLs.
Work autonomously and verify before asking me; ask only for true product
tradeoffs or human-only steps (passkey/2SV approval, TCC grants).
```
