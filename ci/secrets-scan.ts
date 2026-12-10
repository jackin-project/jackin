// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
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

function policyBranch(): string | null {
  if (process.env.GITHUB_EVENT_NAME !== "pull_request") {
    return null;
  }
  const base = process.env.GITHUB_BASE_REF ?? "";
  if (!BRANCH_NAME.test(base) || base.startsWith("-")) {
    throw new Error("a pull_request run has no usable GITHUB_BASE_REF");
  }
  return base;
}

export async function preparePolicyRef(): Promise<string | null> {
  const head = await mustGit(["rev-parse", "HEAD"]);
  if ((await mustGit(["rev-parse", "--is-shallow-repository"])) === "true") {
    await mustGit(["fetch", "--no-tags", "--unshallow", "origin", head]);
  }
  let ref = (process.env.SECRETS_POLICY_REF ?? "").trim() || null;
  if (ref === null) {
    const base = policyBranch();
    if (base !== null) {
      ref = `refs/remotes/origin/${base}`;
      await mustGit(["fetch", "--no-tags", "origin", `+refs/heads/${base}:${ref}`]);
    }
  }
  if (ref === null) {
    return null;
  }
  return mustGit(["rev-parse", "--verify", `${ref}^{commit}`]);
}

async function baseText(sha: string, file: string): Promise<string | null> {
  const outcome = await git(["show", `${sha}:${file}`]);
  return outcome.code === 0 ? outcome.stdout : null;
}

async function workingText(file: string): Promise<string | null> {
  try {
    return await readFile(file, "utf8");
  } catch {
    return null;
  }
}

async function policyText(file: PolicyFile, sha: string | null): Promise<string> {
  if (sha === null) {
    return (await workingText(file)) ?? (file === ".gitleaks.toml" ? FALLBACK_GITLEAKS_CONFIG : "");
  }
  const found = await baseText(sha, file);
  if (found !== null) {
    return found;
  }
  if (file === ".gitleaks-dir-ignore") {
    log("the policy base has no .gitleaks-dir-ignore; the dir scans use its .gitleaksignore, which served them before the split");
    return (await baseText(sha, ".gitleaksignore")) ?? "";
  }
  return file === ".gitleaks.toml" ? FALLBACK_GITLEAKS_CONFIG : "";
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

export async function scan(): Promise<number> {
  const root = await mustGit(["rev-parse", "--show-toplevel"]);
  process.chdir(root);
  const sha = await preparePolicyRef();
  const head = await mustGit(["rev-parse", "HEAD"]);
  const gitDir = await mustGit(["rev-parse", "--absolute-git-dir"]);
  log(sha === null ? "policy files: the working tree" : `policy files: ${sha}`);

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
    await Promise.all([policy, empty].map((dir) => mkdir(dir)));
    const gitleaksConfig = join(policy, ".gitleaks.toml");
    for (const file of POLICY_FILES) {
      await writeFile(join(policy, file), await policyText(file, sha));
    }
    await mustGit(["worktree", "prune"]);
    const indexTree = await mustGit(["write-tree"]);
    await mustGit(["worktree", "add", "--detach", "--no-checkout", tree, "HEAD"]);
    worktree = tree;
    const treeIndex = { GIT_INDEX_FILE: join(await mustGit(["rev-parse", "--absolute-git-dir"], tree), "index") };
    await mustGit(["read-tree", indexTree], tree, treeIndex);
    await mustGit(["checkout-index", "--all"], tree, treeIndex);
    const treeText = async (file: PolicyFile): Promise<string> =>
      (await workingText(join(tree, file))) ?? "";
    const dirIgnoreText = await treeText(".gitleaks-dir-ignore");
    const baselineText = await treeText(".kingfisher-baseline.yml");
    for (const file of POLICY_FILES) {
      await writeFile(join(tree, file), await readFile(join(policy, file)));
    }

    const leakArgs = [
      "--config", gitleaksConfig, "--ignore-gitleaks-allow", "--redact", "--no-banner",
    ];
    const scans: { label: string; command: string[]; cwd: string }[] = [
      {
        label: "gitleaks dir",
        command: ["gitleaks", "dir", ".", ...leakArgs, "--gitleaks-ignore-path", join(policy, ".gitleaks-dir-ignore")],
        cwd: tree,
      },
      {
        label: "gitleaks git",
        command: ["gitleaks", "git", gitDir, ...leakArgs, "--gitleaks-ignore-path", join(policy, ".gitleaksignore"), "--log-opts", head],
        cwd: work,
      },
      {
        label: "betterleaks dir",
        command: ["betterleaks", "dir", ".", ...leakArgs, "--gitleaks-ignore-path", join(policy, ".gitleaks-dir-ignore")],
        cwd: tree,
      },
      {
        label: "betterleaks git",
        command: ["betterleaks", "git", gitDir, ...leakArgs, "--gitleaks-ignore-path", policy, "--log-opts", head],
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

    await writeFile(join(tree, ".gitleaksignore"), "");
    await writeFile(join(tree, ".betterleaksignore"), "");
    const dirEntries = entries(dirIgnoreText);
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

    const baseline = baselineEntries(baselineText);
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
  const mode = process.argv[2] ?? "scan";
  if (mode === "prepare") {
    const sha = await preparePolicyRef();
    process.stdout.write(sha === null ? "" : `${sha}\n`);
    return 0;
  }
  if (mode === "scan") {
    return scan();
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
