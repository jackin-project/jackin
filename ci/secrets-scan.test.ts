// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { afterAll, describe, expect, test } from "bun:test";
import { mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { choosePolicyBase } from "./secrets-scan.ts";

const SCRIPT = join(import.meta.dir, "secrets-scan.ts");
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
  return { dir, clone, origin };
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

async function writeToken(clone: string): Promise<void> {
  await writeFile(join(clone, TOKEN_FILE), `export const token = "${fakeGithubToken()}";\n`);
}

function fakeGithubToken(): string {
  const alphabet = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
  const bytes = crypto.getRandomValues(new Uint8Array(36));
  return `ghp_${Array.from(bytes, (byte) => alphabet[byte % alphabet.length]).join("")}`;
}

describe("choosePolicyBase", () => {
  const event = (eventName: string | undefined, extra: Record<string, string | boolean> = {}) =>
    choosePolicyBase({ ci: true, eventName, baseRef: undefined, ref: undefined, eventPath: undefined, ...extra });

  test("a run with no CI marker is local and reads the working tree", async () => {
    const local = { ci: false, eventName: undefined, baseRef: undefined, ref: undefined, eventPath: undefined };
    expect(await choosePolicyBase(local)).toEqual({ kind: "local" });
  });

  test("a CI run without an event name throws instead of turning local", async () => {
    await expect(event(undefined)).rejects.toThrow("GITHUB_EVENT_NAME");
    await expect(event("")).rejects.toThrow("GITHUB_EVENT_NAME");
  });

  test("a pull_request reads its base branch and refuses a missing or hostile one", async () => {
    expect(await event("pull_request", { baseRef: "main" })).toEqual({ kind: "branch", branch: "main" });
    await expect(event("pull_request")).rejects.toThrow();
    await expect(event("pull_request", { baseRef: "--upload-pack=x" })).rejects.toThrow();
    await expect(event("pull_request", { baseRef: "a b" })).rejects.toThrow();
  });

  test("a merge_group is pinned to the queue base from the payload", async () => {
    const dir = await mkdtemp(join(tmpdir(), "secrets-scan-event-"));
    scratch.push(dir);
    const payload = join(dir, "event.json");
    await writeFile(payload, JSON.stringify({ merge_group: { base_ref: "refs/heads/release/1.x" } }));
    expect(await event("merge_group", { eventPath: payload })).toEqual({ kind: "branch", branch: "release/1.x" });
    await writeFile(payload, JSON.stringify({ merge_group: {} }));
    await expect(event("merge_group", { eventPath: payload })).rejects.toThrow();
    await expect(event("merge_group")).rejects.toThrow();
  });

  test("a push without a ref throws", async () => {
    await expect(event("push")).rejects.toThrow("GITHUB_REF");
  });
});

describe("prepare", () => {
  async function prepare(world: Scratch, env: Record<string, string>) {
    return run(["bun", SCRIPT, "prepare"], world.clone, env);
  }

  test("every CI event prints its pinned base and a local run prints none", async () => {
    const world = await scratchClone(false);
    const mainSha = await git(world.clone, "rev-parse", "HEAD");
    await git(world.clone, "checkout", "-q", "-b", "release");
    await writeFile(join(world.clone, "release.txt"), "release\n");
    const releaseSha = await commitAll(world.clone, "release");
    await git(world.clone, "push", "-q", "origin", "release");
    await git(world.clone, "checkout", "-q", "-b", "feature", "main");
    await writeFile(join(world.clone, "feature.txt"), "feature\n");
    await commitAll(world.clone, "feature work");
    const mergeGroup = await writePayload(world, { merge_group: { base_ref: "refs/heads/release" } }, "merge.json");
    const repository = await writePayload(world, { repository: { default_branch: "main" } }, "repository.json");

    expect((await prepare(world, {})).out).toBe("");
    const pull = await prepare(world, { ...CI, GITHUB_EVENT_NAME: "pull_request", GITHUB_BASE_REF: "release" });
    expect(pull.out).toBe(releaseSha);
    const queue = await prepare(world, { ...CI, GITHUB_EVENT_NAME: "merge_group", GITHUB_EVENT_PATH: mergeGroup });
    expect(queue.out).toBe(releaseSha);
    for (const [eventName, ref] of [["workflow_dispatch", "refs/heads/feature"], ["schedule", "refs/heads/main"], ["push", "refs/heads/feature"]]) {
      const other = await prepare(world, { ...CI, GITHUB_EVENT_NAME: eventName ?? "", GITHUB_REF: ref ?? "", GITHUB_EVENT_PATH: repository });
      expect(other.out, `${eventName} ${other.err}`).toBe(mainSha);
    }
  }, 120_000);

  test("a push to the default branch pins the policy and the gate base to the replaced tip, not to HEAD", async () => {
    const world = await scratchClone(false);
    const before = await git(world.clone, "rev-parse", "HEAD");
    await writeFile(join(world.clone, "pushed.txt"), "pushed\n");
    const pushed = await commitAll(world.clone, "pushed");
    await git(world.clone, "push", "-q", "origin", "main");
    const env = { ...CI, GITHUB_EVENT_NAME: "push", GITHUB_REF: "refs/heads/main" };

    const payload = await writePayload(world, { before, repository: { default_branch: "main" } });
    const result = await prepare(world, { ...env, GITHUB_EVENT_PATH: payload });
    expect(result.out).toBe(before);
    expect(result.out).not.toBe(pushed);

    for (const broken of [
      { repository: { default_branch: "main" } },
      { before: "0".repeat(40), repository: { default_branch: "main" } },
      { before: "not-a-sha", repository: { default_branch: "main" } },
    ]) {
      const missing = await prepare(world, { ...env, GITHUB_EVENT_PATH: await writePayload(world, broken, "broken.json") });
      expect(missing.code, JSON.stringify(broken)).toBe(1);
      expect(missing.out).toBe("");
    }
  }, 120_000);

  test("a CI run whose event name is missing fails closed under GITHUB_ACTIONS and under CI", async () => {
    const world = await scratchClone();
    for (const marker of [{ GITHUB_ACTIONS: "true" }, { CI: "true" }]) {
      const result = await prepare(world, marker);
      expect(result.code, JSON.stringify(marker)).toBe(1);
      expect(result.err).toContain("GITHUB_EVENT_NAME");
      expect(result.out).toBe("");
    }
  }, 60_000);

  test("an event whose base cannot be determined fails closed", async () => {
    const world = await scratchClone(false);
    expect((await prepare(world, { ...CI, GITHUB_EVENT_NAME: "pull_request" })).code).toBe(1);
    expect((await prepare(world, { ...CI, GITHUB_EVENT_NAME: "merge_group" })).code).toBe(1);
    expect((await prepare(world, { ...CI, GITHUB_EVENT_NAME: "pull_request", GITHUB_BASE_REF: "missing" })).code).toBe(1);
  }, 60_000);

  test("an unreadable or malformed payload never lets the default branch be guessed", async () => {
    const world = await scratchClone(false);
    const env = { ...CI, GITHUB_EVENT_NAME: "schedule" };
    const mainSha = await git(world.clone, "rev-parse", "HEAD");
    const cases: Record<string, string | undefined> = {
      "no payload path": undefined,
      "missing file": join(world.dir, "absent.json"),
      "malformed json": await writePayload(world, "{not json", "malformed.json"),
      "no default branch": await writePayload(world, { repository: {} }, "empty.json"),
      "hostile default branch": await writePayload(world, { repository: { default_branch: "--upload-pack=x" } }, "hostile.json"),
    };
    for (const [name, eventPath] of Object.entries(cases)) {
      const result = await prepare(world, eventPath === undefined ? env : { ...env, GITHUB_EVENT_PATH: eventPath });
      expect(result.code, name).toBe(1);
      expect(result.out, name).toBe("");
    }
    const valid = await writePayload(world, { repository: { default_branch: "main" } }, "valid.json");
    expect((await prepare(world, { ...env, GITHUB_EVENT_PATH: valid })).out).toBe(mainSha);
  }, 120_000);
});

describe("hook parity", () => {
  test("every history scan of hk.pkl passes -m, so a merge commit resolution is scanned", async () => {
    const hk = await readFile(join(import.meta.dir, "..", "hk.pkl"), "utf8");
    const scans = hk.split("\n").filter((line) => /(gitleaks|betterleaks) git /.test(line));
    expect(scans.length).toBeGreaterThanOrEqual(3);
    for (const line of scans) {
      expect(line, line).toMatch(/--log-opts=\\"-m[ \\"]/);
    }
    const audit = scans.filter((line) => !line.includes("--not --remotes"));
    for (const line of audit) {
      expect(line, line).toContain("--full-history --all");
    }
  });
});

