I have completed my analysis. Here is the review.

---

# Review: round-3 fix for the guarded purge race (`crates/jackin-session` `Session::purge`)

## What the patch changes

A new host lock file `<cache_dir>/sandbox-<sandbox>.lock` (`crates/jackin-session/src/lock.rs:15-17`) is now taken by **both** sides of the race:

- `Session::purge` takes it before the first `locate` and holds it across the work-state inspection, the second `locate`, and `delete_sandbox` (`crates/jackin-session/src/lifecycle.rs:177-188`, post-patch).
- `Session::launch` takes it before `drive()` and holds it for the whole launch, so `Act::Create` and `Act::Replace` (which deletes a same-named sandbox) run inside the critical section (`crates/jackin-session/src/launch/run.rs:178-198`, post-patch).

Both use the same `lock::sandbox_lock(name)` helper, so the same name maps to the same file.

## Status of the earlier findings

| finding | verdict |
|---|---|
| (a) launch/replace/create must be serialized | **Resolved.** `run.rs:178-198` holds `sandbox-<name>.lock` across `drive()`, so `create` (`run.rs:521-537`) and `replace` (`run.rs:638-649`) are inside the same critical section as the purge. The restart path keeps its own `restart-<sandbox>.lock`; that is fine, because a restart neither creates nor deletes a sandbox. |
| (b) delete-time `NotFound` → `AlreadyGone` | **Not resolved.** The arm is still dead in production — see B1. |
| (c) tests must hold the purge inside the window and fail on `main` for a semantic reason | **Resolved, with a caveat.** `a_relaunch_during_a_purge_waits_and_creates_a_fresh_sandbox_after_it` holds the purge at a `Program` op *inside* the work-state inspection, i.e. inside the vulnerable window (between the work check and the delete), and the relaunch can only create a fresh sandbox if the lock spans the delete. On `origin/main` the relaunch joins instead of creating, so the test fails on `assert!(after.created_at.is_some())` — a semantic failure, not a timeout. `a_purge_during_a_launch_waits_and_deletes_the_launched_sandbox` fails on `main` with `AlreadyGone` (the fake inserts the sandbox only after the held `create_sandbox` returns, `crates/jackin-testkit/src/gateway.rs:771-816`), also semantic. Caveat: N2. |
| (d) shared cache dir permissions | **Unchanged, not a regression.** `lock::hold` still calls `create_private_dir_all(cache_dir)`, which chmods the shared cache dir to `0700` (`crates/jackin-core/src/fs.rs:151-178`), while `attach.rs:737` uses `create_dir_all`. The launch already reached `lock::hold` through the workspace/upload locks, so the patch adds no new class of behavior. See N4. |
| (e) lock ordering / deadlock | **No deadlock.** See below. |

## Deadlock and ordering analysis

Every secondary lock is acquired *inside* the sandbox lock, and no path acquires a secondary lock and then the sandbox lock:

- sandbox → account (`launch/run.rs:466-470` → `accounts.rs:1015-1030` → `hold_current` → `account-<name>.lock`)
- sandbox → workspace (`launch/run.rs:521` → `workspace-<name>.lock`; the holder `workspace.rs:186-230` only calls `session.list()`, never the sandbox lock)
- sandbox → upload (`launch/run.rs:948` → `upload-<launch>.lock`), sandbox → hooks (`launch/run.rs:1012` → `hooks-<launch>.lock`), sandbox → image (the buildx tag locks)
- purge takes only the sandbox lock; `AccountDesk` (`accounts.rs:248-268`) takes only account locks.

Because a holder of a secondary lock always already holds the sandbox lock, no cycle can form: a launch waiting for the hooks lock cannot be blocking a launch that waits for the sandbox lock. The fake clock's `sleep` (`crates/jackin-testkit/src/host/clock.rs:118-160`) and the real `flock` (`crates/jackin-core/src/fs.rs:224-267`, `try_lock` conflicts across fds in one process) both behave correctly for in-process concurrency.

**Lock release:** `_held` is a named binding, not `let _ =`, so it is dropped at the end of the enclosing function on *every* path — early `return`, `?`, error, and cancellation — and `FileLock` closes the fd, releasing the flock. `lock::hold` returns `LockError::Cancelled` before acquiring when the token is already cancelled, so the cancelled path never holds the lock. The existing test `a_forced_purge_cancelled_before_dispatch_preserves_the_sandbox` still sees `PurgeError::Cancelled { sandbox }` because the purge maps `LockError::Cancelled` to `cancelled()`.

**Exhaustive matches of the new variant:** `crates/jackin/src/error.rs:198-200` (exit class) and `crates/jackin/src/report.rs:109` are updated; `crates/jackin-tui` formats errors through `error_chain` (`crates/jackin-tui/src/effects.rs:91-93`), so no other match site exists. D17 (no comments) and the nesting threshold of 5 are both satisfied by the new code.

## Findings

**B1 — Blocking — `crates/jackin-session/src/lifecycle.rs:251-255` (post-patch) and `crates/jackin-session/tests/export/purge.rs` (`a_purge_whose_delete_finds_the_sandbox_gone_reports_already_gone`)**

The new arm `Err(GatewayError::NotFound { what: Missing::Sandbox(gone) }) if gone == *sandbox => Ok(PurgeOutcome::AlreadyGone { .. })` is still unreachable in the shipped program, and the new test only proves fake behavior:

- Production: `crates/jackin-openshell/src/grpc/sandbox.rs:459-476` sends `allow_missing: true` **and** maps `GatewayError::NotFound { .. }` to `Ok(())`. `Session::purge`'s `delete_sandbox` therefore can never return `NotFound` against a live gateway.
- Fake: `crates/jackin-testkit/src/gateway.rs:977-990` also returns `Ok(())` for a missing sandbox — it matches live. The only way to produce the error is `Fault::FailNext { op: Delete, error: NotFound { .. } }`, an error no gateway in the system emits.

