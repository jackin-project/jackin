// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { lstat, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

const POLICY_FILES = [
  ".gitleaksignore",
  ".betterleaksignore",
  ".gitleaks-dir-ignore",
  ".gitleaks.toml",
  ".kingfisher-baseline.yml",
] as const;

type PolicyFile = (typeof POLICY_FILES)[number];

const FALLBACK_GITLEAKS_CONFIG = "[extend]\nuseDefault = true\n";
const BRANCH_NAME = /^[A-Za-z0-9._/-]+$/;
const KINGFISHER_FLAGS = [
  "--confidence",
  "low",
  "--no-validate",
  "--redact",
  "--no-update-check",
  "--no-ignore",
];

interface Outcome {
  code: number;
  stdout: string;
  stderr: string;
}

async function exec(
  command: string[],
  options: { cwd?: string; inherit?: boolean; env?: Record<string, string> } = {},
): Promise<Outcome> {
  const child = Bun.spawn(command, {
    cwd: options.cwd,
    env: { ...process.env, ...options.env },
    stdin: "ignore",
    stdout: options.inherit ? "inherit" : "pipe",
    stderr: options.inherit ? "inherit" : "pipe",
  });
  const [stdout, stderr] = options.inherit
    ? ["", ""]
    : await Promise.all([
        new Response(child.stdout).text(),
        new Response(child.stderr).text(),
      ]);
  const code = await child.exited;
  return { code, stdout, stderr };
}

async function git(args: string[], cwd?: string, env?: Record<string, string>): Promise<Outcome> {
  return exec(["git", "-c", "core.hooksPath=/dev/null", ...args], { cwd, env });
}

async function mustGit(args: string[], cwd?: string, env?: Record<string, string>): Promise<string> {
  const outcome = await git(args, cwd, env);
  if (outcome.code !== 0) {
    throw new Error(`git ${args[0]} failed: ${outcome.stderr.trim()}`);
  }
  return outcome.stdout.trim();
}

function log(message: string): void {
  process.stderr.write(`secrets-scan: ${message}\n`);
}

export type PolicyBase =
  | { kind: "before"; sha: string }
  | { kind: "branch"; branch: string };

interface Environment {
  eventName: string | undefined;
  baseRef: string | undefined;
  ref: string | undefined;
  eventPath: string | undefined;
}

function usableBranch(name: string, source: string): string {
  if (!BRANCH_NAME.test(name) || name.startsWith("-") || name.includes("..")) {
    throw new Error(`${source} is not a usable branch name: ${JSON.stringify(name)}`);
  }
  return name;
}

async function eventPayload(path: string | undefined): Promise<unknown> {
  if (path === undefined || path === "") {
    throw new Error("GITHUB_EVENT_PATH is not set, so the event payload cannot be read");
  }
  try {
    return JSON.parse(await readFile(path, "utf8"));
  } catch (error) {
    throw new Error(`the event payload ${path} is unreadable or malformed: ${error instanceof Error ? error.message : String(error)}`);
  }
}

function stringField(payload: unknown, ...keys: string[]): string | null {
  let value: unknown = payload;
  for (const key of keys) {
    if (typeof value !== "object" || value === null) {
      return null;
    }
    value = (value as Record<string, unknown>)[key];
  }
  return typeof value === "string" && value !== "" ? value : null;
}

/**
 * The default branch comes from `origin/HEAD` when the clone has it, else from the event payload.
 * Anything else throws: guessing a branch name would let a run read its policy from the wrong ref.
 */
