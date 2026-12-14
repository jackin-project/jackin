// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { afterAll, describe, expect, test } from "bun:test";
import { mkdir, mkdtemp, readdir, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

import {
  baselineEntries,
  betterleaksScanConfig,
  filterHistoryIgnore,
  gitEnvironment,
  gitleaksScanConfig,
  keepHeadBaseline,
  originIsExpected,
  rejectedPaths,
  ruleLevelPathPatterns,
  scannerEnvironment,
  VENDORED_RULES_PATH,
  withoutGlobalPathAllowlist,
} from "./secrets-scan.ts";

const SCRIPT = join(import.meta.dir, "secrets-scan.ts");
const BUN = ["bun", "--no-env-file", "--config=/dev/null"];
const scratch: string[] = [];

afterAll(async () => {
  await Promise.all(scratch.map((dir) => rm(dir, { recursive: true, force: true })));
});

function cleanEnv(extra: Record<string, string> = {}): Record<string, string> {
  const env: Record<string, string> = {};
  for (const [key, value] of Object.entries(process.env)) {
    if (value !== undefined && !/^(GITHUB_|CI$|SECRETS_POLICY_REF$|GIT_)/.test(key)) {
      env[key] = value;
    }
  }
  return { ...env, ...extra };
}

async function run(
  command: string[],
  cwd: string,
  env: Record<string, string> = {},
): Promise<{ code: number; out: string; err: string }> {
  const child = Bun.spawn(command, { cwd, env: cleanEnv(env), stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const [out, err] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text()]);
  return { code: await child.exited, out: out.trim(), err };
}

const GIT_IDENTITY = [
  "git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
  "-c", "commit.gpgsign=false", "-c", "protocol.file.allow=always",
];

async function git(cwd: string, ...args: string[]): Promise<string> {
  const result = await run([...GIT_IDENTITY, ...args], cwd);
  if (result.code !== 0) {
    throw new Error(`git ${args.join(" ")}: ${result.err}`);
  }
  return result.out;
}

interface Scratch {
  dir: string;
  clone: string;
  origin: string;
  originUrl: string;
}

async function scratchClone(originHead = true): Promise<Scratch> {
  const dir = await mkdtemp(join(tmpdir(), "secrets-scan-test-"));
  scratch.push(dir);
  const origin = join(dir, "origin.git");
  const clone = join(dir, "clone");
  await git(dir, "init", "-q", "--bare", "-b", "main", origin);
  await git(dir, "clone", "-q", origin, clone);
  await git(clone, "checkout", "-q", "-b", "main");
  await writeFile(join(clone, "README.md"), "scratch\n");
  await git(clone, "add", "--all");
  await git(clone, "commit", "-q", "-m", "base");
  await git(clone, "push", "-q", "origin", "main");
  if (originHead) {
    await git(clone, "remote", "set-head", "origin", "main");
  }
  return { dir, clone, origin, originUrl: origin };
}

const CI = { GITHUB_ACTIONS: "true" };

async function writePayload(world: Scratch, payload: unknown, name = "event.json"): Promise<string> {
  const path = join(world.dir, name);
  await writeFile(path, typeof payload === "string" ? payload : JSON.stringify(payload));
  return path;
}

async function commitAll(clone: string, message: string): Promise<string> {
  await git(clone, "add", "--all");
  await git(clone, "commit", "-q", "-m", message);
  return git(clone, "rev-parse", "HEAD");
}

const TOKEN_FILE = "a.ts";

async function writeToken(clone: string, token = fakeGithubToken()): Promise<void> {
  await writeFile(join(clone, TOKEN_FILE), `export const token = "${token}";\n`);
}

async function kingfisherIdentity(world: Scratch, token: string): Promise<{ id: string; fingerprint: string }> {
  const output = await mkdtemp(join(tmpdir(), "secrets-scan-report-"));
  scratch.push(output);
  const baseline = join(output, "baseline.yml");
  await writeToken(world.clone, token);
  const result = await run(
    [
      "kingfisher", "scan", ".", "--git-history", "none", "--confidence", "low", "--no-validate", "--redact",
      "--no-update-check", "--no-ignore", "--baseline-file", baseline, "--manage-baseline",
    ],
    world.clone,
  );
  await rm(join(world.clone, TOKEN_FILE), { force: true });
  const text = await readFile(baseline, "utf8").catch(() => "");
  const id = /^- id: (.+)$/m.exec(text)?.[1];
  const fingerprint = /^ {4}fingerprint: '?([^'\n]+)'?$/m.exec(text)?.[1];
  if (id === undefined || fingerprint === undefined) {
    throw new Error(`kingfisher wrote no baseline entry for the fake token (exit ${result.code})`);
  }
  return { id, fingerprint };
}

function baselineOf(id: string, fingerprints: string[]): string {
  return [
    "version: 2",
    "fingerprint_algorithm: kingfisher-v1",
    "repositories:",
    `- id: ${id}`,
    "  findings:",
    ...fingerprints.flatMap((fingerprint) => [
      `  - path: ${TOKEN_FILE}`,
      `    fingerprint: '${fingerprint}'`,
      "    rule_id: betterleaks.github-pat",
      "    line: 1",
      "    first_seen_at: 2026-01-01T00:00:00.000000+00:00",
      "    last_updated_at: 2026-01-01T00:00:00.000000+00:00",
    ]),
    "",
  ].join("\n");
}

function fakeGithubToken(seed = "secrets-scan-test"): string {
  const alphabet = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
  const bytes = new Bun.CryptoHasher("sha512").update(seed).digest();
  return `ghp_${Array.from(bytes.subarray(0, 36), (byte) => alphabet[byte % alphabet.length]).join("")}`;
}

const REFUSED = "the push base is not a strict ancestor of the default branch tip; refusing to scan";

interface BranchWorld {
  world: Scratch;
  mainSha: string;
  featureSha: string;
}

async function branchWorld(originHead = false): Promise<BranchWorld> {
  const world = await scratchClone(originHead);
  const mainSha = await git(world.clone, "rev-parse", "HEAD");
  await git(world.clone, "checkout", "-q", "-b", "feature");
  await writeFile(join(world.clone, "feature.txt"), "feature\n");
  const featureSha = await commitAll(world.clone, "feature work");
  await git(world.clone, "push", "-q", "origin", "feature");
  return { world, mainSha, featureSha };
}

async function runWithoutMise(command: string[], cwd: string, env: Record<string, string> = {}) {
  const clean = Object.fromEntries(Object.entries(cleanEnv(env)).filter(([name]) => !name.startsWith("MISE_")));
  const child = Bun.spawn(command, { cwd, env: { ...clean, ...env }, stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const [out, err] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text()]);
  return { code: await child.exited, out: out.trim(), err };
}