Consequences: (i) the test asserts a state the program cannot be in, against the repo rule "write new tests only for the behavior that the program builds"; (ii) it inverts the repo's fake rule (`rewrite/API.md:4696`, "if live differs, the check and the fake follow live") — the fake is handed a fault live cannot produce, and the branch live would take is untested; (iii) it splits the operator-visible outcome for one condition: the live path prints "deleted sandbox X", the fault path prints "sandbox X is already gone". Remedy: drop the arm and the test (live already reports `Deleted` for a vanished sandbox), or make the live gateway surface the `NotFound` (drop the `NotFound → Ok` mapping in `grpc/sandbox.rs`) and then document the outcome.

**B2 — Blocking — `rewrite/API.md:2386`, `rewrite/API.md:4690` (U11-11), `rewrite/API.md:1867`**

The public contract is now inaccurate and the new lock is undocumented. U11-11 states that `purge` "takes `AlreadyGone` from the find (absent, unmanaged or `Deleting`)", and the purge paragraph lists the causes of each outcome; the patch adds a second, production-unreachable source for `AlreadyGone` (see B1) without touching either text. The repo documents every lock file individually (`account-<account>.lock` at `rewrite/API.md:1970`, `upload-<launch>.lock` at `rewrite/API.md:2205`, `<cache_dir>/restart-<sandbox>.lock` at `rewrite/API.md:2275`), but the new `sandbox-<sandbox>.lock`, its scope (whole launch, whole purge), and its new failure mode (`PurgeError::Lock`) appear nowhere. The **cross-host residual is also unstated**: the lock is a host-local file under `cache_dir`, so a launch or purge from a second host against the same gateway is still not serialized, and the unguarded window between the second `locate` and the delete remains for that case. The repo's convention is to record such residuals explicitly ("Residual, accepted: …" in `rewrite/DESIGN.md`). At minimum, state the lock, its scope, and the residual; the `decisions.tsv` entry is the orchestrator's to write.

**N1 — Non-blocking — `crates/jackin-session/src/launch/run.rs:178-198` (post-patch)**

The launch holds the sandbox lock for the *entire* launch, including the image build and the wait for `Ready` — neither of which touches the sandbox. A concurrent `jackin purge <name>` now blocks silently for the whole build/ready window, and a purge intended to clean up a stuck sandbox cannot proceed while a launch is stuck waiting for `Ready`. The CLI has no timeout (`crates/jackin/src/commands/purge.rs:24` uses only `app.cancel`), so the user sees a silent hang. Narrowing the lock to the window that actually acts on the sandbox (before the create until the launch's sandbox acts finish), or documenting the wait, would keep the fix and drop the stall.

**N2 — Non-blocking — `crates/jackin-session/tests/export/purge.rs:15-23` and `:540-545` (post-patch)**

`joined_probe` waits for `gateway.calls(GatewayOp::ReadFiles)` to change, but the purge's inspection issues `Find` and `Program` ops, never `ReadFiles` (`crates/jackin-session/src/export/sandbox.rs:190-260`; `Session::locate` uses `find_sandboxes`, `crates/jackin-session/src/service.rs:95-101`). The counter therefore never moves, the probe always dies on the 2 s real-time timeout, and the trailing `for _ in 0..50 { yield_now() }` never executes. The test is still correct — `until_held` already proves the purge is parked inside the vulnerable window — but every run pays 2 s and the helper reads as a synchronization that does not exist. Drop the helper, or wait on an op the purge really issues.

**N3 — Non-blocking — `crates/jackin/src/error.rs:198-200`**

`PurgeError::Lock(LockError::Cancelled)` is unreachable: `purge` maps `LockError::Cancelled` to `PurgeError::Cancelled { sandbox }` (`crates/jackin-session/src/lifecycle.rs:186`), which is what the existing cancelled-purge test requires. The `Lock` variant therefore only ever carries `Fs`/`Path`. The exit-class arm is harmless but dead.

**N4 — Non-blocking — `crates/jackin-session/src/lock.rs:41` vs `crates/jackin-session/src/attach.rs:737`**

`lock::hold` creates the *shared* cache dir with `create_private_dir_all`, which `fchmod`s it to `0700` (`crates/jackin-core/src/fs.rs:175-176`), whereas the restart lock uses `create_dir_all`. The patch adds a call site but does not change the behavior class (the launch already called `lock::hold` for the workspace and upload locks). Align the two or state that the cache dir is private by design.

**N5 — Non-blocking — `crates/jackin-session/src/launch/run.rs:190-197` (post-patch)**

A lock failure is reported as `LaunchStep::Sandbox`, although it happens before any sandbox work; `LaunchStep::Sandbox` is the closest existing step, so this is cosmetic.

## Answers to the specific questions

- **Root cause fixed?** Yes for the same-host case: the check-then-act on the gateway is now fenced by a per-sandbox host lock held by both the purge and the launch, including the launch's create/replace. The cross-host case keeps the old window (B2).
- **Deadlock/ordering?** No deadlock; the order is sandbox → {account, workspace, upload, hooks, image}, and no path takes a secondary lock first.
- **Lock released on every exit path?** Yes — named `_held` binding, RAII `FileLock`, all returns including cancel and error.
- **Cross-host semantic?** The lock is host-local; the residual cross-host window is real and is currently undocumented (B2).
- **New tests fail on `origin/main` for the right reason?** The two concurrency tests fail semantically, not by timeout; the third fails because the arm is missing, but it covers a branch the shipped program cannot reach (B1).
- **D17 / nesting / exhaustive matches?** Clean.

VERDICT: FAIL
