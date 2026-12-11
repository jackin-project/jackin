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

## Done when

- [x] `nextest run -p jackin-usage-client` exits 0
- [x] `nextest run -p jackin --test cli usage_client` exits 0
- [x] `grep -rn "Command::output\|unsafe " crates/usage/jackin-usage-client/src` prints nothing (as in #1454; not re-run)
- [ ] `xtask ci --fast` exits 0 (left to CI)
- [x] SIGKILL-removal red check (evidence from #1454)

Closes #1431

Old PR: https://github.com/jackin-project/jackin/pull/1454

🤖 Generated with [Claude Code](https://claude.com/claude-code)

