# Supervisor handoff — jackin end-to-end verification and repair (2026-11-30)

This handoff covers the **supervisor** side of a long-running task. A separate Codex agent ran the main verification goal; its own checkpoints are listed in section 4 (or marked unknown if it had not reported when this was written). Local machine paths are replaced with placeholders: `<scratch>` (the supervisor's scratch dir), `<supervisor-state>` (its state dir), `<worker-jobs>` (agent-workers job dirs), `<private-run-dir>` (the Codex run's private evidence, intentionally not published).

## 1. Goal and plan

**Original request (owner):** supervise a Codex `/goal` session that verifies and repairs jackin end to end from inside the Rex terminal: prove that every supported coding agent and provider can start a fresh session in an isolated NVIDIA OpenShell sandbox through jackin, find and fix the issues found on the way, and keep the Codex session working until its checklist is closed. The supervisor slept between wake-ups (a watcher on the Codex tab plus a 40-minute review timer), unstuck Codex, and never asked the owner except for a 1Password unlock or Daybreak access.

**Plan changes, in order, and why:**
1. The Codex goal file's ownership rule blocked every live credential, so after ~17 h nothing live had run. The owner authorised live use of idle profiles on the host and local OpenShell infrastructure; Codex was refocused on one live lane per provider.
2. The owner asked to spend expiring quotas of several model providers on meaningful work. The supervisor built a delegation pipeline on the `agent-workers` tool: deep reviews of every jackin crate by cheap models, a consolidated bug backlog, then one small fix per worker, an independent review by a *different* provider, a local gate, and a PR. Cost rule (owner): cheapest capable model, effort medium by default, high only for concurrency/security/design work.
3. Several tooling problems were fixed in `agent-workers` along the way (see section 3).

**Acceptance criteria (from the Codex goal):** every supported provider has a live sandboxed model request or a precise, evidenced blocker; fixes are made and retested; the checklist has every row closed. **Status: not met** — see section 4 for the Codex state.

## 2. Work completed

### jackin pull requests opened by the supervisor pipeline (base `main`)

| PR | State | Change |
|---|---|---|
| #1350 | merged | launch step events stay consistent after `forget_sandbox` |
| #1353 | merged | `jackin shell` exits non-zero when the remote shell does |
| #1357 | merged | stored OpenRouter activity survives a failed activity fetch |
| #1354 | closed (change already in `main`) | `jackin usage --json host` honours the outer `--json` |
| #1352 | closed, **not in main** | TUI reports rejected multi-agent selections — preserved as `checkpoint/supervisor-tui-multi-agent-rejection-20261130` |
| #1355 | closed, **not in main** | Claude usage grants honour `usable_now` — preserved as `checkpoint/supervisor-usage-claude-grant-usable-now-20261130` |
| #1356 | closed, **not in main** | Z.AI percentage-only rows no longer fail the account — preserved as `checkpoint/supervisor-usage-zai-connected-skip-unusable-row-20261130` |
| #1362 | closed (intended behaviour) | Grok Build identifier — the strict match is by design |
| #1358–#1361, #1363–#1378, #1380 | open, ready, CI green | see each PR body (bug, fix, providers, verification numbers) |
| #1379 | open, **CI failing** | Grok on-demand window; needs `.velnor/rust-metadata.json` regenerated |

Why #1352/#1355/#1356 were closed is unknown to the supervisor (closed by someone else; a PR-consolidation process may have folded them into combined PRs). Check before redoing them.

Every PR: one commit chain, `Signed-off-by` the owner, written by a worker model, reviewed by a different provider, gated locally with `cargo fmt --all --check`, `cargo clippy -p <crate> --all-targets -- -D warnings`, `cargo nextest run -p <crate> …`, and `cargo xtask ci --only comments,layers,pins,containers,errors`.

## 3. Remaining work (priority order)

