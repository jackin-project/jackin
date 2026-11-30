# Integration delivery

The goal was to consolidate valuable work into `main`, keep explicit preservation decisions and account for the remaining refs. The original [handoff](README.md) records the plan and earlier integration results. The operator then stopped implementation, authorized normal gated merges of the delivered work and required all remote source refs to survive. The [delivery note](DELIVERY.md) describes the earlier cancellation WIP and the [checkpoint manifest](checkpoint-refs.tsv) lists the exact code refs.

Use `https://github.com/jackin-project/jackin.git` for recovery. Fetch the handoff and needed checkpoint refs explicitly. The [setup and command list](README.md#recovery-from-a-fresh-environment) records the pinned Mise, MBX, Rust, Cargo Nextest and Bun tooling.

## Candidates with distinct remaining work

| Work | Published code | Next gate |
| --- | --- | --- |
| #1322 | `refs/heads/checkpoint/consolidation-20261130/pr-1322` at `812c9c84a9b41bbb3867713bf7557458b5a07e8d`; public PR head `2838f476d3c77f166f6c11c058020b25d5318b6c` | The public head failed Rust and Required and has four unresolved review threads (4735519751, 4735519756, 4735519760 and 4736221145). Refresh the base, perform the signed Screen fixture replay and full gate described in the original handoff, then publish the verified successor on the PR. |
| #1358 and #1364 | `refs/heads/checkpoint/consolidation-20261130/pr-1358-1364` at `74e9df4bb647d19c9dcd82ef7299eb64439374dd` | #1358 landed independently. The concurrent writer advanced #1364 to `80010b4f0ba9f16f92bd66fb627c3ff2fe023870`. At the follow-up read, GitHub marked it blocked, DCO passed, and no Required result was reported on that head. Compare the checkpoint with current main, carry only the remaining history safeguards, and validate that exact head. |
| #1369 and #1374 | `refs/heads/checkpoint/consolidation-20261130/pr-1369-1374` at `273c8dfdb62358bc42e468215c357c9048e830b3` | Both sources are behind. Prove the Doctor and inherited-deletion cases on the reviewed combination and obtain fresh checks. |
| #1326 | `refs/heads/fix/p03-residuals` at `1d0ef275bceeff3d3ffa2f6bf52e9527fc5694d4` | Conflicts, open review threads, and the provider-identity contract described in the original handoff. Preserve the donor. |
| #1379 | `refs/heads/fix/grok-on-demand-used-missing` at `fce11a9bbdc94ba9e7661b28bd600d05f36bb013` | [Hosted failure](https://github.com/jackin-project/jackin/actions/runs/46377778523) identifies stale `.velnor/rust-metadata.json` for the Grok provider manifest. Refresh the base and run the pinned `velnor-gen generate` before fresh checks. |
| Cancellation alternative | `refs/heads/checkpoint/consolidation-20261130/wip-1338-cancellation-transport` at `057c0098ab90ff9d7be6db486545587717bd264b` | Earlier transport with alternate settlement. Main already has the later #1338 approach. Retain it as WIP. |

GitHub marked the other open PRs (#1365–#1368, #1370–#1373, #1375–#1378 and #1380) behind at the initial inventory. Recheck actual freshness after the concurrent merges. Bring each owned candidate up to date without rewriting history and verify Required, DCO and review threads on that SHA. The scratch checkpoint refs preserve intermediate staged alternatives listed in the checkpoint manifest.

## Local cleanup

A prior delivery removed 28 verified consolidation worktrees, their disposable files, and 1,780 local audit refs. This follow-up removed 22 additional local audit copies. Their recorded replacement commits are reachable from GitHub main. Three dated evidence refs under `refs/consolidation/heads/wt/` remain marked PRESERVE in the historical ledger. The older `refs/consolidation/nested-refs/` and `refs/consolidation/recovery/` archives and other workspaces remain outside the safe cleanup boundary. This delivery found no late substantive goal-owned source edits requiring a new code snapshot.

## Confirmed landings during delivery

Another writer landed the following PRs in GitHub while this session was validating #1361. This session independently fetched main and verified the squash commits on it. GitHub still advertised the source refs at their final PR heads and reported automatic branch deletion disabled. This session made no changes to that setting.

| PR | Source ref under `refs/heads/` and full head | Squash result on main | Merged (UTC+07:00) |
| --- | --- | --- | --- |
| [#1358](https://github.com/jackin-project/jackin/pull/1358) | `fix/usage-codex-resets-survive-failed-fetch` `df3ccd2a1ea25584bd38ee892606e3a4f0c550e7` | `04b4620c1a1ec0b32868927e152b6d863ca2de0d` | 16:09:01 |
| [#1359](https://github.com/jackin-project/jackin/pull/1359) | `fix/usage-antigravity-disabled-shared-buckets` `3a3b7891778503a8cbda1a1da447dd5e190d4a4b` | `ec426c2e2e1874824a21028ea1ec8f08c95f4056` | 16:15:07 |
| [#1360](https://github.com/jackin-project/jackin/pull/1360) | `fix/tui-session-row-lead-label` `09c2fb0f7cba5d2aa6a8a0af6b26bbcf2565befe` | `94ca8e9ac632dc8ad07db6e35aab0fd9424c9613` | 16:23:04 |
| [#1361](https://github.com/jackin-project/jackin/pull/1361) | `fix/session-secondary-attach-instance-lock` `4f1baa2c32ebf3d097b074a67edb7f6463a3d826` | `6d28618200d7e1b77d12f20202170e67da982dfe` | 16:28:58 |
| [#1363](https://github.com/jackin-project/jackin/pull/1363) | `fix/usage-exact-percent-below-full` `7048734ca3ba2271c70bc07297037143e7034805` | `bcd8a8b88dd0aae336d4e9e3f70aee2d58a30ecb` | 16:35:56 |

The #1361 squash and its final source head have identical trees. Required and DCO succeeded on that final source head. The earlier `850682806b3d09e009a5057d2604e4fee6d8f2ec` remains reachable from it. This session reran `CARGO_BUILD_JOBS=2 NEXTEST_TEST_THREADS=2 mise exec -- mbx +1.99.1 xtask ci` on the earlier head. Formatting and Clippy passed. The session interrupted Nextest during compilation after observing the external merge. It exited 130 with no Nextest case results. The temporary validation worktree had no source edits.

The #1363 squash also matches its final source tree. At the follow-up read it was the tip of main, and [main CI](https://github.com/jackin-project/jackin/actions/runs/46392050296) was in progress.

**First action for the successor:** Fetch live main and the #1322 checkpoint. Reconcile the signed Screen fixes with current main, then run the independent source-substitution replay and gates in the original handoff. The #1361 resumption instructions there are historical because #1361 has landed. If the concurrent repository writer is still active, coordinate ownership before modifying a PR branch.