describe("scan", () => {
  async function scan(world: Scratch, env: Record<string, string> = {}) {
    return run(["bun", SCRIPT], world.clone, env);
  }

  test("a symlinked policy path is refused and never written through", async () => {
    const world = await scratchClone();
    const base = await git(world.clone, "rev-parse", "HEAD");
    const sentinel = join(world.dir, "sentinel.txt");
    await writeFile(sentinel, "untouched\n");
    await symlink(sentinel, join(world.clone, ".kingfisher-baseline.yml"));
    await commitAll(world.clone, "symlinked policy");

    const pinned = await scan(world, { SECRETS_POLICY_REF: base });
    expect(pinned.code).toBe(1);
    expect(pinned.err).toContain("symlink");
    const local = await scan(world);
    expect(local.code).toBe(1);
    expect(local.err).toContain("symlink");
    expect(await readFile(sentinel, "utf8")).toBe("untouched\n");
  }, 120_000);

  test("a base without .gitleaks-dir-ignore fails closed unless it is the default branch tip", async () => {
    const world = await scratchClone();
    const first = await git(world.clone, "rev-parse", "HEAD");
    await writeFile(join(world.clone, "more.txt"), "more\n");
    await commitAll(world.clone, "more");
    await git(world.clone, "push", "-q", "origin", "main");

    const stale = await scan(world, { SECRETS_POLICY_REF: first });
    expect(stale.code).toBe(1);
    expect(stale.err).toContain("refusing the bootstrap fallback");

    const tip = await scan(world, { SECRETS_POLICY_REF: "origin/main" });
    expect(tip.err).toContain("bootstrap:");
    expect(tip.err).not.toContain("refusing the bootstrap fallback");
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

    const result = await scan(world);
    expect(result.code).toBe(1);
    expect(result.err).toContain("gitleaks git reported findings");
    expect(result.err).toContain("betterleaks git reported findings");
  }, 120_000);

  test("a direct push to the default branch cannot silence its own commits with ignore entries it adds", async () => {
    const world = await scratchClone(false);
    const before = await git(world.clone, "rev-parse", "HEAD");
    await writeToken(world.clone);
    const leaking = await commitAll(world.clone, "add a token");
    const entry = `${leaking}:${TOKEN_FILE}:github-pat:1\n`;
    await writeFile(join(world.clone, ".gitleaksignore"), entry);
    await writeFile(join(world.clone, ".betterleaksignore"), entry);
    await commitAll(world.clone, "silence it");
    await git(world.clone, "push", "-q", "origin", "main");
    const payload = await writePayload(world, { before, repository: { default_branch: "main" } });
    const push = { ...CI, GITHUB_EVENT_NAME: "push", GITHUB_REF: "refs/heads/main", GITHUB_EVENT_PATH: payload };

    const control = await scan(world, { ...push, SECRETS_POLICY_REF: "HEAD" });
    expect(control.err).not.toContain("gitleaks git reported findings");
    expect(control.err).not.toContain("betterleaks git reported findings");

    const result = await scan(world, push);
    expect(result.code, result.err).toBe(1);
    expect(result.err).toContain("gitleaks git reported findings");
    expect(result.err).toContain("betterleaks git reported findings");
  }, 180_000);

  test("the stale-entry checks read the applied base policy, not the copies in the head tree", async () => {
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
    const base = await commitAll(world.clone, "base policy with entries that match nothing");
    await rm(join(world.clone, ".gitleaks-dir-ignore"));
    await rm(join(world.clone, ".kingfisher-baseline.yml"));
    await commitAll(world.clone, "the head hides them");

    const result = await scan(world, { SECRETS_POLICY_REF: base });
    expect(result.code).toBe(1);
    expect(result.err).toContain(".gitleaks-dir-ignore:2 matches no current dir finding");
    expect(result.err).toContain(".kingfisher-baseline.yml:6 (ghost.ts:betterleaks.github-pat) matches no current finding");
  }, 180_000);

  test("the bootstrap fallback gives gitleaks dir the gitleaks ignore file only and betterleaks dir both", async () => {
    const world = await scratchClone();
    await writeFile(join(world.clone, ".betterleaksignore"), `${TOKEN_FILE}:github-pat:1\n`);
    await commitAll(world.clone, "a betterleaks-only ignore line on the default branch");
    await git(world.clone, "push", "-q", "origin", "main");
    await writeToken(world.clone);
    await commitAll(world.clone, "add a token");

    const result = await scan(world, { SECRETS_POLICY_REF: "origin/main" });
    expect(result.err).toContain("bootstrap:");
    expect(result.err).toContain("gitleaks dir reported findings");
    expect(result.err).not.toContain("betterleaks dir reported findings");
  }, 180_000);
});