1. **#1379 CI** — first action: regenerate `.velnor/rust-metadata.json` with `velnor-gen generate` (it ships as a Linux binary; run it in the repo's pinned Rust container), commit with `git commit -s`, push. Done when `gh pr checks 1379` is green. Any PR that edits a `Cargo.toml` (P3 below too) needs the same step.
2. **Closed-but-unmerged fixes** — decide whether #1352/#1355/#1356 should be reopened from their checkpoint branches. Done when each is merged or deliberately dropped.
3. **Unfinished fix units** — diffs in `diffs/`, latest reviews in `reviews/`, ready prompts in `prompts/`:
   - `P1r2.diff` (Claude grant malformed `ends_at`) and `P3r2.diff` (Cursor reversed billing bounds): review **PASS**, never gated → gate, then PR (P3 also needs the velnor step).
   - `T5.diff` (testkit terminal ignores `TerminalKind::Exec` argv): review PASS, clippy clean, 1900 tests passed; the `xtask` step was not completed → rerun `cargo xtask ci --only …`, then PR.
   - `L7.diff`/`L7r1.diff` (CLI vs console used-percent for boosted MiniMax windows): source fix judged correct; its test was wrong twice. `reviews/L7-review-with-replacement-test.txt` contains replacement test code through the public `view::build`/`Dashboard::load` → apply source change + that test, gate, PR.
   - `T6.diff` (fake engine fabricates inspect results): round-1 review FAIL; `prompts/T6r2.txt` is the ready round-2 prompt.
   - `P2.diff` (MiMo quota triple not validated): round-1 review FAIL (`unwrap` in a test); round 2 was cancelled.
   - `purge-r3.diff` (guarded purge race): stopped after 3 rounds; `reviews/rv-purge-r3.md` — the new `NotFound→AlreadyGone` arm is unreachable in production (gRPC maps a missing delete to `Ok`), and `rewrite/API.md` lacks the new lock and error. Needs a design decision.
   - `image-r2.diff` (builder vs gateway engine pairing): `reviews/kr-image-r2.md` — the `DOCKER_CONTEXT` path violates design D23. Needs a design decision.
   - T3 (testkit `set_power(Stop)` on a provisioning sandbox): never produced work; prompt in `prompts/`.
4. **Backlog** — `backlog-1.md` and `backlog-2.md` list verified bugs as small units. Done/handled units are listed above; T1, T2, T4, T7–T24 in backlog 2 are untouched (testkit fakes that are more lenient than the real gateway/engine/filesystem; T1/T2 rated critical).
5. **Inferred:** `crates/usage/jackin-usage/src/quota/history.rs` had the same failed-fetch-deletes-history shape as #1357; fixed in #1364.

Known issues vs open questions: the items in 3 marked "needs a design decision" are open questions for the owner; everything else is a known, scoped fix.

## 4. Checkpoint locations

Repository `https://github.com/jackin-project/jackin` (public):

