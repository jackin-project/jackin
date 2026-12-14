// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { createHash } from "node:crypto";
import { lstat, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { isAbsolute, join, resolve } from "node:path";

const POLICY_FILES = [
  ".gitleaksignore",
  ".betterleaksignore",
  ".gitleaks-dir-ignore",
  ".gitleaks.toml",
  ".kingfisher-baseline.yml",
] as const;

type PolicyFile = (typeof POLICY_FILES)[number];

const FALLBACK_GITLEAKS_CONFIG = "[extend]\nuseDefault = true\n";

const GITLEAKS_DEFAULT = {
  version: "8.30.1",
  sha256: "e163e53b9e7e8a8511e77271e2b323ed057759542a6d988258afe3a1fa329caf",
};
const GITLEAKS_DEFAULT_NAME = `gitleaks-default-${GITLEAKS_DEFAULT.version}.toml`;
const GITLEAKS_DEFAULT_FILE = join(import.meta.dir, GITLEAKS_DEFAULT_NAME);
export const VENDORED_RULES_PATH = `ci/${GITLEAKS_DEFAULT_NAME}`;
const VENDORED_RULES_PATTERN = `^${VENDORED_RULES_PATH.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}$`;
const BRANCH_NAME = /^[A-Za-z0-9._/-]+$/;
const KINGFISHER_FLAGS = [
  "--confidence",
  "low",
  "--no-validate",
  "--redact",
  "--no-update-check",
  "--no-ignore",
];

export function kingfisherExclude(source: string): string[] {
  return ["--exclude", `${source}/${VENDORED_RULES_PATH}`];
}

interface Outcome {
  code: number;
  stdout: string;
  stderr: string;
}

const GIT_ENV_ALLOWLIST = ["PATH", "LANG", "TMPDIR"] as const;

const TOOL_ENV_PREFIX = /^(GIT_|GITLEAKS_|BETTERLEAKS_|KINGFISHER_|XDG_)/;

const sandbox = { home: "", allowFileProtocol: false };

const ISOLATION: Record<string, string> = {
  GIT_CONFIG_NOSYSTEM: "1",
  GIT_CONFIG_GLOBAL: "/dev/null",
  GIT_TERMINAL_PROMPT: "0",
};

export function gitEnvironment(
  source: Record<string, string | undefined>,
  home: string,
  extra: Record<string, string> = {},
): Record<string, string> {
  const env: Record<string, string> = {};
  for (const name of GIT_ENV_ALLOWLIST) {
    const value = source[name];
    if (value !== undefined) {
      env[name] = value;
    }
  }
  return { ...env, HOME: home, ...ISOLATION, ...extra };
}

export function scannerEnvironment(source: Record<string, string | undefined>, home: string): Record<string, string> {
  const env: Record<string, string> = {};
  for (const [name, value] of Object.entries(source)) {
    if (value !== undefined && !TOOL_ENV_PREFIX.test(name)) {
      env[name] = value;
    }
  }
  return { ...env, HOME: home, ...ISOLATION };
}

async function exec(
  command: string[],
  options: { cwd?: string; inherit?: boolean; env?: Record<string, string> } = {},
): Promise<Outcome> {
  const child = Bun.spawn(command, {
    cwd: options.cwd,
    env: options.env ?? scannerEnvironment(process.env, sandbox.home),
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
  if (sandbox.home === "") {
    throw new Error("the isolated home directory is not set up");
  }
  const protocols = sandbox.allowFileProtocol ? [] : ["-c", "protocol.file.allow=never", "-c", "protocol.ext.allow=never"];
  return exec(["git", "-c", "core.hooksPath=/dev/null", ...protocols, ...args], {
    cwd,
    env: gitEnvironment(process.env, sandbox.home, env),
  });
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

function usableBranch(name: string, source: string): string {
  if (!BRANCH_NAME.test(name) || name.startsWith("-") || name.includes("..")) {
    throw new Error(`${source} is not a usable branch name: ${JSON.stringify(name)}`);
  }
  return name;
}

const COMMIT_ID = /^[0-9a-f]{40}$/;

const REFUSED_PUSH_BASE = "the push base is not a strict ancestor of the default branch tip; refusing to scan";

async function pushedFrom(payloadPath: string | undefined): Promise<string> {
  let before: unknown;
  try {
    before = (JSON.parse(await readFile(payloadPath ?? "", "utf8")) as { before?: unknown }).before;
  } catch {
    throw new Error(REFUSED_PUSH_BASE);
  }
  if (typeof before !== "string" || !COMMIT_ID.test(before) || /^0+$/.test(before)) {
    throw new Error(REFUSED_PUSH_BASE);
  }
  return before;
}

async function isAncestor(commit: string, of: string): Promise<boolean> {
  return (await git(["merge-base", "--is-ancestor", commit, of])).code === 0;
}

export interface PolicyRef {
  sha: string | null;
  description: string;
}

export interface PushEvent {
  name: string | undefined;
  ref: string | undefined;
  payloadPath: string | undefined;
}

const EXPECTED_ORIGIN = /^https:\/\/github\.com\/jackin-project\/jackin(\.git)?$/;

const UNEXPECTED_ORIGIN = "the origin remote is not the expected repository; refusing to scan";

export function originIsExpected(url: string, allowed: string | null): boolean {
  return EXPECTED_ORIGIN.test(url) || (allowed !== null && url === allowed);
}

async function expectedOriginUrl(allowed: string | null): Promise<string> {
  const outcome = await git(["config", "--local", "--get", "remote.origin.url"]);
  const url = outcome.stdout.trim();
  if (outcome.code !== 0 || !originIsExpected(url, allowed)) {
    throw new Error(UNEXPECTED_ORIGIN);
  }
  return url;
}

export async function trustedBase(event: PushEvent, allowedOrigin: string | null): Promise<PolicyRef> {
  const url = await expectedOriginUrl(allowedOrigin);
  const symref = await mustGit(["ls-remote", "--symref", url, "HEAD"]);
  const named = /^ref: refs\/heads\/(\S+)\tHEAD$/m.exec(symref)?.[1];
  if (named === undefined) {
    throw new Error("the remote names no default branch, so the default branch is unknown");
  }
  const branch = usableBranch(named, "the remote HEAD");
  const tracking = `refs/remotes/origin/${branch}`;
  await mustGit(["fetch", "--no-tags", url, `+refs/heads/${branch}:${tracking}`]);
  await mustGit(["symbolic-ref", "refs/remotes/origin/HEAD", tracking]);
  const tip = await resolveCommit(tracking);

  let chosen: PolicyRef = {
    sha: tip,
    description: `the tip of the default branch origin/${branch}`,
  };
  if (event.name === "push" && event.ref === `refs/heads/${branch}`) {
    const before = await pushedFrom(event.payloadPath);
    if ((await git(["cat-file", "-e", `${before}^{commit}`])).code !== 0) {
      await git(["fetch", "--no-tags", url, before]);
    }
    if (before === tip || !(await isAncestor(before, tip))) {
      throw new Error(REFUSED_PUSH_BASE);
    }
    chosen = {
      sha: before,
      description: `the commit the push to origin/${branch} replaced, an ancestor of the default branch tip`,
    };
  }
  if (chosen.sha !== tip && !(chosen.sha !== null && (await isAncestor(chosen.sha, tip)))) {
    throw new Error("the policy base is neither the default branch tip nor an ancestor of it");
  }
  return chosen;
}

export async function preparePolicyRef(local: boolean, allowedOrigin: string | null): Promise<PolicyRef> {
  const head = await mustGit(["rev-parse", "HEAD"]);
  if ((await mustGit(["rev-parse", "--is-shallow-repository"])) === "true") {
    await mustGit(["fetch", "--no-tags", "--unshallow", local ? "origin" : await expectedOriginUrl(allowedOrigin), head]);
  }
  if (local) {
    const explicit = (process.env.SECRETS_POLICY_REF ?? "").trim();
    if (explicit !== "") {
      const sha = await resolveCommit(explicit);
      return { sha, description: `local run, SECRETS_POLICY_REF=${explicit}` };
    }
    return { sha: null, description: "local run, the working tree" };
  }
  return trustedBase(
    {
      name: process.env.GITHUB_EVENT_NAME,
      ref: process.env.GITHUB_REF,
      payloadPath: process.env.GITHUB_EVENT_PATH,
    },
    allowedOrigin,
  );
}

async function resolveCommit(ref: string): Promise<string> {
  return mustGit(["rev-parse", "--verify", "--end-of-options", `${ref}^{commit}`]);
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

async function indexedText(file: string, env?: Record<string, string>): Promise<string | null> {
  const outcome = await git(["show", `:${file}`], undefined, env);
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

async function sourceText(file: PolicyFile, ref: PolicyRef): Promise<string | null> {
  return ref.sha === null ? workingText(file) : commitText(ref.sha, file);
}

const COMMIT_KEYED = /^[0-9a-f]{40}:[^:\s]+:[a-z0-9-]+:[1-9][0-9]*$/;

const HISTORY_IGNORES = [".gitleaksignore", ".betterleaksignore"] as const;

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

function keepHeadEntries(baseText: string, headText: string): string {
  const head = new Set(entries(headText).map(({ entry }) => entry));
  return baseText
    .split("\n")
    .map((raw) => {
      const entry = raw.trim();
      return entry === "" || entry.startsWith("#") || head.has(entry) ? raw : "";
    })
    .join("\n");
}

export function keepHeadBaseline(baseText: string, headText: string): string {
  const head = new Set(baselineEntries(headText).map(({ fingerprint }) => fingerprint));
  const lines = baseText.split("\n");
  for (const { fingerprint, indices } of baselineEntries(baseText)) {
    if (!head.has(fingerprint)) {
      for (const index of indices) {
        lines[index] = "";
      }
    }
  }
  return lines.join("\n");
}

async function appliedPolicy(ref: PolicyRef): Promise<Record<PolicyFile, string>> {
  const raw = {} as Record<PolicyFile, string>;
  for (const file of POLICY_FILES) {
    raw[file] = (await sourceText(file, ref)) ?? (file === ".gitleaks.toml" ? FALLBACK_GITLEAKS_CONFIG : "");
  }
  const files = { ...raw };
  if (ref.sha !== null) {
    files[".gitleaks-dir-ignore"] = keepHeadEntries(raw[".gitleaks-dir-ignore"], (await commitText("HEAD", ".gitleaks-dir-ignore")) ?? "");
    files[".kingfisher-baseline.yml"] = keepHeadBaseline(raw[".kingfisher-baseline.yml"], (await commitText("HEAD", ".kingfisher-baseline.yml")) ?? "");
  }
  for (const file of HISTORY_IGNORES) {
    files[file] = await historyIgnore(file, raw[file], ref);
  }
  return files;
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
  indices: number[];
}

const BASELINE_ITEM = /^(\s*)- (?:path|fingerprint|rule_id|line):/;
const BASELINE_FIELD = /^\s*(?:- )?(path|fingerprint|rule_id):\s*['"]?([^'"]*?)['"]?\s*$/;

export function baselineEntries(text: string): BaselineEntry[] {
  const lines = text.split("\n");
  const found: BaselineEntry[] = [];
  let index = 0;
  while (index < lines.length) {
    const item = BASELINE_ITEM.exec(lines[index] ?? "");
    if (item === null) {
      index += 1;
      continue;
    }
    const depth = (item[1] ?? "").length;
    const fields: Record<string, string> = {};
    const indices: number[] = [];
    let next = index;
    for (; next < lines.length; next += 1) {
      const raw = lines[next] ?? "";
      if (next > index && raw.trim() !== "" && raw.length - raw.trimStart().length <= depth) {
        break;
      }
      if (raw.trim() === "") {
        continue;
      }
      indices.push(next);
      const field = BASELINE_FIELD.exec(raw);
      if (field !== null) {
        fields[field[1] ?? ""] = field[2] ?? "";
      }
    }
    if ((fields.fingerprint ?? "") !== "") {
      found.push({
        line: index + 1,
        fingerprint: fields.fingerprint ?? "",
        label: `${fields.path ?? ""}:${fields.rule_id ?? ""}`,
        indices,
      });
    }
    index = next;
  }
  return found;
}

async function jsonList(path: string): Promise<unknown[]> {
  const parsed: unknown = JSON.parse(await readFile(path, "utf8"));
  return Array.isArray(parsed) ? parsed : [];
}

function extendsDefaultOnly(base: string): Record<string, unknown> {
  const parsed = Bun.TOML.parse(base) as Record<string, unknown>;
  const extend = parsed.extend as Record<string, unknown> | undefined;
  if (extend === undefined || Object.keys(extend).length !== 1 || extend.useDefault !== true) {
    throw new Error(".gitleaks.toml must extend the default rules with exactly [extend] useDefault = true; refusing to scan");
  }
  return parsed;
}

export function gitleaksScanConfig(base: string, rulesPath: string): string {
  extendsDefaultOnly(base);
  if (/['\n]/.test(rulesPath)) {
    throw new Error(`the default rules path is not usable in a TOML literal string: ${JSON.stringify(rulesPath)}`);
  }
  const text = base.replace(/^useDefault[ \t]*=[ \t]*true[ \t]*$/m, `path = '${rulesPath}'`);
  const extend = (Bun.TOML.parse(text) as { extend?: Record<string, unknown> }).extend ?? {};
  if (extend.path !== rulesPath || "useDefault" in extend) {
    throw new Error("could not point .gitleaks.toml at the default rules without their path allowlist; refusing to scan");
  }
  return `${text.trimEnd()}\n${vendoredRulesAllowlist()}`;
}

export function vendoredRulesAllowlist(): string {
  return `\n[[allowlists]]\ndescription = "the pinned upstream default rules, exact path only"\npaths = ['''${VENDORED_RULES_PATTERN}''']\n`;
}

export function betterleaksScanConfig(base: string): string {
  const parsed = extendsDefaultOnly(base);
  if ("prefilter" in parsed) {
    throw new Error(".gitleaks.toml sets a prefilter, which would skip files before they are scanned; refusing to scan");
  }
  return `prefilter = "false"\n${base.trimEnd()}\n${vendoredRulesAllowlist()}`;
}

export function withoutGlobalPathAllowlist(text: string): string {
  const lines = text.split("\n");
  const table = lines.indexOf("[allowlist]");
  const first = lines.findIndex((line, index) => index > table && line === "paths = [");
  const last = lines.findIndex((line, index) => index > first && line === "]");
  const rules = lines.findIndex((line, index) => index > table && line.startsWith("[["));
  if (table < 0 || first < 0 || last < 0 || rules < 0 || first > rules || last > rules) {
    throw new Error("the gitleaks default rules have no [allowlist] paths array; refusing to scan");
  }
  const stripped = [...lines.slice(0, first), ...lines.slice(last + 1)].join("\n");
  const before = Bun.TOML.parse(text) as { allowlist: Record<string, unknown> };
  const after = Bun.TOML.parse(stripped) as { allowlist: Record<string, unknown> };
  const { paths: _paths, ...kept } = before.allowlist;
  const expected = { ...before, allowlist: kept };
  if ("paths" in after.allowlist || JSON.stringify(after) !== JSON.stringify(expected)) {
    throw new Error("removing the allowlist paths changed more than the paths; refusing to scan");
  }
  return stripped;
}

export const KINGFISHER_ONLY_PATHS: readonly string[] = [String.raw`(?:^|/)@octokit/auth-token/README\.md$`];

export function ruleLevelPathPatterns(rules: string): string[] {
  const parsed = Bun.TOML.parse(rules) as { rules?: { allowlist?: { paths?: string[] }; allowlists?: { paths?: string[] }[] }[] };
  const found = new Set<string>(KINGFISHER_ONLY_PATHS);
  for (const rule of parsed.rules ?? []) {
    for (const allowlist of [...(rule.allowlists ?? []), ...(rule.allowlist === undefined ? [] : [rule.allowlist])]) {
      for (const path of allowlist.paths ?? []) {
        found.add(path);
      }
    }
  }
  return [...found].sort((a, b) => a.localeCompare(b));
}

export function rejectedPaths(paths: readonly string[], patterns: readonly string[]): string[] {
  const compiled = patterns.map((pattern) => (pattern.startsWith("(?i)") ? new RegExp(pattern.slice(4), "i") : new RegExp(pattern)));
  return [...new Set(paths.filter((path) => compiled.some((regex) => regex.test(path))))].sort((a, b) => a.localeCompare(b));
}

function sha256(text: string): string {
  return createHash("sha256").update(text).digest("hex");
}

async function writeScanConfigs(
  policyDir: string,
  baseToml: string,
): Promise<{ gitleaksConfig: string; betterleaksConfig: string; defaultText: string }> {
  const defaultRules = join(policyDir, "gitleaks-default-rules.toml");
  const defaultText = await gitleaksDefaultRules();
  await writeFile(defaultRules, withoutGlobalPathAllowlist(defaultText));
  const gitleaksConfig = join(policyDir, "gitleaks.scan.toml");
  const betterleaksConfig = join(policyDir, "betterleaks.scan.toml");
  await writeFile(gitleaksConfig, gitleaksScanConfig(baseToml, defaultRules));
  await writeFile(betterleaksConfig, betterleaksScanConfig(baseToml));
  return { gitleaksConfig, betterleaksConfig, defaultText };
}

async function gitleaksDefaultRules(): Promise<string> {
  const { version, sha256: expected } = GITLEAKS_DEFAULT;
  const probe = await exec(["gitleaks", "version"], { cwd: sandbox.home });
  const installed = probe.stdout.trim();
  if (installed !== version) {
    throw new Error(
      `gitleaks ${installed || `(exit ${probe.code}: ${probe.stderr.trim()})`} is installed but the default rules are pinned for ${version}; update GITLEAKS_DEFAULT and ci/gitleaks-default-${version}.toml`,
    );
  }
  const text = await readFile(GITLEAKS_DEFAULT_FILE, "utf8");
  if (sha256(text) !== expected) {
    throw new Error(`${GITLEAKS_DEFAULT_FILE} has sha256 ${sha256(text)}, not the pinned ${expected}`);
  }
  return text;
}

async function requireVendoredRulesPinned(tree: string, head: string): Promise<void> {
  const refuse = (where: string, digest: string): never => {
    throw new Error(`${VENDORED_RULES_PATH} in ${where} has sha256 ${digest}, not the pinned ${GITLEAKS_DEFAULT.sha256}; refusing to exclude it from the scan`);
  };
  const present = await readFile(join(tree, VENDORED_RULES_PATH), "utf8").catch(() => null);
  if (present !== null && sha256(present) !== GITLEAKS_DEFAULT.sha256) {
    refuse("the scanned tree", sha256(present));
  }
  const commits = (await mustGit(["log", "--full-history", "-m", "--format=%H", head, "--", VENDORED_RULES_PATH])).split("\n").filter((line) => line !== "");
  for (const commit of commits) {
    const outcome = await git(["show", `${commit}:${VENDORED_RULES_PATH}`]);
    if (outcome.code === 0 && sha256(outcome.stdout) !== GITLEAKS_DEFAULT.sha256) {
      refuse(`commit ${commit}`, sha256(outcome.stdout));
    }
  }
}

async function pathsToReject(tree: string, head: string, patterns: readonly string[]): Promise<string[]> {
  const listed = await Promise.all([
    mustGit(["-c", "core.quotePath=false", "ls-files", "-z"], tree),
    mustGit(["-c", "core.quotePath=false", "log", "--full-history", "-m", "--no-renames", "--name-only", "--format=", "-z", head]),
  ]);
  return rejectedPaths(listed.flatMap((text) => text.split("\0")).filter((path) => path !== ""), patterns);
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
  cwd: string,
  source: string,
  historyArgs: string[],
  report: string,
): Promise<Set<string>> {
  await exec(
    ["kingfisher", "scan", source, ...historyArgs, ...KINGFISHER_FLAGS, ...kingfisherExclude(source), "--no-dedup", "--format", "json", "--output", report],
    { cwd },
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

export async function scan(local: boolean, allowedOrigin: string | null): Promise<number> {
  const root = await mustGit(["rev-parse", "--show-toplevel"]);
  process.chdir(root);
  const ref = await preparePolicyRef(local, allowedOrigin);
  const { sha, description } = ref;
  const head = await mustGit(["rev-parse", "HEAD"]);
  const gitDir = await mustGit(["rev-parse", "--absolute-git-dir"]);
  log(`policy files: ${sha ?? "the working tree"} (${description})`);

  const work = await mkdtemp(join(tmpdir(), "secrets-scan-"));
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
    const applied = await appliedPolicy(ref);
    for (const file of POLICY_FILES) {
      await writeFile(join(policy, file), applied[file]);
    }
    const { gitleaksConfig, betterleaksConfig, defaultText } = await writeScanConfigs(policy, applied[".gitleaks.toml"]);
    const dirIgnore = join(policy, ".gitleaks-dir-ignore");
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

    await requireVendoredRulesPinned(tree, head);
    for (const path of await pathsToReject(tree, head, ruleLevelPathPatterns(defaultText))) {
      fail(`${path} matches a path allowlist of the default scanner rules, which would skip it; remove the path from the tree and history`);
    }

    const leakArgs = (config: string): string[] => [
      "--config", config, "--ignore-gitleaks-allow", "--redact", "--no-banner",
    ];
    const scans: { label: string; command: string[]; cwd: string }[] = [
      {
        label: "gitleaks dir",
        command: ["gitleaks", "dir", ".", ...leakArgs(gitleaksConfig), "--gitleaks-ignore-path", dirIgnore],
        cwd: tree,
      },
      {
        label: "gitleaks git",
        command: ["gitleaks", "git", gitDir, ...leakArgs(gitleaksConfig), "--gitleaks-ignore-path", join(policy, ".gitleaksignore"), "--log-opts", `-m ${head}`],
        cwd: work,
      },
      {
        label: "betterleaks dir",
        command: ["betterleaks", "dir", ".", ...leakArgs(betterleaksConfig), "--gitleaks-ignore-path", dirIgnore],
        cwd: tree,
      },
      {
        label: "betterleaks git",
        command: ["betterleaks", "git", gitDir, ...leakArgs(betterleaksConfig), "--gitleaks-ignore-path", policy, "--log-opts", `-m ${head}`],
        cwd: work,
      },
      {
        label: "kingfisher dir",
        command: ["kingfisher", "scan", ".", "--git-history", "none", ...KINGFISHER_FLAGS, ...kingfisherExclude("."), "--baseline-file", join(policy, ".kingfisher-baseline.yml")],
        cwd: tree,
      },
      {
        label: "kingfisher history",
        command: ["kingfisher", "scan", root, "--git-history", "full", "--branch", head, ...KINGFISHER_FLAGS, ...kingfisherExclude(root), "--baseline-file", join(policy, ".kingfisher-baseline.yml")],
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

    const dirEntries = entries(applied[".gitleaks-dir-ignore"]);
    if (dirEntries.length > 0) {
      log("checking .gitleaks-dir-ignore against the current dir findings");
      const found = new Set([
        ...(await leakFingerprints("gitleaks", tree, gitleaksConfig, empty, join(work, "gitleaks-dir.json"))),
        ...(await leakFingerprints("betterleaks", tree, betterleaksConfig, empty, join(work, "betterleaks-dir.json"))),
      ]);
      for (const { line } of dirEntries.filter(({ entry }) => !found.has(entry))) {
        fail(`.gitleaks-dir-ignore:${line} matches no current dir finding; remove the entry`);
      }
    }

    const baseline = baselineEntries(applied[".kingfisher-baseline.yml"]);
    if (baseline.length > 0) {
      log("checking .kingfisher-baseline.yml against the current findings");
      const found = new Set([
        ...(await kingfisherFingerprints(tree, ".", ["--git-history", "none"], join(work, "kingfisher-dir.json"))),
        ...(await kingfisherFingerprints(root, root, ["--git-history", "full", "--branch", head], join(work, "kingfisher-history.json"))),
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

type HookTool = "gitleaks" | "betterleaks";
type HookKind = "dir" | "git";

const HOOK_USAGE = "usage: secrets-scan.ts hook <gitleaks|betterleaks> <dir|git> [-- <git log options>]";
const HOOK_LOG_OPTIONS = new Set(["-m", "HEAD", "--not", "--remotes", "--full-history", "--all"]);

function parseHook(args: string[]): { tool: HookTool; kind: HookKind; logOpts: string } | { error: string } {
  const tool = args[0];
  const kind = args[1];
  if ((tool !== "gitleaks" && tool !== "betterleaks") || (kind !== "dir" && kind !== "git")) {
    return { error: HOOK_USAGE };
  }
  const rest = args.slice(2);
  if (kind === "dir") {
    return rest.length === 0 ? { tool, kind, logOpts: "" } : { error: HOOK_USAGE };
  }
  const log = rest[0] === "--" ? rest.slice(1) : null;
  if (log === null || log.length === 0) {
    return { error: HOOK_USAGE };
  }
  if (log.some((arg) => !HOOK_LOG_OPTIONS.has(arg))) {
    return { error: "a git hook scan only accepts -m, HEAD, --not, --remotes, --full-history, and --all" };
  }
  if (!log.includes("-m")) {
    return { error: "a git hook scan must pass -m so a merge commit resolution is scanned" };
  }
  return { tool, kind, logOpts: log.join(" ") };
}

async function pendingIndex(): Promise<Record<string, string>> {
  const index = process.env.GIT_INDEX_FILE;
  if (index === undefined || index === "") {
    return {};
  }
  if (index.includes("\n") || index.includes("\0")) {
    throw new Error("GIT_INDEX_FILE must be a path");
  }
  const root = await mustGit(["rev-parse", "--show-toplevel"]);
  const resolved = isAbsolute(index) ? index : resolve(root, index);
  const info = await lstat(resolved);
  if (info.isSymbolicLink() || !info.isFile()) {
    throw new Error("GIT_INDEX_FILE must be a regular file");
  }
  return { GIT_INDEX_FILE: resolved };
}

async function copiedIgnore(
  directory: string,
  name: string,
  policyDir: string,
  history: boolean,
): Promise<string> {
  const path = join(directory, name);
  await refuseSymlink(path);
  let text = "";
  try {
    if ((await lstat(path)).isFile()) {
      text = await readFile(path, "utf8");
    }
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ENOENT") {
      throw error;
    }
  }
  if (history) {
    const filtered = filterHistoryIgnore(text);
    const lines = [...filtered.comments, ...filtered.keyed];
    text = lines.length === 0 ? "" : `${lines.join("\n")}\n`;
  }
  const out = join(policyDir, name);
  await writeFile(out, text);
  return out;
}

async function runHook(args: string[]): Promise<number> {
  const parsed = parseHook(args);
  if ("error" in parsed) {
    log(parsed.error);
    return 2;
  }
  const { tool, kind, logOpts } = parsed;
  const root = await mustGit(["rev-parse", "--show-toplevel"]);
  process.chdir(root);
  const work = await mkdtemp(join(tmpdir(), "secrets-scan-hook-"));
  let tree: string | null = null;
  try {
    const policy = join(work, "policy");
    await mkdir(policy);
    const indexEnv = kind === "dir" ? await pendingIndex() : {};
    const base = kind === "dir"
      ? (await indexedText(".gitleaks.toml", indexEnv)) ?? FALLBACK_GITLEAKS_CONFIG
      : (await commitText("HEAD", ".gitleaks.toml")) ?? FALLBACK_GITLEAKS_CONFIG;
    const { gitleaksConfig, betterleaksConfig } = await writeScanConfigs(policy, base);
    const config = tool === "gitleaks" ? gitleaksConfig : betterleaksConfig;
    const common = ["--config", config, "--ignore-gitleaks-allow", "--redact", "--no-banner"];
    let command: string[];
    let cwd: string;
    if (kind === "dir") {
      tree = await mkdtemp(join(tmpdir(), "secrets-scan-index-"));
      await mustGit(["checkout-index", "--all", `--prefix=${tree}/`], undefined, indexEnv);
      const ignore = await copiedIgnore(tree, ".gitleaks-dir-ignore", policy, false);
      await Promise.all(POLICY_FILES.map((file) => rm(join(tree, file), { force: true })));
      await requireVendoredRulesPinned(tree, "HEAD");
      command = [tool, "dir", ".", ...common, "--verbose", "--gitleaks-ignore-path", ignore];
      cwd = tree;
    } else {
      const ignoreName = tool === "gitleaks" ? ".gitleaksignore" : ".betterleaksignore";
      const ignore = await copiedIgnore(root, ignoreName, policy, true);
      await requireVendoredRulesPinned(root, "HEAD");
      const gitDir = await mustGit(["rev-parse", "--absolute-git-dir"]);
      command = [tool, "git", gitDir, ...common, "--gitleaks-ignore-path", ignore, "--log-opts", logOpts];
      cwd = work;
    }
    const label = `${tool} ${kind}`;
    log(label);
    const outcome = await exec(command, { cwd, inherit: true });
    if (outcome.code !== 0) {
      log(`${label} reported findings or failed (exit ${outcome.code})`);
      return outcome.code;
    }
    return 0;
  } finally {
    if (tree !== null) {
      await rm(tree, { recursive: true, force: true });
    }
    await rm(work, { recursive: true, force: true });
  }
}

async function main(): Promise<number> {
  const args = process.argv.slice(2);
  sandbox.home = await mkdtemp(join(tmpdir(), "secrets-scan-home-"));
  try {
    if (args[0] === "hook") {
      return await runHook(args.slice(1));
    }
    const local = args.includes("--local");
    let rest = args.filter((arg) => arg !== "--local");
    let allowedOrigin: string | null = null;
    const flag = rest.indexOf("--allow-origin");
    if (flag >= 0) {
      allowedOrigin = rest[flag + 1] ?? null;
      rest = rest.filter((_, index) => index !== flag && index !== flag + 1);
      sandbox.allowFileProtocol = allowedOrigin !== null;
    }
    const mode = rest[0] ?? "scan";
    if (rest.length > 1 || (flag >= 0 && allowedOrigin === null)) {
      log("unexpected arguments; usage: secrets-scan.ts [scan|prepare|hook] [--local] [--allow-origin <url>]");
      return 2;
    }
    sandbox.allowFileProtocol ||= local;
    if (mode === "prepare") {
      const { sha, description } = await preparePolicyRef(local, allowedOrigin);
      log(`policy base: ${sha ?? "none"} (${description})`);
      process.stdout.write(sha === null ? "" : `${sha}\n`);
      return 0;
    }
    if (mode === "scan") {
      return await scan(local, allowedOrigin);
    }
    log(`unknown mode ${mode}; use scan, prepare or hook`);
    return 2;
  } finally {
    await rm(sandbox.home, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  process.exit(
    await main().catch((error: unknown) => {
      log(error instanceof Error ? error.message : String(error));
      return 1;
    }),
  );
}