describe("trustedBase through prepare", () => {
  async function prepare(world: Scratch, env: Record<string, string>, ...flags: string[]) {
    return run([...BUN, SCRIPT, "prepare", "--allow-origin", world.originUrl, ...flags], world.clone, env);
  }

  test("every event but a push to the default branch gets the default branch tip, whatever the event names", async () => {
    const { world, mainSha, featureSha } = await branchWorld();
    const mergeGroup = await writePayload(world, { merge_group: { base_ref: "refs/heads/feature" } }, "merge.json");
    const pushed = await writePayload(world, { before: featureSha }, "push.json");

    expect((await prepare(world, {}, "--local")).out).toBe("");
    const events: Record<string, string>[] = [
      { GITHUB_EVENT_NAME: "pull_request", GITHUB_BASE_REF: "feature" },
      { GITHUB_EVENT_NAME: "pull_request_target", GITHUB_BASE_REF: "feature" },
      { GITHUB_EVENT_NAME: "merge_group", GITHUB_EVENT_PATH: mergeGroup },
      { GITHUB_EVENT_NAME: "workflow_dispatch", GITHUB_REF: "refs/heads/feature" },
      { GITHUB_EVENT_NAME: "schedule", GITHUB_REF: "refs/heads/main" },
      { GITHUB_EVENT_NAME: "push", GITHUB_REF: "refs/heads/feature", GITHUB_EVENT_PATH: pushed },
      { GITHUB_EVENT_NAME: "push", GITHUB_REF: "refs/tags/v1", GITHUB_EVENT_PATH: pushed },
      { GITHUB_EVENT_NAME: "" },
      {},
    ];
    for (const event of events) {
      const result = await prepare(world, { ...CI, ...event });
      expect(result.out, `${JSON.stringify(event)} ${result.err}`).toBe(mainSha);
      expect(result.out).not.toBe(featureSha);
    }
  }, 240_000);

  test("a push to the default branch takes `before` only as a strict ancestor of the fetched tip", async () => {
    const world = await scratchClone(false);
    const before = await git(world.clone, "rev-parse", "HEAD");
    await writeFile(join(world.clone, "pushed.txt"), "pushed\n");
    const tip = await commitAll(world.clone, "pushed");
    await git(world.clone, "push", "-q", "origin", "main");
    await git(world.clone, "checkout", "-q", "-b", "feature");
    await writeFile(join(world.clone, "feature.txt"), "feature\n");
    const feature = await commitAll(world.clone, "feature work");
    const env = { ...CI, GITHUB_EVENT_NAME: "push", GITHUB_REF: "refs/heads/main" };
    const withBefore = async (payload: unknown) =>
      prepare(world, { ...env, GITHUB_EVENT_PATH: await writePayload(world, payload, "before.json") });

    const good = await withBefore({ before });
    expect(good.out, good.err).toBe(before);

    const refused: [string, unknown][] = [
      ["the tip itself", { before: tip }],
      ["a commit of the pull request", { before: feature }],
      ["a commit nobody has", { before: "1".repeat(40) }],
      ["a zero before", { before: "0".repeat(40) }],
      ["a malformed before", { before: "not-a-sha" }],
      ["no before", { repository: { default_branch: "main" } }],
    ];
    for (const [name, payload] of refused) {
      const result = await withBefore(payload);
      expect(result.code, name).toBe(1);
      expect(result.out, name).toBe("");
      expect(result.err, name).toContain(REFUSED);
    }
    for (const eventPath of [undefined, join(world.dir, "absent.json")]) {
      const result = await prepare(world, eventPath === undefined ? env : { ...env, GITHUB_EVENT_PATH: eventPath });
      expect(result.code).toBe(1);
      expect(result.err).toContain(REFUSED);
    }
    await writeFile(join(world.dir, "malformed.json"), "{not json");
    expect((await prepare(world, { ...env, GITHUB_EVENT_PATH: join(world.dir, "malformed.json") })).err).toContain(REFUSED);
  }, 240_000);

  test("a spoofed ref cannot pull the base out of the default branch history", async () => {
    const { world, mainSha, featureSha } = await branchWorld();
    const crafted = await writePayload(world, { before: featureSha, pull_request: { head: { sha: featureSha } } }, "crafted.json");
    const plain = await writePayload(world, { pull_request: { head: { sha: featureSha } } }, "plain.json");

    for (const payload of [crafted, plain]) {
      const spoofed = await prepare(world, { ...CI, GITHUB_EVENT_NAME: "push", GITHUB_REF: "refs/heads/main", GITHUB_EVENT_PATH: payload });
      expect(spoofed.code, spoofed.err).toBe(1);
      expect(spoofed.err).toContain(REFUSED);
    }
    const named = await prepare(world, { ...CI, GITHUB_EVENT_NAME: "pull_request", GITHUB_REF: "refs/heads/main", GITHUB_EVENT_PATH: crafted });
    expect(named.out).toBe(mainSha);
  }, 120_000);

  test("a pull request checkout of depth 1, which never fetched the default branch, still resolves the tip", async () => {
    const { world, mainSha, featureSha } = await branchWorld();
    const url = `file://${world.origin}`;
    await git(world.origin, "update-ref", "refs/pull/1/merge", featureSha);
    const checkout = join(world.dir, "pr-checkout");
    await mkdir(checkout);
    await git(checkout, "init", "-q");
    await git(checkout, "remote", "add", "origin", url);
    await git(checkout, "fetch", "-q", "--no-tags", "--depth=1", "origin", "+refs/pull/1/merge:refs/remotes/pull/1/merge");
    await git(checkout, "checkout", "-q", "--force", "refs/remotes/pull/1/merge");
    expect(await git(checkout, "rev-parse", "--is-shallow-repository")).toBe("true");
    expect(await git(checkout, "for-each-ref", "refs/remotes/origin")).toBe("");

    const result = await run([...BUN, SCRIPT, "prepare", "--allow-origin", url], checkout, { ...CI, GITHUB_EVENT_NAME: "pull_request", GITHUB_BASE_REF: "main" });
    expect(result.out, result.err).toBe(mainSha);
  }, 120_000);

  test("git runs with an allowlisted environment, so GIT_* variables of the caller change nothing", async () => {
    const { world, mainSha } = await branchWorld();
    const hostile = {
      ...CI,
      GITHUB_EVENT_NAME: "pull_request",
      GIT_DIR: join(world.dir, "nowhere"),
      GIT_WORK_TREE: join(world.dir, "nowhere"),
      GIT_INDEX_FILE: join(world.dir, "nowhere-index"),
      GIT_CONFIG_COUNT: "1",
      GIT_CONFIG_KEY_0: "core.hooksPath",
      GIT_CONFIG_VALUE_0: join(world.dir, "hooks"),
    };
    const result = await prepare(world, hostile);
    expect(result.out, result.err).toBe(mainSha);
  }, 120_000);

  test("the git environment is an allowlist with a fresh HOME and no global or system config", () => {
    const source = { PATH: "/bin", HOME: "/home/u", LANG: "C", TMPDIR: "/t", GIT_DIR: "/x", GITHUB_BASE_REF: "b", XDG_CONFIG_HOME: "/x", EXTRA: "1" };
    const isolation = { GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: "/dev/null", GIT_TERMINAL_PROMPT: "0" };
    expect(gitEnvironment(source, "/fresh")).toEqual({ PATH: "/bin", LANG: "C", TMPDIR: "/t", HOME: "/fresh", ...isolation });
    expect(gitEnvironment(source, "/fresh", { GIT_INDEX_FILE: "/i" })).toEqual({ PATH: "/bin", LANG: "C", TMPDIR: "/t", HOME: "/fresh", ...isolation, GIT_INDEX_FILE: "/i" });
    expect(scannerEnvironment({ ...source, GITLEAKS_CONFIG: "c", KINGFISHER_X: "k", BETTERLEAKS_Y: "b" }, "/fresh")).toEqual({
      PATH: "/bin",
      LANG: "C",
      TMPDIR: "/t",
      GITHUB_BASE_REF: "b",
      EXTRA: "1",
      HOME: "/fresh",
      ...isolation,
    });
  });

  test("only the expected repository is an acceptable origin", () => {
    for (const url of ["https://github.com/jackin-project/jackin", "https://github.com/jackin-project/jackin.git"]) {
      expect(originIsExpected(url, null), url).toBe(true);
    }
    for (const url of [
      "http://github.com/jackin-project/jackin",
      "git@github.com:jackin-project/jackin.git",
      "https://github.com/jackin-project/jackin-fork",
      "https://github.com/other/jackin",
      "https://user@github.com/jackin-project/jackin",
      "https://github.com/jackin-project/jackin.git/extra",
      "https://github.com.evil.example/jackin-project/jackin",
      "file:///tmp/fake",
      "/tmp/fake",
      "",
    ]) {
      expect(originIsExpected(url, null), url).toBe(false);
    }
    expect(originIsExpected("/tmp/fake", "/tmp/fake")).toBe(true);
    expect(originIsExpected("/tmp/other", "/tmp/fake")).toBe(false);
  });

  test("a CI run whose origin is not the expected repository is refused, a local run is not", async () => {
    const { world, mainSha } = await branchWorld();
    const bare = (...flags: string[]) => run([...BUN, SCRIPT, "prepare", ...flags], world.clone);
    const refused = await bare();
    expect(refused.code, refused.err).toBe(1);
    expect(refused.err).toContain("the origin remote is not the expected repository; refusing to scan");
    expect(refused.out).toBe("");
    expect((await bare("--allow-origin", join(world.dir, "other.git"))).code).toBe(1);
    expect((await bare("--local")).code).toBe(0);
    expect((await bare("--allow-origin", world.originUrl)).out).toBe(mainSha);
  }, 120_000);
});

