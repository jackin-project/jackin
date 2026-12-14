# Contributing

Jackin runs Codex in NVIDIA OpenShell sandboxes. [AGENTS.md](AGENTS.md) holds the rules for code, tests, and work. [COMMITS.md](COMMITS.md) holds the commit format and the merge-readiness gate. [BRANCHING.md](BRANCHING.md) holds the branch rules. This file covers what you do to submit a change.

## License

Apache 2.0. Contributions are licensed under the same terms (section 5 of the license).

## DCO

Sign off every commit under [DCO v1.1](https://developercertificate.org/). The [DCO2 GitHub App](https://github.com/cncf/dco2) enforces it, and an unsigned commit blocks the pull request.

Employer contributions: confirm that you are authorized before you submit. Use your personal email address in the commit author and the sign-off.

## How to submit

1. Fork the repository. Branch from `feature/openshell-native`. Never commit to `main`.
2. Run `mise install` in the repository root to install the pinned toolchain and the development tools.
3. Run `mise exec -- hk install --mise` once for each checkout to install the Git hooks.
4. Make the change. Sign every commit with `git commit -s`.
5. Open a pull request that describes the problem it solves. CI must pass.

Run every Cargo command through `mise exec -- mbx +1.100.1`, for example `mise exec -- mbx +1.100.1 build -p jackin`. Run tests with `mise exec -- mbx +1.100.1 nextest run`. Never use `cargo test`.

## Git hooks

Hooks run through [hk](https://hk.jdx.dev). `hk.pkl` defines the steps. `mise.toml` and `mise.lock` pin hk and every tool that the steps start.

```sh
mise exec -- hk install --mise
```

The command is safe to run again. `--mise` runs each hook through `mise x`, so the pinned tools are on `PATH` without shell activation. You need Git 2.54 or newer and `mise` on the `PATH` that Git uses for hooks. If hk is already installed in your global Git configuration, the per-checkout install is skipped. Pass `--force-local` to install it anyway.

`pre-commit` only checks. It does not fix files and does not stash. It runs these steps:

- `mise` and `gitleaks`
- `cargo_fmt` and `cargo_clippy` (workspace, all targets, all features, `-D warnings`)
- `xtask_repo_gates` (`xtask ci --only comments,layers,pins,containers,errors,secret-ignores`)
- `rumdl` (Markdown, except `rewrite/` and `README.md`)
- `jactionlint` and `zizmor` (workflows and composite actions)
- `kingfisher-staged` (Kingfisher on the staged change, with `.kingfisher-baseline.yml`)

`pre-push` runs `betterleaks` over the commits that are not on a remote, and `mise run ci:fast` (`xtask ci --fast`).

If a hook step fails, apply the fixes and commit again:

```sh
mise exec -- hk fix       # apply fixes in your checkout
git diff                  # review all unstaged changes
git add -p && git commit -s
```

`mise exec -- hk check --all` runs every check step over all tracked files, outside a commit. To bypass a hook in an emergency, use `HK=0 git commit`.

## Secrets

Never write a secret in a file, a log, a label, a commit, or a test. Use `op` for 1Password references.

CI runs gitleaks, betterleaks, and Kingfisher as the `secrets-scan` check. Run the scan locally with `mise run check:secrets-scan:local`; it runs `ci/secrets-scan.ts` on Bun, always with `bun --no-env-file --config=/dev/null` so neither a root `.env` nor a `bunfig.toml` of the checkout (a `preload` runs code before the script) can change it. The scan has no inline silencer: it passes `--ignore-gitleaks-allow` to gitleaks and betterleaks and `--no-ignore` to Kingfisher. The `git` scans of gitleaks and betterleaks read the git directory, and every `git` scan passes `-m`, so a secret that only a merge commit's resolution holds is found. The default rule sets of gitleaks and betterleaks skip files by path (any path containing `gitleaks.toml`, `node_modules/`, lockfiles, image and binary extensions and more), and a pull request chooses its file names, so the scan removes that skip: gitleaks extends a copy of its default rules without the `paths` of the default global allowlist, fetched from its pinned release and checked against the sha256 in `GITLEAKS_DEFAULT`, and betterleaks gets `prefilter = "false"`. Kingfisher 2.16.0, the pinned release, has no `scan` flag that disables the imported betterleaks source prefilter. The newest stable release, 2.22.0 (2026-12-08), does not add one. Current Kingfisher docs say that prefilter is compiled into the rule database and evaluated once per source path, and that it applies only to betterleaks rules: custom, Veles, and first-party rules still run on the skipped paths, and `--load-builtins=false` drops the builtin rules instead of disabling the prefilter. On 2.16.0 the same GitHub token is reported in an ordinary source file and omitted in `package-lock.json` and in `screenshot.png`. The pin stays 2.16.0. Gitleaks and betterleaks are the readers that apply this repository's allowlist policy to those paths. A new gitleaks version needs a new pin. The `dir` scans and the Kingfisher `dir` scan read a copy of the indexed tree from which the five policy files are removed; Kingfisher's history scan reads the git directory too.

The scan policy is five files: `.gitleaks.toml` (the allowlists that gitleaks and betterleaks both read; betterleaks 1.10.0 no longer loads it by itself, so the scan passes it with `--config`), `.gitleaksignore`, `.betterleaksignore`, `.gitleaks-dir-ignore` and `.kingfisher-baseline.yml`. The repository is squash-merge only, so a pull request commit id never reaches `main`. For that reason the scan reads the policy, and the `secret-ignores` step reads its ancestry base, from a ref that the commits under scan do not control, never from those commits.

A run is a CI run unless it is a `:local` task, whose `run` line holds a literal `--local`; `check:secrets-scan` and `check:repository-steps` never pass it, and no flag, variable or file turns them local. Under `mise run`, every environment variable is checkout-controlled, because a `[env]` block in the checked-out `mise.toml` overrides the runner's values (`GITHUB_BASE_REF`, `GITHUB_REF`, `GITHUB_EVENT_PATH`, `SECRETS_POLICY_REF`, anything). So the policy base depends on none of them. For every event it is the tip of the default branch, which the scan resolves with `git remote set-head origin --auto` and fetches fresh:

| Event | Policy base and gate base |
| --- | --- |
| push to the default branch | the payload `before` commit, only when it is a strict ancestor of the fetched tip and not the tip itself; any other `before` (missing, all-zero, malformed, unknown, not an ancestor, the tip) refuses the run with a fixed message |
| every other event (`pull_request`, `merge_group`, `schedule`, `workflow_dispatch`, a tag, a push to another branch, an unset or blank event name) | the fetched tip of `origin/<default branch>` |

The event name, `GITHUB_REF` and the payload only choose which row applies, and `trustedBase()` asserts that the chosen base is the tip or an ancestor of it, so no value of them yields a base outside the default branch history. A pull request head is never such an ancestor, so a spoofed `push` event or a crafted payload with `before` set to the head is refused. `before` is read from the payload and trusted only through that ancestry check; a forced push by a default-branch writer is outside what the scan defends. `bun --no-env-file --config=/dev/null ci/secrets-scan.ts prepare` prints the chosen base, and `mise run check:repository-steps` passes it to the `secret-ignores` step as `--secrets-base`; the step reads no environment variable. Without `--secrets-base` the step measures against `origin/HEAD` and fails when it is unset, as the scan does. The scan never trusts the caller's git configuration either: a `[env] HOME` or `XDG_CONFIG_HOME` that points into the checkout could carry a `.gitconfig` whose `url.<fake>.insteadOf` redirects the fetch of the default branch to a fake repository. So every `git` and scanner subprocess gets `HOME` set to a fresh empty directory that the script creates (never the caller's value), `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null` and `GIT_TERMINAL_PROMPT=0`. `git` gets only `PATH`, `LANG` and `TMPDIR` besides those, like `without_git_env` in `xtask`; the scanners get no `GIT_*`, `GITLEAKS_*`, `BETTERLEAKS_*`, `KINGFISHER_*` or `XDG_*` variable. `git` runs with `protocol.file.allow=never` and `protocol.ext.allow=never`. The default branch is read and fetched from an explicit URL, the `remote.origin.url` of the repository's own `.git/config` (which a checkout cannot write), and the scan refuses to run unless that URL is `https://github.com/jackin-project/jackin` or the same with `.git`; the expected repository is hard-coded, because `GITHUB_SERVER_URL` and `GITHUB_REPOSITORY` are environment variables. A `:local` run is exempt from the origin check. The only way to name another origin is the `--allow-origin <url>` argument that the tests pass; no task passes it, and a test fails if `mise.toml` does.

A `:local` run reads the checked-out policy files, and the scan refuses a policy file that is a symlink. Local runs are for development: `mise run check:secrets-scan:local`, `mise run check:repository-steps:local`, and the `xtask_repo_gates` hook, which uses `origin/HEAD`. To run a pull request the same way locally, set `SECRETS_POLICY_REF=origin/main` on a `:local` task; only a `--local` run reads that variable.

The hk steps `gitleaks`, `betterleaks-history` and `gitleaks-history` call `bun --no-env-file --config=/dev/null ci/secrets-scan.ts hook`. That command writes the same gitleaks and betterleaks configs as `scan` and passes the generated file as `--config`. The dir step does not use gitleaks' default config, and the history steps do not pass `.gitleaks.toml`. A git hook has to pass `-m`. The policy files are the working tree, as for a `:local` run. The `kingfisher-staged` and `kingfisher-history` steps still call Kingfisher directly, so they keep the prefilter described above.

A change therefore cannot silence a finding in its own commits through the base. What the scan cannot defend is the code that runs it. `lint-secrets-scan` and `lint-repository-steps` are `kind = "mise-task"` in `.velnor/rust-ci.toml`. velnor-gen 0.1.127, and the current velnor-new lint renderer, write that job as `mise run --force --skip-tools <task>`. The lint schema has no key for `--no-config`, `MISE_NO_CONFIG`, `MISE_IGNORED_CONFIG_PATHS`, or a checkout of `ci/secrets-scan.ts` from the base ref. A committed `mise.toml` or `mise.local.toml` can replace the task body, and a `[env]` table overrides the runner environment. The script already ignores that environment when it chooses the policy base, and it never runs if the task does not call it. Closing that hole is a change in velnor-gen, or a ruleset that runs this workflow from the default branch. `.github/CODEOWNERS` lists the mise config, `ci/` and the workflow. `require_code_owner_review` is off, so that list does not block the change. Remove the secret, or build a test fixture at run time instead of writing it as a literal.

The stale-entry checks of the scan read the policy text the scan applies, not the working tree. A base without a `.gitleaks-dir-ignore` has no `dir` waivers, and the `dir` scans of both tools apply none: a pull request that needs a `dir` entry fails its scan until the file with that entry is on the default branch. Land the file on the default branch before the change that relies on it.

An ignore entry is a finding that already sits in the history of the base branch:

- `.gitleaksignore` and `.betterleaksignore` hold `<40-hex commit>:<file>:<rule>:<line>` and nothing else. The `secret-ignores` step of `xtask ci` rejects any other line, and rejects a commit that is not an ancestor of the policy base (`--secrets-base`, else `origin/<default branch>` from `origin/HEAD`; the step fails when `origin/HEAD` is unset and never falls back to `HEAD` or `origin/main`), so a branch cannot list its own commits. A line that starts with `#` is a comment and is not checked. A path-only entry is refused because it would also silence a new secret at the same line in a later commit. The scan applies the base file with every line that is not a comment or a commit-keyed entry dropped (it logs the count, never the line), plus the commit-keyed entries of the head file whose commit it re-checks as an ancestor of the base. A pull request can therefore waive a finding that already sits in the base history, and never a finding in its own commits. The dir and Kingfisher waivers below carry no commit id, so they stay base-only.
- `.gitleaks-dir-ignore` holds `<file>:<rule>:<line>`. A `dir` finding has no commit id, so an entry silences any content at exactly that file, rule and line in the `dir` scans, including a different secret that later lands there, and the history scans still report the same text. The `secret-ignores` step checks the line shape, and the scan fails on an entry that matches no current `dir` finding and that the head file still lists. The `dir` scans apply the intersection of the base file and the head file: the head can only remove base entries, never add or change one, so a pull request cannot silence a secret it adds at the file, rule and line of a base entry by deleting that entry from its copy. The stale check reports a base entry only while it is in that intersection and matches nothing, so a pull request that removes a match together with its entry passes, while one that removes only the match fails until it removes the entry too.
- `.kingfisher-baseline.yml` holds Kingfisher fingerprints, which carry no commit id. Both Kingfisher scans (the `dir` scan and the history scan) read it, so an entry silences the same finding in the tree and in every commit. The scan fails on an entry that matches no finding in the current tree or history, so a fingerprint cannot be listed before its finding exists. Both Kingfisher scans apply the intersection of the base and head baselines, by fingerprint, exactly as the `dir` file does: a head can remove an entry, never add or change one, and an entry that the head removes is not reported as stale. Refresh it with `--manage-baseline` in a clean clone that has no linked worktrees, and review the diff.
- `.gitleaks.toml` takes no allowlist that the base branch lacks: the `secret-ignores` step fails on a new `[[allowlists]]` table, an `[allowlist]`, a `[[rules]]` table or a changed `extend`. Removing an allowlist is always allowed.

`.github/CODEOWNERS` assigns the policy files, `mise.toml`, `mise.lock`, every other file mise or Bun reads from the checkout (`mise.local.toml` and the other mise config and task paths, `bunfig.toml`, `package.json`, `tsconfig.json`), `hk.pkl`, `.velnor/`, `.github/workflows/`, `ci/` and `crates/xtask/` to the owner, so a change to the scan or its gates requests the owner's review. The request becomes a requirement only once the `protect-main` ruleset requires code-owner review; until then the scan code of a pull request runs from its own head, so review it as policy.

The full-history `security-audit` hook never fires from Git. Run it with `mise exec -- hk run security-audit`.

## Documentation

The documentation site is in `docs/`. Its pages are in `docs/content/`. The page `docs/content/(public)/commands/reference.mdx` is generated from `jackin --help`. Regenerate it with `mise exec -- bun run --cwd docs gen:cli` after you change a command, an option, or its help text. Never edit it by hand.

## Merge-readiness check

Run the full gate when the pull request is ready to merge, not before every commit:

```sh
mise exec -- mbx +1.100.1 xtask ci
```

For a faster pass without the docs build, add `--fast`. [COMMITS.md](COMMITS.md) lists the steps and the options.

## Sign-off remediation

For a published commit without a sign-off, the original contributor can append a DCO remediation commit. Use the full 40-character SHA of the original commit:

```sh
GIT_AUTHOR_NAME="ORIGINAL AUTHOR" \
GIT_AUTHOR_EMAIL="author@email" \
GIT_COMMITTER_NAME="ORIGINAL AUTHOR" \
GIT_COMMITTER_EMAIL="author@email" \
git commit -s --allow-empty \
  -m "DCO remediation for ORIGINAL AUTHOR <author@email>" \
  -m "I, ORIGINAL AUTHOR <author@email>, hereby add my Signed-off-by to this commit: <full 40-character commit SHA>"
```

Use this for your own contribution only. Use the exact name and email from the original commit in the declaration, the author, the committer, and the `Signed-off-by` trailer. The commit may be empty. Third-party remediation is disabled, and DCO sign-off stays required for organization members.