async function defaultBranch(payloadPath: string | undefined): Promise<string> {
  const head = await git(["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]);
  if (head.code === 0 && head.stdout.trim().startsWith("origin/")) {
    return usableBranch(head.stdout.trim().slice("origin/".length), "origin/HEAD");
  }
  const fromPayload = stringField(await eventPayload(payloadPath), "repository", "default_branch");
  if (fromPayload === null) {
    throw new Error("origin/HEAD is unset and the event payload has no repository.default_branch, so the default branch is unknown (git remote set-head origin --auto)");
  }
  return usableBranch(fromPayload, "repository.default_branch");
}

const COMMIT_ID = /^[0-9a-f]{40}$/;

async function pushedFrom(payloadPath: string | undefined): Promise<string> {
  const before = stringField(await eventPayload(payloadPath), "before");
  if (before === null || !COMMIT_ID.test(before) || /^0+$/.test(before)) {
    throw new Error(`a push event payload has no usable "before" commit (${JSON.stringify(before)}), so the policy base is unknown`);
  }
  return before;
}

/**
 * Chooses where the scan policy and the ignore-gate base come from in a CI run, which is the
 * default mode. Every event reads them from a ref that the commits under scan do not control:
 * pull_request from its base branch, merge_group from the queue's base, a push to the default branch
 * from the commit it replaced (the payload `before`), and every other event (workflow_dispatch,
 * schedule, a push to another branch) from the default branch. Nothing here reads an environment
 * variable that a checked-out file can set except the event data the runner provides: a missing
 * event name, an unreadable payload or an undeterminable base throws, so the scan fails closed.
 * The `before` commit is trusted because only a writer of the default branch can set it; a force
 * push by such a writer is already outside what this scan can defend.
 */
export async function choosePolicyBase(env: Environment): Promise<PolicyBase> {
  if (env.eventName === undefined || env.eventName === "") {
    throw new Error("this is a CI run (the default mode) but GITHUB_EVENT_NAME is not set, so the policy base is unknown; pass --local for a local run");
  }
  switch (env.eventName) {
    case "pull_request":
    case "pull_request_target":
      return { kind: "branch", branch: usableBranch(env.baseRef ?? "", "GITHUB_BASE_REF") };
    case "merge_group": {
      const baseRef = stringField(await eventPayload(env.eventPath), "merge_group", "base_ref");
      if (baseRef === null) {
        throw new Error("a merge_group event payload has no merge_group.base_ref");
      }
      return { kind: "branch", branch: usableBranch(baseRef.replace(/^refs\/heads\//, ""), "merge_group.base_ref") };
    }
    case "push": {
      if (env.ref === undefined || env.ref === "") {
        throw new Error("a push run has no GITHUB_REF, so it cannot tell a push to the default branch from another push");
      }
      const main = await defaultBranch(env.eventPath);
      if (env.ref === `refs/heads/${main}`) {
        return { kind: "before", sha: await pushedFrom(env.eventPath) };
      }
      return { kind: "branch", branch: main };
    }
    default:
      return { kind: "branch", branch: await defaultBranch(env.eventPath) };
  }
}

export interface PolicyRef {
  sha: string | null;
  description: string;
  /** True when the base is the commit a push to the default branch replaced: the bootstrap fallback may read it. */
  replacedTip: boolean;
}

/**
 * CI is the default. A local run is an explicit `--local` argument, never inferred from the
 * environment: `GITHUB_ACTIONS`, `CI` and `GITHUB_EVENT_NAME` can be blanked by a mise `[env]`
 * entry or a root `.env` file, and `SECRETS_POLICY_REF` can be set by the same files, so none of
 * them may select where the policy comes from in a CI run. Only a local run reads
 * `SECRETS_POLICY_REF`.
 */
export async function preparePolicyRef(local: boolean): Promise<PolicyRef> {
  const head = await mustGit(["rev-parse", "HEAD"]);
  if ((await mustGit(["rev-parse", "--is-shallow-repository"])) === "true") {
    await mustGit(["fetch", "--no-tags", "--unshallow", "origin", head]);
  }
  if (local) {
    const explicit = (process.env.SECRETS_POLICY_REF ?? "").trim();
    if (explicit !== "") {
      return { sha: await resolveCommit(explicit), description: `local run, SECRETS_POLICY_REF=${explicit}`, replacedTip: false };
    }
    return { sha: null, description: "local run, the working tree", replacedTip: false };
  }
  const chosen = await choosePolicyBase({
    eventName: process.env.GITHUB_EVENT_NAME,
    baseRef: process.env.GITHUB_BASE_REF,
    ref: process.env.GITHUB_REF,
    eventPath: process.env.GITHUB_EVENT_PATH,
  });
  switch (chosen.kind) {
    case "before": {
      if ((await git(["cat-file", "-e", `${chosen.sha}^{commit}`])).code !== 0) {
        await git(["fetch", "--no-tags", "origin", chosen.sha]);
      }
      return {
        sha: await resolveCommit(chosen.sha),
        description: "push to the default branch reads the policy from the commit the push replaced",
        replacedTip: true,
      };
    }
    case "branch": {
      const ref = `refs/remotes/origin/${chosen.branch}`;
      await mustGit(["fetch", "--no-tags", "origin", `+refs/heads/${chosen.branch}:${ref}`]);
      return {
        sha: await resolveCommit(ref),
        description: `${process.env.GITHUB_EVENT_NAME} reads the policy from origin/${chosen.branch}`,
        replacedTip: false,
      };
    }
  }
}

async function resolveCommit(ref: string): Promise<string> {
  return mustGit(["rev-parse", "--verify", "--end-of-options", `${ref}^{commit}`]);
}

async function isDefaultBranchTip(sha: string): Promise<boolean> {
  const branch = await defaultBranch(process.env.GITHUB_EVENT_PATH);
  const tip = await git(["rev-parse", "--verify", "--end-of-options", `refs/remotes/origin/${branch}^{commit}`]);
  return tip.code === 0 && tip.stdout.trim() === sha;
}

async function refuseSymlink(path: string): Promise<void> {
  try {
    if ((await lstat(path)).isSymbolicLink()) {
      throw new Error(`policy path ${path} is a symlink; refusing to read or write through it`);
    }
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ENOENT") {
      throw error;
    }
  }
}

async function commitText(sha: string, file: string): Promise<string | null> {
  const outcome = await git(["show", `${sha}:${file}`]);
  return outcome.code === 0 ? outcome.stdout : null;
}

async function workingText(file: string): Promise<string | null> {
  await refuseSymlink(file);
  try {
    return await readFile(file, "utf8");
  } catch {
    return null;
  }
}

interface AppliedPolicy {
  /** The text of each policy file exactly as the scans and the stale checks read it. */
  files: Record<PolicyFile, string>;
  /** The ignore text of the `dir` scans of each tool; they differ only in the bootstrap fallback. */
  gitleaksDir: string;
  betterleaksDir: string;
  bootstrap: boolean;
}

async function sourceText(file: PolicyFile, ref: PolicyRef): Promise<string | null> {
  return ref.sha === null ? workingText(file) : commitText(ref.sha, file);
}

const COMMIT_KEYED = /^[0-9a-f]{40}:[^:\s]+:[a-z0-9-]+:[1-9][0-9]*$/;

/** The history ignore files; only these two take commit-keyed lines and only they are filtered. */
const HISTORY_IGNORES = [".gitleaksignore", ".betterleaksignore"] as const;

/**
 * Keeps comments and `<40-hex commit>:<file>:<rule>:<line>` lines and drops every other line. A bare
 * `<file>:<rule>:<line>` line would silence the same rule at the same line in every commit of a
 * history scan, so the scan never applies one, whichever file or ref it comes from. Dropping a line
 * only makes the scan stricter. Returns the commit-keyed entries apart so a caller can check them.
 */
export function filterHistoryIgnore(text: string): { comments: string[]; keyed: string[]; dropped: number } {
  const comments: string[] = [];
  const keyed: string[] = [];
  let dropped = 0;
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (line === "") {
      continue;
    }
    if (line.startsWith("#")) {
      comments.push(line);
    } else if (COMMIT_KEYED.test(line)) {
      keyed.push(line);
    } else {
      dropped += 1;
    }
  }
  return { comments, keyed, dropped };
}

async function inBaseHistory(commit: string, base: string): Promise<boolean> {
  if ((await git(["cat-file", "-e", `${commit}^{commit}`])).code !== 0) {
    return false;
  }
  return (await git(["merge-base", "--is-ancestor", commit, base])).code === 0;
}

/**
 * The history ignore text the git scans apply: the base file, plus the commit-keyed entries of the
 * head commit's file whose commit is an ancestor of the base. A finding that already sits in the base
 * history can then be waived by a pull request, while a commit of the pull request itself is never an
 * ancestor of its base, so the pull request cannot waive its own findings. The ancestry is checked
 * here, not taken from the `secret-ignores` step. Only these two files take head entries: the dir
 * and Kingfisher waivers carry no commit id to check, so they stay base-only.
 */
async function historyIgnore(file: PolicyFile, baseSide: string, ref: PolicyRef): Promise<string> {
  const base = filterHistoryIgnore(baseSide);
  const lines = [...base.comments, ...base.keyed];
  let headDropped = 0;
  let applied = 0;
  let refused = 0;
  if (ref.sha !== null) {
    const head = filterHistoryIgnore((await commitText("HEAD", file)) ?? "");
    headDropped = head.dropped;
    const ancestry = new Map<string, boolean>();
    for (const entry of head.keyed) {
      const commit = entry.slice(0, 40);
      let known = ancestry.get(commit);
      if (known === undefined) {
        known = await inBaseHistory(commit, ref.sha);
        ancestry.set(commit, known);
      }
      if (known) {
        lines.push(entry);
        applied += 1;
      } else {
        refused += 1;
      }
    }
  }
  if (base.dropped > 0 || headDropped > 0) {
    log(`${file}: dropped ${base.dropped} base and ${headDropped} head lines that are not <commit>:<file>:<rule>:<line> entries`);
  }
  if (applied > 0 || refused > 0) {
    log(`${file}: applied ${applied} head entries whose commit is in the base history; ignored ${refused} whose commit is not`);
  }
  return `${lines.join("\n")}\n`;
}

async function appliedPolicy(ref: PolicyRef): Promise<AppliedPolicy> {
  const raw = {} as Record<PolicyFile, string>;
  for (const file of POLICY_FILES) {
    raw[file] = (await sourceText(file, ref)) ?? (file === ".gitleaks.toml" ? FALLBACK_GITLEAKS_CONFIG : "");
  }
  const files = { ...raw };
  for (const file of HISTORY_IGNORES) {
    files[file] = await historyIgnore(file, raw[file], ref);
  }
  const { sha } = ref;
  if (sha === null || (await commitText(sha, ".gitleaks-dir-ignore")) !== null) {
    return { files, gitleaksDir: files[".gitleaks-dir-ignore"], betterleaksDir: files[".gitleaks-dir-ignore"], bootstrap: false };
  }
  if (!ref.replacedTip && !(await isDefaultBranchTip(sha))) {
    throw new Error(
      `the policy base ${sha} has no .gitleaks-dir-ignore and is not the default branch tip; refusing the bootstrap fallback`,
    );
  }
  log("bootstrap: the default branch has no .gitleaks-dir-ignore yet; the gitleaks dir scan uses its .gitleaksignore and the betterleaks dir scan uses its .gitleaksignore and .betterleaksignore, which served them before the split");
  const gitleaksDir = raw[".gitleaksignore"];
  return { files, gitleaksDir, betterleaksDir: `${gitleaksDir}\n${raw[".betterleaksignore"]}`, bootstrap: true };
}

function entries(text: string): { line: number; entry: string }[] {
  const found: { line: number; entry: string }[] = [];
  text.split("\n").forEach((raw, index) => {
    const entry = raw.trim();
    if (entry !== "" && !entry.startsWith("#")) {
      found.push({ line: index + 1, entry });
    }
  });
  return found;
}

interface BaselineEntry {
  line: number;
  fingerprint: string;
  label: string;
}

function baselineEntries(text: string): BaselineEntry[] {
  const found: BaselineEntry[] = [];
  let current: { path: string; rule: string; start: number; fingerprint: string } | null = null;
  const flush = (): void => {
    if (current !== null && current.fingerprint !== "") {
      found.push({
        line: current.start,
        fingerprint: current.fingerprint,
        label: `${current.path}:${current.rule}`,
      });
    }
  };
  text.split("\n").forEach((raw, index) => {
    const path = /^ {2}- path: (.+)$/.exec(raw);
    if (path !== null) {
      flush();
      current = { path: path[1] ?? "", rule: "", start: index + 1, fingerprint: "" };
      return;
    }
    const field = /^ {4}(fingerprint|rule_id): '?([^']*)'?$/.exec(raw);
    if (current !== null && field !== null) {
      if (field[1] === "fingerprint") {
        current.fingerprint = field[2] ?? "";
      } else {
        current.rule = field[2] ?? "";
      }
    }
  });
  flush();
  return found;
}

async function jsonList(path: string): Promise<unknown[]> {
  const parsed: unknown = JSON.parse(await readFile(path, "utf8"));
  return Array.isArray(parsed) ? parsed : [];
}

async function leakFingerprints(
  tool: "gitleaks" | "betterleaks",
  tree: string,
  config: string,
  emptyIgnore: string,
  report: string,
): Promise<Set<string>> {
  await exec(
    [
      tool, "dir", ".", "--config", config, "--gitleaks-ignore-path", emptyIgnore,
      "--ignore-gitleaks-allow", "--redact", "--no-banner", "--exit-code", "0",
      "--report-format", "json", "--report-path", report,
    ],
    { cwd: tree },
  );
  const found = new Set<string>();
  for (const finding of await jsonList(report)) {
    const fingerprint = (finding as { Fingerprint?: unknown }).Fingerprint;
    if (typeof fingerprint === "string") {
      found.add(fingerprint);
    }
  }
  return found;
}

async function kingfisherFingerprints(
  source: string,
  historyArgs: string[],
  report: string,
): Promise<Set<string>> {
  await exec(
    ["kingfisher", "scan", source, ...historyArgs, ...KINGFISHER_FLAGS, "--no-dedup", "--format", "json", "--output", report],
    { cwd: source },
  );
  const parsed = JSON.parse(await readFile(report, "utf8")) as {
    findings?: { finding?: { fingerprint?: unknown } }[];
  };
  const found = new Set<string>();
  for (const item of parsed.findings ?? []) {
    const fingerprint = item.finding?.fingerprint;
    if (typeof fingerprint === "string") {
      found.add(fingerprint);
    }
  }
  return found;
}

export async function scan(local: boolean): Promise<number> {
  const root = await mustGit(["rev-parse", "--show-toplevel"]);
  process.chdir(root);
  const ref = await preparePolicyRef(local);
  const { sha, description } = ref;
  const head = await mustGit(["rev-parse", "HEAD"]);
  const gitDir = await mustGit(["rev-parse", "--absolute-git-dir"]);
  log(`policy files: ${sha ?? "the working tree"} (${description})`);

  const work = await mkdtemp(join(process.env.RUNNER_TEMP ?? tmpdir(), "secrets-scan-"));
  const failures: string[] = [];
  const fail = (message: string): void => {
    failures.push(message);
    log(message);
  };
  let worktree: string | null = null;
  try {
    const policy = join(work, "policy");
    const tree = join(work, "tree");
    const empty = join(work, "empty");
    const dirIgnore = join(work, "dir-ignore");
    await Promise.all([policy, empty, dirIgnore].map((dir) => mkdir(dir)));
    const gitleaksConfig = join(policy, ".gitleaks.toml");
    const applied = await appliedPolicy(ref);
    for (const file of POLICY_FILES) {
      await writeFile(join(policy, file), applied.files[file]);
    }
    const gitleaksDirIgnore = join(dirIgnore, "gitleaks");
    const betterleaksDirIgnore = join(dirIgnore, "betterleaks");
    await writeFile(gitleaksDirIgnore, applied.gitleaksDir);
    await writeFile(betterleaksDirIgnore, applied.betterleaksDir);
    await mustGit(["worktree", "prune"]);
    const indexTree = await mustGit(["write-tree"]);
    await mustGit(["worktree", "add", "--detach", "--no-checkout", tree, "HEAD"]);
    worktree = tree;
    const treeIndex = { GIT_INDEX_FILE: join(await mustGit(["rev-parse", "--absolute-git-dir"], tree), "index") };
    await mustGit(["read-tree", indexTree], tree, treeIndex);
    await mustGit(["checkout-index", "--all"], tree, treeIndex);
    for (const file of POLICY_FILES) {
      await refuseSymlink(join(tree, file));
    }
    for (const file of POLICY_FILES) {
      await rm(join(tree, file), { force: true });
    }

    const leakArgs = [
      "--config", gitleaksConfig, "--ignore-gitleaks-allow", "--redact", "--no-banner",
    ];
    const scans: { label: string; command: string[]; cwd: string }[] = [
      {
        label: "gitleaks dir",
        command: ["gitleaks", "dir", ".", ...leakArgs, "--gitleaks-ignore-path", gitleaksDirIgnore],
        cwd: tree,
      },
      {
        label: "gitleaks git",
        command: ["gitleaks", "git", gitDir, ...leakArgs, "--gitleaks-ignore-path", join(policy, ".gitleaksignore"), "--log-opts", `-m ${head}`],
        cwd: work,
      },
      {
        label: "betterleaks dir",
        command: ["betterleaks", "dir", ".", ...leakArgs, "--gitleaks-ignore-path", betterleaksDirIgnore],
        cwd: tree,
      },
      {
        label: "betterleaks git",
        command: ["betterleaks", "git", gitDir, ...leakArgs, "--gitleaks-ignore-path", policy, "--log-opts", `-m ${head}`],
        cwd: work,
      },
      {
        label: "kingfisher dir",
        command: ["kingfisher", "scan", ".", "--git-history", "none", ...KINGFISHER_FLAGS, "--baseline-file", join(policy, ".kingfisher-baseline.yml")],
        cwd: tree,
      },
      {
        label: "kingfisher history",
        command: ["kingfisher", "scan", root, "--git-history", "full", "--branch", head, ...KINGFISHER_FLAGS, "--baseline-file", join(policy, ".kingfisher-baseline.yml")],
        cwd: root,
      },
    ];
    for (const { label, command, cwd } of scans) {
      log(label);
      const outcome = await exec(command, { cwd, inherit: true });
      if (outcome.code !== 0) {
        fail(`${label} reported findings or failed (exit ${outcome.code})`);
      }
    }

    const dirEntries = applied.bootstrap ? [] : entries(applied.files[".gitleaks-dir-ignore"]);
    if (dirEntries.length > 0) {
      log("checking .gitleaks-dir-ignore against the current dir findings");
      const found = new Set([
        ...(await leakFingerprints("gitleaks", tree, gitleaksConfig, empty, join(work, "gitleaks-dir.json"))),
        ...(await leakFingerprints("betterleaks", tree, gitleaksConfig, empty, join(work, "betterleaks-dir.json"))),
      ]);
      for (const { line } of dirEntries.filter(({ entry }) => !found.has(entry))) {
        fail(`.gitleaks-dir-ignore:${line} matches no current dir finding; remove the entry`);
      }
    }

    const baseline = baselineEntries(applied.files[".kingfisher-baseline.yml"]);
    if (baseline.length > 0) {
      log("checking .kingfisher-baseline.yml against the current findings");
      const found = new Set([
        ...(await kingfisherFingerprints(tree, ["--git-history", "none"], join(work, "kingfisher-dir.json"))),
        ...(await kingfisherFingerprints(root, ["--git-history", "full", "--branch", head], join(work, "kingfisher-history.json"))),
      ]);
      for (const { line, fingerprint, label } of baseline) {
        if (!found.has(fingerprint)) {
          fail(`.kingfisher-baseline.yml:${line} (${label}) matches no current finding; remove the entry`);
        }
      }
    }
  } finally {
    if (worktree !== null) {
      await git(["worktree", "remove", "--force", worktree]);
    }
    await git(["worktree", "prune"]);
    await rm(work, { recursive: true, force: true });
  }
  return failures.length === 0 ? 0 : 1;
}

async function main(): Promise<number> {
  const args = process.argv.slice(2);
  const local = args.includes("--local");
  const rest = args.filter((arg) => arg !== "--local");
  const mode = rest[0] ?? "scan";
  if (rest.length > 1) {
    log(`unexpected arguments; usage: secrets-scan.ts [scan|prepare] [--local]`);
    return 2;
  }
  if (mode === "prepare") {
    const { sha, description } = await preparePolicyRef(local);
    log(`policy base: ${sha ?? "none"} (${description})`);
    process.stdout.write(sha === null ? "" : `${sha}\n`);
    return 0;
  }
  if (mode === "scan") {
    return scan(local);
  }
  log(`unknown mode ${mode}; use scan or prepare`);
  return 2;
}

if (import.meta.main) {
  process.exit(
    await main().catch((error: unknown) => {
      log(error instanceof Error ? error.message : String(error));
      return 1;
    }),
  );
}