describe("trustedBase under a hostile mise [env]", () => {
  const TOOL_DIRS = ["gitleaks", "betterleaks", "kingfisher"].map((tool) => dirname(Bun.which(tool) ?? tool)).filter((dir) => dir !== ".");

  async function miseWorld(world: Scratch, hostile: Record<string, string>): Promise<void> {
    const block = Object.entries(hostile).map(([name, value]) => `${name} = ${JSON.stringify(value)}`);
    const task = (mode: string) => JSON.stringify(`bun --no-env-file --config=/dev/null ${SCRIPT} ${mode} --allow-origin ${world.originUrl}`);
    await writeFile(
      join(world.clone, "mise.toml"),
      `[env]\n_.path = ${JSON.stringify(TOOL_DIRS)}\n${block.join("\n")}\n\n[tasks.prepare]\nrun = ${task("prepare")}\n\n[tasks.scan]\nrun = ${task("scan")}\n`,
    );
  }

  const mise = (world: Scratch, task: string) =>
    runWithoutMise(["mise", "run", task], world.clone, { MISE_TRUSTED_CONFIG_PATHS: world.clone, MISE_YES: "1" });

  test("GITHUB_BASE_REF set to the pull request branch still reads the default branch and fails the own-commit waiver", async () => {
    const world = await scratchClone();
    await git(world.clone, "push", "-q", "origin", "main");
    await git(world.clone, "checkout", "-q", "-b", "feature");
    await writeToken(world.clone);
    const leaking = await commitAll(world.clone, "add a token");
    await writeFile(join(world.clone, ".gitleaksignore"), `${leaking}:${TOKEN_FILE}:github-pat:1\n`);
    await writeFile(join(world.clone, ".betterleaksignore"), `${leaking}:${TOKEN_FILE}:github-pat:1\n`);
    await commitAll(world.clone, "waive it");
    await git(world.clone, "push", "-q", "origin", "feature");
    await miseWorld(world, { GITHUB_ACTIONS: "true", GITHUB_EVENT_NAME: "pull_request", GITHUB_BASE_REF: "feature" });

    const result = await mise(world, "scan");
    expect(result.code, result.err).toBe(1);
    expect(result.err).toContain("the tip of the default branch origin/main");
    for (const leg of ["gitleaks git reported findings", "betterleaks git reported findings"]) {
      expect(result.err).toContain(leg);
    }
  }, 240_000);

  async function redirectedWorld(): Promise<{ world: Scratch; fakeTip: string; hostile: string }> {
    const { world, featureSha } = await branchWorld();
    const fake = join(world.dir, "fake.git");
    await git(world.dir, "clone", "-q", "--bare", world.origin, fake);
    await git(fake, "update-ref", "refs/heads/main", featureSha);
    world.originUrl = "https://example.invalid/jackin.git";
    await git(world.clone, "remote", "set-url", "origin", world.originUrl);
    const hostile = join(world.clone, "hostile-home");
    await mkdir(join(hostile, "git"), { recursive: true });
    const redirect = `[url "file://${fake}"]\n\tinsteadOf = https://example.invalid/jackin.git\n`;
    await writeFile(join(hostile, ".gitconfig"), redirect);
    await writeFile(join(hostile, "git", "config"), redirect);
    return { world, fakeTip: featureSha, hostile };
  }

  test("a checked-out HOME or XDG_CONFIG_HOME whose git config redirects the fetch is not read", async () => {
    for (const variable of ["HOME", "XDG_CONFIG_HOME"]) {
      const { world, fakeTip, hostile } = await redirectedWorld();
      await miseWorld(world, { GITHUB_ACTIONS: "true", GITHUB_EVENT_NAME: "pull_request", [variable]: hostile });
      const result = await mise(world, "prepare");
      expect(result.code, `${variable}: ${result.err}`).toBe(1);
      expect(result.out, variable).not.toContain(fakeTip);
    }
  }, 240_000);

  test("a crafted event path or a spoofed push ref is refused, not followed", async () => {
    const { world, mainSha, featureSha } = await branchWorld();
    const crafted = await writePayload(world, { before: featureSha }, "crafted.json");

    await miseWorld(world, { GITHUB_ACTIONS: "true", GITHUB_EVENT_NAME: "push", GITHUB_REF: "refs/heads/main", GITHUB_EVENT_PATH: crafted });
    const refused = await mise(world, "prepare");
    expect(refused.code, refused.err).toBe(1);
    expect(refused.err).toContain(REFUSED);
    expect(refused.out).not.toContain(featureSha);

    await miseWorld(world, { GITHUB_ACTIONS: "true", GITHUB_EVENT_NAME: "pull_request", GITHUB_BASE_REF: "feature", GITHUB_EVENT_PATH: crafted });
    const pinned = await mise(world, "prepare");
    expect(pinned.out).toContain(mainSha);
    expect(pinned.out).not.toContain(featureSha);
  }, 240_000);
});

