## Why

Re-open of #1454 (closed) for issue #1431, stacked on #1460 (`feat/issue-1430`). The macOS usage app needs a Rust client that finds the installed `jackin`, reads its usage JSON, applies the exit-code policy, and builds safe Terminal scripts (ARCHITECTURE section 3.3).

## What

Merge of the parked branch of #1454 (head 258df913) and `origin/feat/issue-1430`; no other code changes. The only conflict was `.velnor/rust-metadata.json` (both the `values` and `runner` test targets kept, in name order). `crates/usage/jackin-usage-client/tools/` stays deleted, as on #1460 (the fixture recorder moved to a follow-up).

Contents are as in #1454: `locate.rs`, `run.rs` (exit-code policy, process-group SIGINT then SIGKILL, output caps), `action.rs` (POSIX-quoted Terminal scripts), and the real-binary contract test `crates/jackin/tests/cli/usage_client.rs`.

Review history of #1454:
- Security review: PASS at 240cf286.
- Two later fixes: `try_wait` before signalling, plus a group sweep while members remain (ffdbcf75, 258df913); sentinel for the login-shell probe.

Old PR red/green evidence: with the SIGKILL step removed locally, `nextest run -p jackin-usage-client timeout` gave `3 tests run: 1 passed, 2 failed` (`timeout_escalates_to_sigkill_for_a_child_that_ignores_sigint`, `timeout_sweeps_descendants_that_outlive_a_leader_that_exited_on_sigint`), exit 100; restored afterwards.

## Proof

On the merged branch:
- `clippy -p jackin-usage-client --all-targets -- -D warnings`: rc=0
- `nextest run -p jackin-usage-client`: `105 tests run: 105 passed, 0 skipped`, rc=0
- `nextest run -p jackin --test cli usage_client`: `2 tests run: 2 passed, 317 skipped`, rc=0
- `xtask ci --only layers,comments,pins,errors`: rc=0
- The red/green SIGKILL check above was not re-run here (inherited from #1454).
- `xtask ci --fast` left to CI.

## Review round 3 (head 48fa1b8c): fixes and API changes

Design (binding decision J1): the login-shell probe is enrichment, never a gate.

API changes (for J2):
- `Install` is opaque: private fields, accessors `path()`, `version()`, `commit()`, `source()`, `login()`. Only `locate`/`locate_in` build one, and every spawn takes a `Binary` that `Binary::check` validated, so `read_overview`, `refresh`, `read_details` and `terminal_script` cannot run an unchecked binary.
- `LoginEnv` is now `Probed { xdg_config, xdg_cache }` or `Unavailable { reason: ProbeFailure }`; new `ProbeFailure` is `Timeout | NonZeroExit | NoMarker | SpawnFailed`.
- `ClientError::LoginShellTimeout` is removed. A slow or failing login shell never turns a binary that discovery found into an error (discovery first; the probe fills `Install::login`, and names a `jackin` path only when discovery found nothing).
- `Label::parse` also rejects Unicode Zl, Zp and Cf.
- Behavior: probe success is exit 0 plus the `jackin_probe=end` line; successes are cached, a `Timeout` is remembered 60 s, other failures are retried. A probe timeout, cancel or drop sweeps the probe's process group; a successful probe leaves rc daemons alone. A run's post-exit drain is a fixed 250 ms from the leader's exit; a leader that exited with a grandchild holding stdout returns its output and the group is swept (it was `Timeout`). `Binary::check` also rejects a parent directory (of the path and of its resolved target) writable by group or others. Probes run with an environment allowlist. The login-shell `jackin_path` must be named `jackin`; `SHELL` must pass the same check.
- D01: the only exempt spawn site is now `crates/usage/jackin-usage-client/src/run/spawn.rs` (was all of `run.rs`).
- `rewrite/API.md` has a new "Public API of `jackin-usage-client`" section; `.velnor/rust-metadata.json` regenerated.

Finding -> test (all red on 48fa1b8c, green now):
- Code 1 slow login shell hid jackin: `a_hung_login_shell_never_hides_a_binary_that_discovery_found`
- Code 2 / chatty rc: `a_chatty_rc_background_job_cannot_hold_a_finished_probe_open`, `a_chatty_background_job_cannot_keep_a_finished_run_open`
- Code 3 failed probe cached: `a_failed_probe_is_unavailable_with_its_reason_and_is_never_cached`
- Code 4 XDG pair untested: `the_xdg_directories_of_the_config_reach_the_binary_through_the_public_reads` (real binary, seeded account in the config XDG dir)
- Code 5 / security R2: `a_timed_out_probe_is_remembered_...`, `a_timed_out_probe_leaves_no_process_...`, `cancelling_a_probe_leaves_no_process_...`, `a_spared_run_that_times_out_sweeps_the_whole_group`
- Code 6 wall-clock bounds: removed; the SIGINT cancel test raced (see below)
- Code 7 / N4 D01 scope: `repo_gates` containers test, `Binary` type
- Code 8 / N2 SHELL: `a_login_shell_that_cannot_be_trusted_is_not_run`
- Security R1: opaque `Install` (unconstructible outside `locate`)
- N1: `the_probes_run_with_an_allowlisted_environment`; N3: `a_candidate_in_a_directory_that_group_or_others_can_write_is_skipped_and_reported`, `a_symlink_into_a_directory_...`; N5: `labels_with_control_characters_empty_or_too_long_are_rejected`
- Question 1 (leader exit 0 + grandchild): `a_grandchild_holding_stdout_after_the_leader_exited_zero_gives_the_output_and_is_swept`

SIGINT cancel test: it published its pid, then started `sleep`; the cancel could land between fork and exec of `sleep`, where the child still carries the shell's trap handler and swallows SIGINT, so the run waited the whole grace (5.04 s). Reproduced 1 of 2 runs with the old script; the test now blocks in a shell builtin (`read` on a FIFO) with a 3600 s grace under a watchdog, 300 of 300 stress runs pass.

Open trade-off: `/opt/homebrew/bin` is mode 775 (group admin) on a default Homebrew install, so the parent-directory rule rejects a Homebrew `jackin` there, as it rejects a `SHELL` under it; relax `WRITABLE_BY_OTHERS` in `run/spawn.rs` if that is not wanted. Path-based spawn keeps a residual check-then-exec window (N6).

## Done when

- [x] `nextest run -p jackin-usage-client` exits 0
- [x] `nextest run -p jackin --test cli usage_client` exits 0
- [x] `grep -rn "Command::output\|unsafe " crates/usage/jackin-usage-client/src` prints nothing (as in #1454; not re-run)
- [ ] `xtask ci --fast` exits 0 (left to CI)
- [x] SIGKILL-removal red check (evidence from #1454)

Closes #1431

Old PR: https://github.com/jackin-project/jackin/pull/1454

🤖 Generated with [Claude Code](https://claude.com/claude-code)

