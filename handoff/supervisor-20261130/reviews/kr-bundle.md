Review complete. I verified the diff against origin/main sources, call sites, test helpers, and the design docs (git binary is unavailable in this environment, so git-stderr assumptions in the new tests could not be executed, only reasoned about).

## Does it fix real bugs at the root?

Yes, both halves target root causes, not symptoms:

- **Claude host-login error masking** (`crates/jackin-session/src/credentials.rs:1152`): on main, `read_claude_host_login` discards *any* file error and reports only the keychain outcome, so a corrupt/oversized `.credentials.json` with no keychain entry surfaces as "no claude host login is available" (CLI) or `MissingCredential`/`HostLoginStoreUnsupported` (sync). The fix keeps the keychain fallback but makes a present-but-broken file win the error merge via `unusable_login`, with the right priority (cancellation > broken file > absent file defers to store). `sync_claude_login` (`crates/jackin-session/src/accounts.rs:1419`) then classifies these as `AccountError::Credential`, which carries the path. Both call sites of `read_claude_host_login` are updated; no other callers exist.
- **Bundle failure misclassification** (`crates/jackin-session/src/project/bundle.rs:53`): on main every non-zero `git bundle create` exit is reported as `UnsupportedProject::PartialClone` (corrupt object store, disk-full, etc.). The fix gates the refusal on `remote.*.promisor=true` plus a `rev-list --objects --missing=print` probe, else reports `ProjectFailed` with the git stderr. The existing partial-clone test still classifies correctly (real `--filter` clones set `remote.origin.promisor=true`), and no pre-bundle step reads blob contents, so the tamper-based test hits the bundle step as intended.

**Tests vs origin/main**: all three new tests fail on main (accounts test: error lacks the path / is `HostLoginStoreUnsupported`; CLI test: stderr is "no claude host login is available"; refuse test: error is `PartialClone`, not `ProjectFailed`). With the diff they pass by construction — helpers (`Tamper`, `Point::AfterOpen`, `launch_over`, `failure`, `Harness`, `ScriptedProgram::Security`, unscripted→`Spawn`→`KeychainUnavailable`) all check out. One unverifiable assumption: `output.as_str().contains(&oid)` depends on git's exact corrupt/missing-object stderr wording.

## Findings by severity

**Medium**
- `crates/jackin-session/src/project/bundle.rs:49` (new `missing_objects`) and `:31` (`promisor_remote`): `ProcessError` is swallowed (`let Ok(..) else { return false }` / `matches!`). A cancellation arriving during the probe is discarded and the launch reports `ProjectFailed` (exit class Failure) instead of `Cancelled` — a misclassification the pre-diff code could not produce, since it propagated `capture` errors with `?`.
- `crates/jackin/src/commands/account.rs:74`: the catch-all rewording regresses the common "not logged in at all" case (file absent + keychain empty) from the accurate "no claude host login is available" to "the claude host login is unusable: the host credential store has no usable login". It also newly exposes the pre-existing misnomer "auth.json is invalid at .credentials.json" (`AuthJsonInvalid`'s Display hardcodes "auth.json", `credentials.rs:176`) to Claude users. The fix should distinguish "nothing found" from "found but broken", as the session layer now does.

**Low**
- `rewrite/DESIGN.md:136` still defines partial clone as "detected when `git --no-lazy-fetch bundle create` fails" — the diff narrows that rule, contradicting the design authority, and records no decision in `rewrite/decisions.tsv` (required by AGENTS.md; only the orchestrator may edit DESIGN.md, so this needs orchestrator follow-up to land).
- `crates/jackin-session/src/project/bundle.rs:49`: a genuine partial clone whose probe `rev-list` exits non-zero (e.g. `tree:0` filter where a needed commit can't be parsed) now falls back to `ProjectFailed` — the old misclassification persists in the opposite direction; acceptable heuristic, but unacknowledged and untested.
- New probes add two git invocations (one `Pace::Long`) on every bundle-failure path; harmless but unbounded on huge repos when the user is waiting on an error.

## Unfinished

- No update to `rewrite/DESIGN.md:136` or entry in `rewrite/decisions.tsv` for the changed partial-clone detection rule (repo rules require this).
- The cancellation-preservation gap in the two new probe helpers (should map `ProcessError::Cancelled` to a propagated cancel, not `false`).
- The CLI message change has no test for the plain no-login case, so the "unusable" wording regression is unpinned; the `CredentialError::Fs(_)` arm in `accounts.rs` is also untested.
- Per AGENTS.md, new tests require independent reviewer approval of the test plan and observed fail/pass runs — no evidence of that in the diff.

VERDICT: FAIL