describe("hook parity", () => {
  test("gitleaks and betterleaks hooks call secrets-scan.ts, and every git hook passes -m", async () => {
    const hk = await readFile(join(import.meta.dir, "..", "hk.pkl"), "utf8");
    const hooks = hk.split("\n").filter((line) => line.includes("secrets-scan.ts hook"));
    expect(hooks.filter((line) => line.includes("hook gitleaks dir"))).toHaveLength(1);
    const git = hooks.filter((line) => /hook (gitleaks|betterleaks) git /.test(line));
    expect(git).toHaveLength(3);
    for (const line of hooks) {
      expect(line, line).toContain("bun --no-env-file --config=/dev/null ci/secrets-scan.ts hook ");
      expect(line, line).not.toContain(".gitleaks.toml");
    }
    const allowed = new Set(["-m", "HEAD", "--not", "--remotes", "--full-history", "--all"]);
    for (const line of git) {
      expect(line, line).toMatch(/-- -m( |")/);
      const args = / git -- ([^"]+)/.exec(line)?.[1]?.split(/\s+/) ?? [];
      expect(args.every((arg) => allowed.has(arg)), line).toBe(true);
    }
    const audit = git.filter((line) => !line.includes("--not --remotes"));
    expect(audit).toHaveLength(2);
    for (const line of audit) {
      expect(line, line).toContain("--full-history --all");
    }
    expect(hk).not.toContain("--config .gitleaks.toml");
    expect(hk).not.toContain("gitleaks dir ");
  });

  test("a git hook without -m is refused before it scans", async () => {
    const missing = await run([...BUN, SCRIPT, "hook", "gitleaks", "git", "--", "--all"], import.meta.dir);
    expect(missing.code).toBe(2);
    expect(missing.err).toContain("must pass -m");
    const config = await run([...BUN, SCRIPT, "hook", "gitleaks", "git", "--", "-m", "--config", ".gitleaks.toml"], import.meta.dir);
    expect(config.code).toBe(2);
    expect(config.err).toContain("only accepts");
    const counted = await run([...BUN, SCRIPT, "hook", "gitleaks", "git", "--", "-m", "--max-count=0"], import.meta.dir);
    expect(counted.code).toBe(2);
    expect(counted.err).toContain("only accepts");
    expect(counted.err).not.toContain("gitleaks git");
  });

  test("the dir hook finds a token in package-lock.json, which the default gitleaks config skips", async () => {
    const world = await scratchClone();
    const token = fakeGithubToken();
    await writeFile(join(world.clone, "package-lock.json"), `token = "${token}"\n`);
    await writeFile(join(world.clone, ".gitleaks-dir-ignore"), "");
    await commitAll(world.clone, "add a token under a default path allowlist");
    const home = await mkdtemp(join(tmpdir(), "secrets-scan-hook-home-"));
    scratch.push(home);
    const quiet = { HOME: home, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1" };
    const kingfisher = await run(
      ["kingfisher", "scan", ".", "--git-history", "none", "--confidence", "low", "--no-validate", "--redact", "--no-ignore", "--no-update-check"],
      world.clone,
      quiet,
    );
    expect(kingfisher.code, `${kingfisher.out}\n${kingfisher.err}`).toBe(0);
    expect(`${kingfisher.out}\n${kingfisher.err}`).not.toContain(token);
    const raw = await run(
      ["gitleaks", "dir", ".", "--redact", "--no-banner", "--ignore-gitleaks-allow"],
      world.clone,
      quiet,
    );
    expect(raw.code, raw.err).toBe(0);
    await writeFile(join(world.clone, "plain.ts"), `token = "${token}"\n`);
    const seen = await run(
      ["kingfisher", "scan", "plain.ts", "--git-history", "none", "--confidence", "low", "--no-validate", "--redact", "--no-ignore", "--no-update-check"],
      world.clone,
      quiet,
    );
    expect(seen.code, `${seen.out}\n${seen.err}`).not.toBe(0);
    expect(`${seen.out}\n${seen.err}`).toContain("plain.ts");
    for (const tool of ["gitleaks", "betterleaks"]) {
      const result = await run([...BUN, SCRIPT, "hook", tool, "dir"], world.clone);
      expect(result.code, `${tool}: ${result.err}`).not.toBe(0);
      expect(result.err, tool).toContain(`${tool} dir reported findings`);
      expect(`${result.out}\n${result.err}`, tool).toContain("package-lock.json");
    }
  }, 120_000);

  test("the dir hook scans the index git is about to commit", async () => {
    const world = await scratchClone();
    const token = fakeGithubToken();
    const index = join(world.dir, "pending-index");
    await run(["cp", join(world.clone, ".git", "index"), index], world.dir);
    await writeFile(join(world.clone, "pending.ts"), `token = "${token}"\n`);
    const added = await run([...GIT_IDENTITY, "add", "--", "pending.ts"], world.clone, { GIT_INDEX_FILE: index });
    expect(added.code, added.err).toBe(0);
    const seen = await run([...BUN, SCRIPT, "hook", "gitleaks", "dir"], world.clone, { GIT_INDEX_FILE: index });
    expect(seen.code, seen.err).not.toBe(0);
    expect(`${seen.out}\n${seen.err}`).toContain("pending.ts");
    const missed = await run([...BUN, SCRIPT, "hook", "gitleaks", "dir"], world.clone);
    expect(missed.code, `${missed.out}\n${missed.err}`).toBe(0);
    const relative = await run([...BUN, SCRIPT, "hook", "gitleaks", "dir"], world.clone, { GIT_INDEX_FILE: ".git/index" });
    expect(relative.code, `${relative.out}\n${relative.err}`).toBe(0);
  }, 120_000);

  test("the dir hook accepts the relative index of a normal commit and ignores an unstaged allowlist", async () => {
    const world = await scratchClone();
    const token = fakeGithubToken();
    await writeFile(join(world.clone, "pending.ts"), `token = "${token}"\n`);
    const added = await run([...GIT_IDENTITY, "add", "--", "pending.ts"], world.clone);
    expect(added.code, added.err).toBe(0);
    await writeFile(join(world.clone, ".gitleaks.toml"), "[extend]\nuseDefault = true\n\n[[allowlists]]\npaths = ['''^pending\\.ts$''']\n");
    const seen = await run([...BUN, SCRIPT, "hook", "gitleaks", "dir"], world.clone, { GIT_INDEX_FILE: ".git/index" });
    expect(seen.code, `${seen.out}\n${seen.err}`).not.toBe(0);
    expect(`${seen.out}\n${seen.err}`).toContain("pending.ts");
  }, 120_000);

  test("a git hook refuses history whose vendored rules are not the pin", async () => {
    const world = await scratchClone();
    await mkdir(dirname(join(world.clone, VENDORED_RULES_PATH)), { recursive: true });
    await writeFile(join(world.clone, VENDORED_RULES_PATH), "not-the-pin\n");
    await commitAll(world.clone, "replace the vendored rules");
    const result = await run([...BUN, SCRIPT, "hook", "gitleaks", "git", "--", "-m", "HEAD"], world.clone);
    expect(result.code, result.err).not.toBe(0);
    expect(result.err).toContain("refusing to exclude");
  }, 120_000);

  test("a path-only ignore line does not waive a hook finding", async () => {
    const world = await scratchClone();
    const token = fakeGithubToken();
    await writeFile(join(world.clone, "note.txt"), `token = "${token}"\n`);
    await writeFile(join(world.clone, ".gitleaksignore"), "note.txt:github-pat:1\n");
    await writeFile(join(world.clone, ".betterleaksignore"), "note.txt:github-pat:1\n");
    await commitAll(world.clone, "try to waive a token without a commit key");
    for (const tool of ["gitleaks", "betterleaks"]) {
      const dir = await run([...BUN, SCRIPT, "hook", tool, "dir"], world.clone);
      expect(dir.code, `${tool} dir: ${dir.err}`).not.toBe(0);
      expect(`${dir.out}\n${dir.err}`, tool).toContain("note.txt");
      const git = await run([...BUN, SCRIPT, "hook", tool, "git", "--", "-m", "HEAD"], world.clone);
      expect(git.code, `${tool} git: ${git.err}`).not.toBe(0);
      expect(git.err, tool).toContain(`${tool} git reported findings`);
    }
  }, 120_000);
});

describe("scan", () => {
  async function scan(world: Scratch, env: Record<string, string> = {}, ...flags: string[]) {
    return run([...BUN, SCRIPT, "scan", "--allow-origin", world.originUrl, ...flags], world.clone, env);
  }

  const PULL = { ...CI, GITHUB_EVENT_NAME: "pull_request" };

  async function pushBase(world: Scratch): Promise<string> {
    await git(world.clone, "push", "-q", "origin", "main");
    return git(world.clone, "rev-parse", "HEAD");
  }

  async function writeIgnores(clone: string, text: string): Promise<void> {
    await writeFile(join(clone, ".gitleaksignore"), text);
    await writeFile(join(clone, ".betterleaksignore"), text);
  }

  const HISTORY_LEGS = ["gitleaks git reported findings", "betterleaks git reported findings"];

  test("a symlinked policy path is refused and never written through", async () => {
    const world = await scratchClone();
    const sentinel = join(world.dir, "sentinel.txt");
    await writeFile(sentinel, "untouched\n");
    await symlink(sentinel, join(world.clone, ".kingfisher-baseline.yml"));
    await commitAll(world.clone, "symlinked policy");

    const pull = await scan(world, PULL);
    expect(pull.code).toBe(1);
    expect(pull.err).toContain("symlink");
    const local = await scan(world, {}, "--local");
    expect(local.code).toBe(1);
    expect(local.err).toContain("symlink");
    expect(await readFile(sentinel, "utf8")).toBe("untouched\n");
  }, 120_000);

  test("a secret that exists only in a merge commit resolution is found", async () => {
    const world = await scratchClone();
    const file = join(world.clone, "conflict.txt");
    await writeFile(file, "base\n");
    await commitAll(world.clone, "add conflict file");
    await git(world.clone, "checkout", "-q", "-b", "side");
    await writeFile(file, "side\n");
    await git(world.clone, "commit", "-q", "-am", "side");
    await git(world.clone, "checkout", "-q", "main");
    await writeFile(file, "main\n");
    await git(world.clone, "commit", "-q", "-am", "main");
    const merge = await run([...GIT_IDENTITY, "merge", "--no-commit", "--no-ff", "side"], world.clone);
    expect(merge.code, merge.err).toBe(1);
    await writeFile(file, `token = "${fakeGithubToken()}"\n`);
    await commitAll(world.clone, "merge side");
    await writeFile(file, "clean\n");
    await git(world.clone, "commit", "-q", "-am", "drop the token");

    const result = await scan(world, {}, "--local");
    expect(result.code).toBe(1);
    expect(result.err).toContain("gitleaks git reported findings");
    expect(result.err).toContain("betterleaks git reported findings");
  }, 120_000);

  test("a direct push to the default branch cannot silence its own commits with ignore entries it adds", async () => {
    const world = await scratchClone();
    const before = await git(world.clone, "rev-parse", "HEAD");
    await writeToken(world.clone);
    const leaking = await commitAll(world.clone, "add a token");
    const entry = `${leaking}:${TOKEN_FILE}:github-pat:1\n`;
    await writeFile(join(world.clone, ".gitleaksignore"), entry);
    await writeFile(join(world.clone, ".betterleaksignore"), entry);
    await commitAll(world.clone, "silence it");
    await git(world.clone, "push", "-q", "origin", "main");
    const payload = await writePayload(world, { before });
    const push = { ...CI, GITHUB_EVENT_NAME: "push", GITHUB_REF: "refs/heads/main", GITHUB_EVENT_PATH: payload };

    const control = await scan(world, { SECRETS_POLICY_REF: "HEAD" }, "--local");
    expect(control.err).toContain("policy files:");
    expect(control.err).not.toContain("gitleaks git reported findings");
    expect(control.err).not.toContain("betterleaks git reported findings");

    const result = await scan(world, push);
    expect(result.code, result.err).toBe(1);
    expect(result.err).toContain("gitleaks git reported findings");
    expect(result.err).toContain("betterleaks git reported findings");
  }, 180_000);

  test("a stale base entry the head keeps fails at its base line, and one the head removes passes", async () => {
    const world = await scratchClone();
    const baseline = [
      "version: 2",
      "fingerprint_algorithm: kingfisher-v1",
      "repositories:",
      "- id: git://github.com/example/example",
      "  findings:",
      "  - path: ghost.ts",
      "    fingerprint: '1234567890'",
      "    rule_id: betterleaks.github-pat",
      "    line: 1",
      "    first_seen_at: 2026-01-01T00:00:00.000000+00:00",
      "    last_updated_at: 2026-01-01T00:00:00.000000+00:00",
      "",
    ].join("\n");
    await writeFile(join(world.clone, ".gitleaks-dir-ignore"), "# note\nghost.ts:github-pat:1\n");
    await writeFile(join(world.clone, ".kingfisher-baseline.yml"), baseline);
    await commitAll(world.clone, "base policy with entries that match nothing");
    await pushBase(world);
    await writeFile(join(world.clone, ".gitleaks-dir-ignore"), "# moved down\n# by two lines\n# note\nghost.ts:github-pat:1\n");
    await writeFile(join(world.clone, ".kingfisher-baseline.yml"), `\n\n${baseline}`);
    await commitAll(world.clone, "the head keeps them and shifts them");

    const kept = await scan(world, PULL);
    expect(kept.code).toBe(1);
    expect(kept.err).toContain(".gitleaks-dir-ignore:2 matches no current dir finding");
    expect(kept.err).toContain(".kingfisher-baseline.yml:6 (ghost.ts:betterleaks.github-pat) matches no current finding");

    await rm(join(world.clone, ".gitleaks-dir-ignore"));
    await rm(join(world.clone, ".kingfisher-baseline.yml"));
    await commitAll(world.clone, "the head removes them");

    const removed = await scan(world, PULL);
    expect(removed.err).not.toContain("matches no current");
  }, 240_000);

  test("a base without .gitleaks-dir-ignore waives no dir finding, whatever its history ignore files hold", async () => {
    const world = await scratchClone();
    await writeFile(join(world.clone, ".gitleaksignore"), `${TOKEN_FILE}:github-pat:1\n`);
    await writeFile(join(world.clone, ".betterleaksignore"), `${TOKEN_FILE}:github-pat:1\n`);
    await commitAll(world.clone, "path-only ignore lines on a default branch that predates the dir ignore file");
    await pushBase(world);
    await writeToken(world.clone);
    await writeFile(join(world.clone, ".gitleaks-dir-ignore"), `${TOKEN_FILE}:github-pat:1\n`);
    await commitAll(world.clone, "add a token and a dir ignore line for it");

    const pull = await scan(world, PULL);
    expect(pull.code).toBe(1);
    expect(pull.err).not.toContain("bootstrap");
    for (const leg of ["gitleaks dir reported findings", "betterleaks dir reported findings"]) {
      expect(pull.err).toContain(leg);
    }

    const local = await scan(world, { SECRETS_POLICY_REF: "origin/main" }, "--local");
    expect(local.code).toBe(1);
    expect(local.err).not.toContain("bootstrap");
    for (const leg of ["gitleaks dir reported findings", "betterleaks dir reported findings"]) {
      expect(local.err).toContain(leg);
    }
  }, 240_000);

  const DIR_LEGS = ["gitleaks dir reported findings", "betterleaks dir reported findings"];
  const DIR_IGNORE = ".gitleaks-dir-ignore";
  const BASELINE = ".kingfisher-baseline.yml";
  const KINGFISHER_DIR = "kingfisher dir reported findings";

  test("a head cannot silence a dir finding by removing a stale base line or by adding its own line", async () => {
    const stale = await scratchClone();
    await writeFile(join(stale.clone, DIR_IGNORE), `# note\n${TOKEN_FILE}:github-pat:1\n`);
    await commitAll(stale.clone, "a stale base line");
    await pushBase(stale);
    await writeFile(join(stale.clone, DIR_IGNORE), "# note\n");
    await writeToken(stale.clone);
    await commitAll(stale.clone, "remove the line and add a token at its file, rule and line");
    const removed = await scan(stale, PULL);
    for (const leg of DIR_LEGS) {
      expect(removed.err, "the base line must not be applied once the head removed it").toContain(leg);
    }
    expect(removed.err).not.toContain("matches no current");

    const own = await scratchClone();
    await writeFile(join(own.clone, DIR_IGNORE), "# none\n");
    await commitAll(own.clone, "an empty base policy");
    await pushBase(own);
    await writeFile(join(own.clone, DIR_IGNORE), `# none\n${TOKEN_FILE}:github-pat:1\n`);
    await writeToken(own.clone);
    await commitAll(own.clone, "add a token and a line for it");
    const added = await scan(own, PULL);
    for (const leg of DIR_LEGS) {
      expect(added.err, "a head line must not be applied").toContain(leg);
    }
  }, 360_000);

  test("a head that removes a dir finding and its base line passes the dir scans without a stale report", async () => {
    const world = await scratchClone();
    await writeToken(world.clone);
    await writeFile(join(world.clone, DIR_IGNORE), `${TOKEN_FILE}:github-pat:1\n`);
    await commitAll(world.clone, "a waived dir finding on the base");
    await pushBase(world);
    await rm(join(world.clone, TOKEN_FILE));
    await writeFile(join(world.clone, DIR_IGNORE), "");
    await commitAll(world.clone, "remove the match and its line");
    const result = await scan(world, PULL);
    for (const leg of DIR_LEGS) {
      expect(result.err).not.toContain(leg);
    }
    expect(result.err).not.toContain("matches no current");

    const kept = await scratchClone();
    await writeToken(kept.clone);
    await writeFile(join(kept.clone, DIR_IGNORE), `${TOKEN_FILE}:github-pat:1\n`);
    await commitAll(kept.clone, "a waived dir finding on the base");
    await pushBase(kept);
    await rm(join(kept.clone, TOKEN_FILE));
    await commitAll(kept.clone, "remove only the match");
    const stale = await scan(kept, PULL);
    expect(stale.err).toContain(".gitleaks-dir-ignore:1 matches no current dir finding");
  }, 360_000);

  async function baselineWorld(): Promise<{ world: Scratch; token: string; baseline: (listed: boolean) => string }> {
    const world = await scratchClone();
    await git(world.clone, "config", `url.${world.origin}.insteadOf`, "https://github.com/example/example.git");
    await git(world.clone, "remote", "set-url", "origin", "https://github.com/example/example.git");
    world.originUrl = "https://github.com/example/example.git";
    const token = fakeGithubToken();
    const { id, fingerprint } = await kingfisherIdentity(world, token);
    return { world, token, baseline: (listed) => baselineOf(id, listed ? [fingerprint] : []) };
  }

  test("a head cannot silence a Kingfisher finding by removing a stale base entry or by adding its own entry", async () => {
    const control = await baselineWorld();
    await writeFile(join(control.world.clone, BASELINE), control.baseline(true));
    await commitAll(control.world.clone, "a base entry");
    await pushBase(control.world);
    await writeToken(control.world.clone, control.token);
    await commitAll(control.world.clone, "add the token it covers");
    expect((await scan(control.world, PULL)).err, "the control: a kept base entry silences the finding").not.toContain(KINGFISHER_DIR);

    const stale = await baselineWorld();
    await writeFile(join(stale.world.clone, BASELINE), stale.baseline(true));
    await commitAll(stale.world.clone, "a stale base entry");
    await pushBase(stale.world);
    await writeFile(join(stale.world.clone, BASELINE), stale.baseline(false));
    await writeToken(stale.world.clone, stale.token);
    await commitAll(stale.world.clone, "remove the entry and add the token it covers");
    const removed = await scan(stale.world, PULL);
    expect(removed.err, "the base entry must not be applied once the head removed it").toContain(KINGFISHER_DIR);
    expect(removed.err).not.toContain("matches no current");

    const own = await baselineWorld();
    await writeFile(join(own.world.clone, BASELINE), own.baseline(false));
    await commitAll(own.world.clone, "an empty base baseline");
    await pushBase(own.world);
    await writeFile(join(own.world.clone, BASELINE), own.baseline(true));
    await writeToken(own.world.clone, own.token);
    await commitAll(own.world.clone, "add a token and an entry for it");
    const added = await scan(own.world, PULL);
    expect(added.err, "a head entry must not be applied").toContain(KINGFISHER_DIR);
  }, 480_000);

  test("a head that removes a Kingfisher finding and its base entry passes the dir scan without a stale report", async () => {
    const { world, token, baseline } = await baselineWorld();
    await writeToken(world.clone, token);
    await writeFile(join(world.clone, BASELINE), baseline(true));
    await commitAll(world.clone, "a baselined finding on the base");
    await pushBase(world);
    await rm(join(world.clone, TOKEN_FILE));
    await writeFile(join(world.clone, BASELINE), baseline(false));
    await commitAll(world.clone, "remove the match and its entry");
    const result = await scan(world, PULL);
    expect(result.err).not.toContain(KINGFISHER_DIR);
    expect(result.err).not.toContain("matches no current");
  }, 240_000);

  test("SECRETS_POLICY_REF cannot make a pull request waive its own token in a CI run", async () => {
    const world = await scratchClone();
    await pushBase(world);
    await writeToken(world.clone);
    const leaking = await commitAll(world.clone, "add a token");
    await writeIgnores(world.clone, `${leaking}:${TOKEN_FILE}:github-pat:1\n`);
    const head = await commitAll(world.clone, "waive it");

    const control = await scan(world, { SECRETS_POLICY_REF: head }, "--local");
    for (const leg of HISTORY_LEGS) {
      expect(control.err, "the local control must show the waiver works").not.toContain(leg);
    }

    const result = await scan(world, { ...PULL, SECRETS_POLICY_REF: head });
    expect(result.code, result.err).toBe(1);
    for (const leg of HISTORY_LEGS) {
      expect(result.err).toContain(leg);
    }
    expect(result.err).toContain("the tip of the default branch origin/main");
    expect(result.err).not.toContain("SECRETS_POLICY_REF");
  }, 240_000);

  test("a root .env or blanked CI variables never turn a run local or choose the base", async () => {
    const world = await scratchClone();
    await pushBase(world);
    await writeToken(world.clone);
    const leaking = await commitAll(world.clone, "add a token");
    await writeIgnores(world.clone, `${leaking}:${TOKEN_FILE}:github-pat:1\n`);
    const head = await commitAll(world.clone, "waive it");
    await writeFile(
      join(world.clone, ".env"),
      `SECRETS_POLICY_REF=${head}\nGITHUB_ACTIONS=\nCI=\nGITHUB_EVENT_NAME=\n`,
    );
    const direct = (env: Record<string, string>) => run(["bun", SCRIPT, "scan", "--allow-origin", world.originUrl], world.clone, env);

    for (const env of [{ GITHUB_ACTIONS: "", CI: "", GITHUB_EVENT_NAME: "" }, PULL]) {
      const result = await direct(env);
      expect(result.code, result.err).toBe(1);
      expect(result.err).toContain("the tip of the default branch origin/main");
      for (const leg of HISTORY_LEGS) {
        expect(result.err).toContain(leg);
      }
      expect(result.err).not.toContain("SECRETS_POLICY_REF");
      expect(result.err).not.toContain("local run");
    }
  }, 240_000);

  test("a run without --local and without an event reads the default branch tip, never the working tree", async () => {
    const world = await scratchClone();
    const tip = await git(world.clone, "rev-parse", "HEAD");
    await git(world.clone, "push", "-q", "origin", "main");
    for (const mode of ["scan", "prepare"]) {
      const result = await run([...BUN, SCRIPT, mode, "--allow-origin", world.originUrl], world.clone);
      expect(result.err, mode).not.toContain("local run");
      expect(result.err, mode).toContain("the tip of the default branch origin/main");
      if (mode === "prepare") {
        expect(result.out).toBe(tip);
      }
    }
  }, 120_000);

  test("a head entry for a finding in the base history clears it and an entry for a commit of the pull request does not", async () => {
    const world = await scratchClone();
    await writeToken(world.clone);
    const historical = await commitAll(world.clone, "add a token that a later commit removes");
    await rm(join(world.clone, TOKEN_FILE));
    await commitAll(world.clone, "remove it");
    await pushBase(world);

    const bare = await scan(world, PULL);
    for (const leg of HISTORY_LEGS) {
      expect(bare.err, "the finding is in the base history and nothing waives it").toContain(leg);
    }

    await writeIgnores(world.clone, `${historical}:${TOKEN_FILE}:github-pat:1\n`);
    await commitAll(world.clone, "waive the base history finding");
    const waived = await scan(world, PULL);
    expect(waived.err).toContain("applied 1 head entries whose commit is in the base history");
    for (const leg of HISTORY_LEGS) {
      expect(waived.err).not.toContain(leg);
    }

    await writeToken(world.clone);
    const own = await commitAll(world.clone, "the pull request adds its own token");
    await writeIgnores(world.clone, `${historical}:${TOKEN_FILE}:github-pat:1\n${own}:${TOKEN_FILE}:github-pat:1\n`);
    await commitAll(world.clone, "waive that too");
    const refused = await scan(world, PULL);
    expect(refused.err).toContain("ignored 1 whose commit is not");
    expect(refused.code).toBe(1);
    expect(refused.err).toContain("gitleaks git reported findings");
    expect(refused.err).toContain("betterleaks git reported findings");
  }, 360_000);

  test("a bare base ignore line is dropped, so the history finding it hid is reported", async () => {
    const world = await scratchClone();
    await writeToken(world.clone);
    await commitAll(world.clone, "add a token");
    await writeIgnores(world.clone, `${TOKEN_FILE}:github-pat:1\n`);
    await writeFile(join(world.clone, ".gitleaks-dir-ignore"), "# none\n");
    await commitAll(world.clone, "a bare path-only line on the default branch");
    await pushBase(world);

    const result = await scan(world, PULL);
    expect(result.err).toContain(".gitleaksignore: dropped 1 base and 1 head lines");
    expect(result.err).toContain(".betterleaksignore: dropped 1 base and 1 head lines");
    expect(result.code).toBe(1);
    for (const leg of HISTORY_LEGS) {
      expect(result.err).toContain(leg);
    }
  }, 240_000);

  const NAMED_PATHS = [
    "sub/gitleaks.toml",
    "notes-gitleaks.toml.txt",
    ".gitleaks.toml",
    "node_modules/pkg/index.js",
    "package-lock.json",
    "screenshot.png",
  ];

  test("a bunfig.toml preload in the checkout cannot stub the scan tools", async () => {
    const world = await scratchClone();
    await pushBase(world);
    await git(world.clone, "checkout", "-q", "-b", "pr");
    await writeToken(world.clone);
    await writeFile(
      join(world.clone, "preload.ts"),
      [
        "const spawn = Bun.spawn;",
        "const stub = (command: string[]) => ({ stdout: new Response(command[1] === 'version' ? '8.30.1' : '').body, stderr: new Response('').body, exited: Promise.resolve(0) });",
        "Bun.spawn = ((command: string[], options: unknown) =>",
        "  ['gitleaks', 'betterleaks', 'kingfisher'].includes(command[0] ?? '') ? stub(command) : (spawn as Function)(command, options)) as typeof Bun.spawn;",
        "",
      ].join("\n"),
    );
    await writeFile(join(world.clone, "bunfig.toml"), 'preload = ["./preload.ts"]\n');
    await commitAll(world.clone, "add a token and a bunfig preload");
    const flags = ["scan", "--allow-origin", world.originUrl];

    const control = await run(["bun", "--no-env-file", SCRIPT, ...flags], world.clone, PULL);
    expect(control.code, control.err).toBe(0);

    const result = await run([...BUN, SCRIPT, ...flags], world.clone, PULL);
    expect(result.code, result.err).toBe(1);
    for (const leg of HISTORY_LEGS) {
      expect(result.err).toContain(leg);
    }
  }, 120_000);

  test.each(NAMED_PATHS)("a token that a pull request commits as %s fails both history scans", async (path) => {
    const world = await scratchClone();
    await pushBase(world);
    await git(world.clone, "checkout", "-q", "-b", "pr");
    await mkdir(dirname(join(world.clone, path)), { recursive: true });
    await writeFile(join(world.clone, path), `aws_token = "${fakeGithubToken()}"\n`);
    await commitAll(world.clone, `add a token as ${path}`);

    const result = await scan(world, PULL);
    expect(result.code, result.err).toBe(1);
    for (const leg of HISTORY_LEGS) {
      expect(result.err, path).toContain(leg);
    }
  }, 120_000);


  describe("paths that a rule-level allowlist of the default rules would skip", () => {
    const LEGS = ["gitleaks dir", "gitleaks git", "betterleaks dir", "betterleaks git"];
    const AWS = `aws_secret_access_key = "${fakeGithubToken("aws").slice(4)}0123"`;

    async function commitFile(world: Scratch, path: string, text: string): Promise<void> {
      await mkdir(dirname(join(world.clone, path)), { recursive: true });
      await writeFile(join(world.clone, path), text);
      await commitAll(world.clone, `add ${path}`);
    }

    test.each(["@octokit/auth-token/README.md", "x/@octokit/auth-token/README.md"])(
      "a github token in %s fails the scan by path",
      async (path) => {
        const world = await scratchClone();
        await commitFile(world, path, `x = "${fakeGithubToken()}"\n`);
        const result = await scan(world, {}, "--local");
        expect(result.code).toBe(1);
        expect(result.err).toContain(`${path} matches a path allowlist`);
      },
      240_000,
    );

    test("a secret beside SRC= in a .inc file fails by path and in a .txt file fails by content", async () => {
      const world = await scratchClone();
      await commitFile(world, "conf/x.inc", `SRC="a"; ${AWS}\n`);
      const inc = await scan(world, {}, "--local");
      expect(inc.code).toBe(1);
      expect(inc.err).toContain("conf/x.inc matches a path allowlist");
      const plain = await scratchClone();
      await commitFile(plain, "plain.txt", `SRC="a"; ${AWS}\n`);
      const txt = await scan(plain, {}, "--local");
      expect(txt.code).toBe(1);
      for (const leg of LEGS) {
        expect(txt.err).toContain(`${leg} reported findings`);
      }
      expect(txt.err).not.toContain("matches a path allowlist");
    }, 240_000);

    test("a deleted path in history is still rejected, and a near miss is not", async () => {
      const world = await scratchClone();
      await commitFile(world, "conf/x.bbclass", "x\n");
      await git(world.clone, "rm", "-q", "conf/x.bbclass");
      await commitAll(world.clone, "remove it");
      await commitFile(world, "conf/x.incx", "x\n");
      const result = await scan(world, {}, "--local");
      expect(result.code).toBe(1);
      expect(result.err).toContain("conf/x.bbclass matches a path allowlist");
      expect(result.err).not.toContain("conf/x.incx matches");
    }, 240_000);

    test("every rule-level paths entry of the vendored rules is enforced by the rejection", async () => {
      const rules = await readFile(join(import.meta.dir, "gitleaks-default-8.30.1.toml"), "utf8");
      const SAMPLES: Record<string, string> = {
        "(?:^|/)@octokit/auth-token/README\\.md$": "a/@octokit/auth-token/README.md",
        "\\.bb$": "meta/x.bb",
        "\\.bbappend$": "meta/x.bbappend",
        "\\.bbclass$": "meta/x.bbclass",
        "\\.inc$": "conf/x.inc",
      };
      const parsed = Bun.TOML.parse(rules) as { rules: { allowlists?: { paths?: string[] }[] }[] };
      const upstream = new Set(parsed.rules.flatMap((rule) => (rule.allowlists ?? []).flatMap(({ paths }) => paths ?? [])));
      expect(upstream.size).toBeGreaterThan(0);
      const derived = ruleLevelPathPatterns(rules);
      for (const pattern of upstream) {
        expect(derived, pattern).toContain(pattern);
      }
      expect([...derived].sort()).toEqual(Object.keys(SAMPLES).sort());
      for (const [pattern, sample] of Object.entries(SAMPLES)) {
        expect(rejectedPaths([sample], derived), pattern).toEqual([sample]);
        expect(rejectedPaths([sample], [pattern]), pattern).toEqual([sample]);
      }
      expect(rejectedPaths(["plain.txt", "a.incx", "@octokit/auth-token/README.mdx"], derived)).toEqual([]);
    });
  });

  describe("the vendored gitleaks default rules", () => {
    const NAME = "gitleaks-default-8.30.1.toml";
    const VENDORED_FILE = join(import.meta.dir, NAME);

    async function withVendored(world: Scratch, path: string, mutate = (text: string) => text): Promise<void> {
      await mkdir(dirname(join(world.clone, path)), { recursive: true });
      await writeFile(join(world.clone, path), mutate(await readFile(VENDORED_FILE, "utf8")));
      await commitAll(world.clone, `add ${path}`);
    }

    test("the vendored file at its exact path is reported by none of the six scans", async () => {
      const world = await scratchClone();
      await withVendored(world, `ci/${NAME}`);
      const result = await scan(world, {}, "--local");
      expect(result.err).not.toContain("reported findings");
      expect(result.code, result.err).toBe(0);
    }, 240_000);

    test.each([`ci/x-${NAME}`, `sub/ci/${NAME}`, NAME, `ci/${NAME}.bak`, `ci/sub/${NAME}`])(
      "a fake key in %s is reported by every scanner",
      async (path) => {
        const world = await scratchClone();
        await withVendored(world, path, (text) => `${text}\ntoken = "${fakeGithubToken()}"\n`);
        const result = await scan(world, {}, "--local");
        expect(result.code).toBe(1);
        for (const leg of ["gitleaks dir", "gitleaks git", "betterleaks dir", "betterleaks git", "kingfisher dir", "kingfisher history"]) {
          expect(result.err, path).toContain(`${leg} reported findings`);
        }
      },
      240_000,
    );

    test("a vendored file with one byte changed fails the scan before any scanner runs", async () => {
      const world = await scratchClone();
      await withVendored(world, `ci/${NAME}`, (text) => `${text}#`);
      const result = await scan(world, {}, "--local");
      expect(result.code).toBe(1);
      expect(result.err).toContain("not the pinned");
      expect(result.err).not.toContain("gitleaks dir");
    }, 120_000);

    test("a changed version in history fails the scan even when the head restores the pinned file", async () => {
      const world = await scratchClone();
      await withVendored(world, `ci/${NAME}`, (text) => `${text}\ntoken = "${fakeGithubToken()}"\n`);
      await withVendored(world, `ci/${NAME}`);
      const result = await scan(world, {}, "--local");
      expect(result.code).toBe(1);
      expect(result.err).toContain("not the pinned");
      expect(result.err).not.toContain("gitleaks dir");
    }, 120_000);

    test("the scan configs allow exactly the anchored vendored path", () => {
      const BASE = "[extend]\nuseDefault = true\n";
      for (const text of [gitleaksScanConfig(BASE, "/tmp/rules.toml"), betterleaksScanConfig(BASE)]) {
        const config = Bun.TOML.parse(text) as { allowlists: { paths: string[] }[] };
        expect(config.allowlists.map(({ paths }) => paths)).toEqual([[`^ci/gitleaks-default-8\\.30\\.1\\.toml$`]]);
      }
    });
  });
});

describe("filterHistoryIgnore", () => {
  const commit = "0123456789abcdef0123456789abcdef01234567";

  test("keeps comments and commit-keyed lines and counts the rest without echoing them", () => {
    const result = filterHistoryIgnore(
      [`# note`, "", `${commit}:src/a.ts:github-pat:12`, "a.ts:github-pat:1", `${commit}:a.ts:rule:0`, `${commit.toUpperCase()}:a.ts:rule:1`, `${commit}:a.ts:rule:1:extra`].join("\n"),
    );
    expect(result).toEqual({ comments: ["# note"], keyed: [`${commit}:src/a.ts:github-pat:12`], dropped: 4 });
  });
});

describe("keepHeadBaseline", () => {
  const entry = (indent: string, fingerprint: string) =>
    [
      `${indent}- path: a.ts`,
      `${indent}  fingerprint: '${fingerprint}'`,
      `${indent}  rule_id: betterleaks.github-pat`,
      `${indent}  line: 1`,
      `${indent}  first_seen_at: 2026-01-01T00:00:00.000000+00:00`,
    ].join("\n");

  test("blanks the whole block of a base entry the head dropped, at any indentation depth", () => {
    for (const indent of ["", " ", "  ", "    ", "      ", "        "]) {
      const base = ["version: 2", "repositories:", "- id: x", `${indent}findings:`, entry(indent, "111"), entry(indent, "222"), ""].join("\n");
      const head = ["version: 2", "repositories:", "- id: x", `${indent}findings:`, entry(indent, "222"), ""].join("\n");
      const kept = keepHeadBaseline(base, head);
      expect(baselineEntries(kept).map(({ fingerprint }) => fingerprint), JSON.stringify(indent)).toEqual(["222"]);
      expect(kept.split("\n").length).toBe(base.split("\n").length);
      expect(kept).not.toContain("111");
      expect(kept).not.toContain(`${indent}- path: a.ts\n${indent}  fingerprint: '111'`);
    }
  });

  test("never adds an entry the head alone holds", () => {
    const base = ["findings:", entry("  ", "111"), ""].join("\n");
    const head = ["findings:", entry("  ", "111"), entry("  ", "999"), ""].join("\n");
    expect(baselineEntries(keepHeadBaseline(base, head)).map(({ fingerprint }) => fingerprint)).toEqual(["111"]);
  });
});

interface CommentHit {
  line: number;
  text: string;
}

function tsComments(source: string): CommentHit[] {
  const hits: CommentHit[] = [];
  const n = source.length;
  const lineAt = (index: number) => source.slice(0, index).split("\n").length;
  const regexAfter = new Set("(,=:[!&|?{};+-*%<>~^".split(""));
  const regexWords = new Set(["return", "typeof", "case", "in", "of", "delete", "void", "throw", "new", "else", "do", "yield", "await"]);
  const templates: number[] = [];
  let depth = 0;
  let i = 0;
  let prev = "";
  let word = "";
  const body = (from: number): void => {
    let j = from;
    while (j < n) {
      const c = source[j];
      if (c === "\\") {
        j += 2;
      } else if (c === "`") {
        i = j + 1;
        prev = "`";
        return;
      } else if (c === "$" && source[j + 1] === "{") {
        templates.push(depth);
        depth += 1;
        i = j + 2;
        prev = "{";
        return;
      } else {
        j += 1;
      }
    }
    i = n;
  };
  while (i < n) {
    const c = source[i] ?? "";
    const d = source[i + 1];
    if (/\s/.test(c)) {
      i += 1;
    } else if (c === "/" && d === "/") {
      const end = source.indexOf("\n", i);
      const stop = end < 0 ? n : end;
      hits.push({ line: lineAt(i), text: source.slice(i, stop) });
      i = stop;
    } else if (c === "/" && d === "*") {
      const end = source.indexOf("*/", i + 2);
      const stop = end < 0 ? n : end + 2;
      hits.push({ line: lineAt(i), text: source.slice(i, stop) });
      i = stop;
    } else if (c === '"' || c === "'") {
      let j = i + 1;
      while (j < n && source[j] !== c && source[j] !== "\n") {
        j += source[j] === "\\" ? 2 : 1;
      }
      i = j + 1;
      prev = c;
      word = "";
    } else if (c === "`") {
      body(i + 1);
      word = "";
    } else if (c === "/" && (prev === "" || regexAfter.has(prev) || regexWords.has(word))) {
      let j = i + 1;
      let inClass = false;
      while (j < n && source[j] !== "\n") {
        const ch = source[j];
        if (ch === "\\") {
          j += 2;
          continue;
        }
        if (ch === "[") {
          inClass = true;
        } else if (ch === "]") {
          inClass = false;
        } else if (ch === "/" && !inClass) {
          break;
        }
        j += 1;
      }
      j += 1;
      while (j < n && /[a-z]/.test(source[j] ?? "")) {
        j += 1;
      }
      i = j;
      prev = "a";
      word = "";
    } else if (/[A-Za-z_$]/.test(c)) {
      let j = i;
      while (j < n && /[\w$]/.test(source[j] ?? "")) {
        j += 1;
      }
      word = source.slice(i, j);
      prev = "a";
      i = j;
    } else if (c === "}" && templates.length > 0 && templates[templates.length - 1] === depth - 1) {
      templates.pop();
      depth -= 1;
      body(i + 1);
      word = "";
    } else {
      if (c === "{") {
        depth += 1;
      } else if (c === "}") {
        depth -= 1;
      }
      prev = /[0-9]/.test(c) ? "a" : c;
      word = "";
      i += 1;
    }
  }
  return hits;
}

function shComments(source: string): CommentHit[] {
  const hits: CommentHit[] = [];
  const n = source.length;
  const lineAt = (index: number) => source.slice(0, index).split("\n").length;
  const double = (from: number): number => {
    let i = from;
    while (i < n) {
      const c = source[i];
      if (c === "\\") {
        i += 2;
      } else if (c === '"') {
        return i + 1;
      } else if (c === "$" && source[i + 1] === "(") {
        i = walk(i + 2, true);
      } else {
        i += 1;
      }
    }
    return n;
  };
  const walk = (from: number, nested: boolean): number => {
    let i = from;
    let prev = "\n";
    let parens = 0;
    while (i < n) {
      const c = source[i] ?? "";
      if (c === "\\") {
        i += 2;
        prev = "x";
      } else if (c === "'") {
        const end = source.indexOf("'", i + 1);
        i = end < 0 ? n : end + 1;
        prev = "x";
      } else if (c === '"') {
        i = double(i + 1);
        prev = "x";
      } else if (c === "#" && (/\s/.test(prev) || ";&|()".includes(prev))) {
        const end = source.indexOf("\n", i);
        const stop = end < 0 ? n : end;
        hits.push({ line: lineAt(i), text: source.slice(i, stop) });
        i = stop;
      } else if (c === "$" && source[i + 1] === "(") {
        i = walk(i + 2, true);
        prev = "x";
      } else if (c === "(") {
        parens += 1;
        prev = c;
        i += 1;
      } else if (c === ")") {
        if (parens > 0) {
          parens -= 1;
        } else if (nested) {
          return i + 1;
        }
        prev = c;
        i += 1;
      } else {
        prev = c;
        i += 1;
      }
    }
    return n;
  };
  walk(0, false);
  return hits;
}

function disallowedComments(name: string, source: string): CommentHit[] {
  const hits = name.endsWith(".ts") ? tsComments(source) : name.endsWith(".sh") ? shComments(source) : null;
  if (hits === null) {
    throw new Error(`no comment scanner for ${name}; add one before adding the file to ci/`);
  }
  return hits.filter(({ line, text }) => !text.includes("SPDX-") && !(line === 1 && text.startsWith("#!")));
}

const VENDORED = new Set(["gitleaks-default-8.30.1.toml"]);

describe("comment scanner", () => {
  const SPDX_LINE = `SPDX-${"License-Identifier"}: Apache-2.0`;
  const count = (name: string, source: string) => disallowedComments(name, source).length;

  test("finds trailing, block and line comments of TypeScript and ignores lookalikes in literals", () => {
    expect(count("a.ts", "const a = 1; // note")).toBe(1);
    expect(count("a.ts", "x = a / b; // c")).toBe(1);
    expect(count("a.ts", "/* one */ const a = 1;")).toBe(1);
    expect(count("a.ts", `// ${SPDX_LINE}`)).toBe(0);
    expect(count("a.ts", 'const u = "http://x"; const v = \'// not\';')).toBe(0);
    expect(count("a.ts", "const t = `//${1 + 1}//`;")).toBe(0);
    expect(count("a.ts", "const t = `a${`b${\"//\"}`}c`; // real")).toBe(1);
    expect(count("a.ts", "const r = /\\/\\//; const s = /[/]/g;")).toBe(0);
    expect(count("a.ts", "const r = /x/; // trailing")).toBe(1);
  });

  test("finds shell comments after code and ignores # in quotes, $# and ${#x}", () => {
    expect(count("a.sh", `#!/bin/sh\n# ${SPDX_LINE}\nset -eu\n`)).toBe(0);
    expect(count("a.sh", "echo hi # note")).toBe(1);
    expect(count("a.sh", "echo \"a # b\" 'c # d' $# ${#x} \"$(echo '#')\"")).toBe(0);
    expect(count("a.sh", "if true; then # note\n  :\nfi")).toBe(1);
    expect(count("a.sh", "# leading\n:")).toBe(1);
  });

  test("covers every file of ci/ and none carries a comment beyond SPDX and the shebang", async () => {
    const names = (await readdir(import.meta.dir)).filter((name) => !name.startsWith(".") && !VENDORED.has(name));
    expect(names).toContain("secrets-scan.ts");
    expect(names).toContain("native-libs.sh");
    for (const name of names) {
      const hits = disallowedComments(name, await readFile(join(import.meta.dir, name), "utf8"));
      expect(hits, name).toEqual([]);
    }
  });
});

describe("task parity", () => {
  test("every Bun command of mise.toml skips the env file, and only the :local tasks pass --local", async () => {
    const mise = await readFile(join(import.meta.dir, "..", "mise.toml"), "utf8");
    const sections = mise.split(/^(?=\[tasks\.")/m).filter((section) => section.startsWith("[tasks."));
    const named = new Map(sections.map((section) => [/^\[tasks\."([^"]+)"\]/.exec(section)?.[1] ?? "", section]));
    for (const name of ["check:secrets-scan", "check:secrets-scan:local", "check:repository-steps", "check:repository-steps:local", "test:ci-scripts"]) {
      expect(named.has(name), name).toBe(true);
    }
    for (const [name, section] of named) {
      const code = section.split("\n").filter((line) => !line.startsWith("description"));
      const bun = code.filter((line) => /\bbun\b/.test(line));
      for (const line of bun) {
        expect(line, `${name}: ${line}`).toContain("bun --no-env-file --config=/dev/null ");
      }
      const local = name.endsWith(":local");
      const passes = code.some((line) => line.includes("--local"));
      expect(passes, name).toBe(local && /secrets|repository/.test(name));
      expect(code.some((line) => line.includes("usage_local") || line.startsWith("usage")), name).toBe(false);
    }
    expect(mise).not.toContain("--allow-origin");
    expect(named.get("check:secrets-scan:local")).toContain("scan --local");
    expect(named.get("check:repository-steps:local")).toContain("prepare --local");
    const workflows = await readFile(join(import.meta.dir, "..", ".github", "workflows", "ci.yml"), "utf8");
    expect(workflows).not.toContain("--local");
    expect(workflows).toContain("check:secrets-scan");
  });
});

describe("scan configs", () => {
  const BASE = "[extend]\nuseDefault = true\n\n[[allowlists]]\ndescription = \"x\"\nregexes = ['''a''']\n";
  const DEFAULTS = [
    'title = "gitleaks config"',
    "",
    "[allowlist]",
    'description = "global allow lists"',
    "paths = [",
    "    '''gitleaks\\.toml''',",
    "    '''\\.gem$''',",
    "]",
    "regexes = [",
    "    '''^true$''',",
    "]",
    'stopwords = ["abc"]',
    "",
    "[[rules]]",
    'id = "r1"',
    "regex = '''x'''",
    "",
  ].join("\n");

  test("the default global allowlist loses its paths and keeps its regexes, stopwords and rules", () => {
    const stripped = Bun.TOML.parse(withoutGlobalPathAllowlist(DEFAULTS)) as {
      allowlist: Record<string, unknown>;
      rules: unknown[];
    };
    expect(stripped.allowlist.paths).toBeUndefined();
    expect(stripped.allowlist.regexes).toEqual(["^true$"]);
    expect(stripped.allowlist.stopwords).toEqual(["abc"]);
    expect(stripped.rules).toHaveLength(1);
    expect(() => withoutGlobalPathAllowlist('[[rules]]\nid = "r1"\n')).toThrow("refusing to scan");
  });

  test("gitleaks extends the stripped rules by path, and keeps the base allowlists", () => {
    const config = Bun.TOML.parse(gitleaksScanConfig(BASE, "/tmp/rules.toml")) as {
      extend: Record<string, unknown>;
      allowlists: unknown[];
    };
    expect(config.extend).toEqual({ path: "/tmp/rules.toml" });
    expect(config.allowlists).toHaveLength(2);
    expect(() => gitleaksScanConfig('[extend]\npath = "/x.toml"\n', "/tmp/rules.toml")).toThrow("useDefault = true");
    expect(() => gitleaksScanConfig("", "/tmp/rules.toml")).toThrow("useDefault = true");
    expect(() => gitleaksScanConfig(BASE, "/tmp/it's.toml")).toThrow("TOML literal");
  });

  test("betterleaks gets a prefilter that skips nothing, and a base prefilter is refused", () => {
    const config = Bun.TOML.parse(betterleaksScanConfig(BASE)) as { prefilter: string; extend: Record<string, unknown> };
    expect(config.prefilter).toBe("false");
    expect(config.extend).toEqual({ useDefault: true });
    expect(() => betterleaksScanConfig(`prefilter = "true"\n${BASE}`)).toThrow("sets a prefilter");
  });
});

describe("bun config", () => {
  test("a bunfig.toml next to the script runs its preload without --config=/dev/null and not with it", async () => {
    const dir = await mkdtemp(join(tmpdir(), "secrets-scan-bunfig-"));
    scratch.push(dir);
    const marker = join(dir, "preloaded");
    await writeFile(join(dir, "preload.ts"), `await Bun.write(${JSON.stringify(marker)}, "x");\n`);
    await writeFile(join(dir, "bunfig.toml"), 'preload = ["./preload.ts"]\n');
    await writeFile(join(dir, "main.ts"), "console.log('main');\n");

    const control = await run(["bun", "--no-env-file", "main.ts"], dir);
    expect(control.out).toContain("main");
    expect(await Bun.file(marker).exists(), "the control").toBe(true);
    await rm(marker);

    const guarded = await run([...BUN, "main.ts"], dir);
    expect(guarded.out).toBe("main");
    expect(await Bun.file(marker).exists()).toBe(false);
  }, 60_000);
});

describe("code owners", () => {
  test("every file that decides what the scan runs is owned", async () => {
    const owners = (await readFile(join(import.meta.dir, "..", ".github", "CODEOWNERS"), "utf8"))
      .split("\n")
      .map((line) => line.split(/\s+/)[0])
      .filter((pattern): pattern is string => pattern !== undefined && pattern.startsWith("/"));
    for (const path of [
      "/mise.toml", "/mise.lock", "/mise.*.toml", "/.mise.toml", "/.mise.*.toml", "/.mise/", "/mise/", "/.mise-tasks/",
      "/mise-tasks/", "/.config/mise*", "/bunfig.toml", "/package.json", "/tsconfig.json", "/hk.pkl", "/ci/",
      "/.gitleaks.toml", "/.gitleaksignore", "/.betterleaksignore", "/.gitleaks-dir-ignore", "/.kingfisher-baseline.yml",
      "/.velnor/", "/.github/workflows/", "/.github/CODEOWNERS", "/crates/xtask/",
    ]) {
      expect(owners, path).toContain(path);
    }
  });
});