| Ref | SHA | Base |
|---|---|---|
| `refs/heads/checkpoint/supervisor-handoff-20261130` (this handoff) | see the final commit of this branch | `origin/main` at creation |
| `refs/heads/checkpoint/supervisor-tui-multi-agent-rejection-20261130` | `cc0bfed93545c3b5f6d290ea2fb9dee8499999a0` | merge-base with `main` |
| `refs/heads/checkpoint/supervisor-usage-claude-grant-usable-now-20261130` | `6b5043b05f75499fbd2c50426a5d276089a39e17` | merge-base with `main` |
| `refs/heads/checkpoint/supervisor-usage-zai-connected-skip-unusable-row-20261130` | `84d4c8d3150b642e74295b5889ff43c54a31fc67` | merge-base with `main` |
| open PR branches `refs/heads/fix/*` (#1358–#1380) | as advertised on each PR | `main` |

Codex agent checkpoints (published by the Codex agent itself, verified by it with a fresh-clone readback; spot-checked by the supervisor below):

- Primary ref: `refs/heads/checkpoint/codex-integrated-candidate-20261130`, tip `1fbab1785f11dad8d3f175c7e273824a2ec18148` at final cleanup (earlier tip `9308cf07436962c4dcf3a22389516b3a2504d157` is in its history), code snapshot `06ec710ab554387aaaa76975b1e71f6674b02751`, base `fb39306bf99b2ff49d1d8d4cae9c44a9014226b2`.
- Codex handoff: `rewrite/reconciliation/rex-checkpoint-20261130/HANDOFF.txt` on that ref; recovery index of all 72 `refs/heads/checkpoint/codex-*-20261130` refs: `rewrite/reconciliation/rex-checkpoint-20261130/CHECKPOINTS.tsv`.
- Codex goal state at stop (its own summary): matrix 22 D29 rows / 15 supported still to recheck; usage 6/10 fresh observations (Antigravity excluded); model replay 5/15 real supported turns; profiles blocked on ownership; T12 MiMo grant blocked on a fresh claim; OpenShell journeys 0/3 complete; D24 blocked (VM stopped, host capacity); G-FAST on `14c3c8ba` passed fmt and clippy, nextest interrupted; open repairs: profile CAS, T14 formatting, Z.AI malformed windows, Codex detail cadence. Its next step: clone the integrated checkpoint, branch at the exact code SHA, reconcile regression refs, finish G-FAST/G-FULL and a sealed live replay.
- Also published by the Codex agent in its own scope: Termrock `refs/heads/checkpoint/codex-rex-termrock-20261130` (`12872538964b4e877b504550fcbb1351fbc2dfdc`), Sentinel `refs/heads/checkpoint/codex-rex-sentinel-20261130` (`28e9413ca37dba38048b036ba4727333e33421cf`) and `refs/heads/checkpoint/codex-rex-grok-role-20261130` (`e004e64e08d02a2943b4d9b3f2903f114968762a`); the Codex handoff lists their repositories and an exception inventory of what it kept local.
- Left local by the Codex agent on purpose: its private run directory and all credential/account/profile data; a historical Sentinel role revision `f756ae0098ce67cd9c6722dacb5dd97374565656` was not published.

Operational records (goal files, pipeline rules, worker reports, watch log, tooling backlog) are in the **owner's private** `agent-workers` repository on `refs/heads/checkpoint/supervisor-handoff-20261130`, directory `handoff/supervisor-20261130/`. A successor needs read access to that private repository; it holds no credentials.

Not published, on purpose: provider credentials (local encrypted store), the Codex run's private evidence directory, and agent-workers job worktrees (their useful diffs are copied into `diffs/`).

## 5. Getting started

```sh
git clone https://github.com/jackin-project/jackin.git && cd jackin
git fetch origin 'refs/heads/checkpoint/*:refs/remotes/origin/checkpoint/*'
git checkout -b work origin/main
# tooling: mise (pins in mise.toml) and the repo's Rust toolchain
mise install
mise exec -- cargo xtask ci --fast          # the repo's fast gate (see AGENTS.md)
# apply an unfinished unit at its recorded base (diffs/BASES.tsv; all are eb4d6b8), then bring it forward:
git switch -c unit-p1 eb4d6b8aaaedf83afd596bf87122ac0bc154399a
git show origin/checkpoint/supervisor-handoff-20261130:handoff/supervisor-20261130/diffs/P1r2.diff | git apply --index
git commit -s -m "fix(usage): …" && git merge origin/main   # resolve conflicts, then gate
```

Read `AGENTS.md`, `CONTRIBUTING.md` and `BRANCHING.md` first: Conventional Commits, `git commit -s`, no code comments (D17), clippy `excessive-nesting-threshold = 5`, the operator merges PRs, no force pushes.

## 6. Verification and gaps

- Each open PR's gate numbers are in its body; CI state at handoff: all open supervisor PRs green except #1379.
- Load-only flakes seen on a heavily loaded host and also failing on clean `main`: `a_128_mib_line_does_not_grow_process_memory`, and a SIGKILL of `omp_host_launch_uses_the_injected_world_home_instead_of_the_ambient_home` (passes in isolation).
- The full workspace gate was never run by the supervisor (host load); CI is the gate of record for each PR.
- Unknown: why #1352/#1355/#1356 were closed.
- The unfinished diffs were made against `eb4d6b8` (recorded per diff in `diffs/BASES.tsv`); verified from a fresh clone that P1r2, P3r2 and T5 apply cleanly there. They do not all apply to current `main` directly.

## 7. Partial work kept for reference (WIP, not reviewed to PASS)

`diffs/wip-unreviewed-partial/` holds partial fixes whose workers timed out; base `eb4d6b8`. Each is a starting point, not a finished fix:

- `bundle.diff` — `git bundle create` failures mapped to "partial clone"; Kimi review FAIL (`reviews/kr-bundle.md`).
- `uf-report.diff` — usage report robustness (credential-read failure wipes last-good usage, unbounded `Retry-After`, cache failure fails the whole report); review in `reviews/zr-uf-report.md`.
- `uf-device.diff` — device sign-in aborting on one transient 5xx; failed before review.
- `endpoint.diff` — an alternative gateway-endpoint leak fix; the Codex agent's own fix (`checkpoint/codex-endpoint-20261130`) supersedes it, but this one also limits the `openshell` CLI argv to `scheme://authority` with transfer tests — check whether Codex's version covers that.
