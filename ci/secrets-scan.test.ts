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
    if (value !== undefined && !/^(GITHUB_|SECRETS_POLICY_REF$|GIT_)/.test(key)) {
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

async function scratchClone(): Promise<Scratch> {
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
  return { dir, clone, origin };
}

function fakeGithubToken(): string {
  const alphabet = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
  const bytes = crypto.getRandomValues(new Uint8Array(36));
  return `ghp_${Array.from(bytes, (byte) => alphabet[byte % alphabet.length]).join("")}`;
}

describe("choosePolicyBase", () => {
  const event = (eventName: string | undefined, extra: Record<string, string> = {}) =>
    choosePolicyBase({ eventName, baseRef: undefined, ref: undefined, eventPath: undefined, ...extra });

  test("a local run reads the working tree", async () => {
    expect(await event(undefined)).toEqual({ kind: "local" });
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

  test("a push to the default branch reads the checkout; every other event reads the default branch", async () => {
    expect(await event("push", { ref: "refs/heads/main" })).toEqual({ kind: "checkout" });
    expect(await event("push", { ref: "refs/heads/feature" })).toEqual({ kind: "branch", branch: "main" });
    expect(await event("workflow_dispatch", { ref: "refs/heads/feature" })).toEqual({ kind: "branch", branch: "main" });
    expect(await event("schedule")).toEqual({ kind: "branch", branch: "main" });
    expect(await event("something_new")).toEqual({ kind: "branch", branch: "main" });
  });
});

describe("prepare", () => {
  async function prepare(world: Scratch, env: Record<string, string>) {
    return run(["bun", SCRIPT, "prepare"], world.clone, env);
  }

  test("every CI event prints its pinned base and a local run prints none", async () => {
    const world = await scratchClone();
    const mainSha = await git(world.clone, "rev-parse", "HEAD");
    await git(world.clone, "checkout", "-q", "-b", "release");
    await writeFile(join(world.clone, "release.txt"), "release\n");
    await git(world.clone, "add", "--all");
    await git(world.clone, "commit", "-q", "-m", "release");
    const releaseSha = await git(world.clone, "rev-parse", "HEAD");
    await git(world.clone, "push", "-q", "origin", "release");
    await git(world.clone, "checkout", "-q", "-b", "feature", "main");
    await writeFile(join(world.clone, "feature.txt"), "feature\n");
    await git(world.clone, "add", "--all");
    await git(world.clone, "commit", "-q", "-m", "feature work");
    const featureSha = await git(world.clone, "rev-parse", "HEAD");
    const payload = join(world.dir, "event.json");
    await writeFile(payload, JSON.stringify({ merge_group: { base_ref: "refs/heads/release" } }));

    expect((await prepare(world, {})).out).toBe("");
    expect((await prepare(world, { GITHUB_EVENT_NAME: "pull_request", GITHUB_BASE_REF: "release" })).out).toBe(releaseSha);
    expect((await prepare(world, { GITHUB_EVENT_NAME: "merge_group", GITHUB_EVENT_PATH: payload })).out).toBe(releaseSha);
    expect((await prepare(world, { GITHUB_EVENT_NAME: "workflow_dispatch", GITHUB_REF: "refs/heads/feature" })).out).toBe(mainSha);
    expect((await prepare(world, { GITHUB_EVENT_NAME: "schedule" })).out).toBe(mainSha);
    expect((await prepare(world, { GITHUB_EVENT_NAME: "push", GITHUB_REF: "refs/heads/feature" })).out).toBe(mainSha);
    const push = await prepare(world, { GITHUB_EVENT_NAME: "push", GITHUB_REF: "refs/heads/main" });
    expect(push.out).toBe(featureSha);
    expect(push.err).toContain("policy base:");
  }, 60_000);

  test("an event whose base cannot be determined fails closed", async () => {
    const world = await scratchClone();
    expect((await prepare(world, { GITHUB_EVENT_NAME: "pull_request" })).code).toBe(1);
    expect((await prepare(world, { GITHUB_EVENT_NAME: "merge_group" })).code).toBe(1);
    expect((await prepare(world, { GITHUB_EVENT_NAME: "pull_request", GITHUB_BASE_REF: "missing" })).code).toBe(1);
  }, 60_000);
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
    await git(world.clone, "add", "--all");
    await git(world.clone, "commit", "-q", "-m", "symlinked policy");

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
    await git(world.clone, "add", "--all");
    await git(world.clone, "commit", "-q", "-m", "more");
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
    await git(world.clone, "add", "--all");
    await git(world.clone, "commit", "-q", "-m", "add conflict file");
    await git(world.clone, "checkout", "-q", "-b", "side");
    await writeFile(file, "side\n");
    await git(world.clone, "commit", "-q", "-am", "side");
    await git(world.clone, "checkout", "-q", "main");
    await writeFile(file, "main\n");
    await git(world.clone, "commit", "-q", "-am", "main");
    const merge = await run([...GIT_IDENTITY, "merge", "--no-commit", "--no-ff", "side"], world.clone);
    expect(merge.code, merge.err).toBe(1);
    await writeFile(file, `token = "${fakeGithubToken()}"\n`);
    await git(world.clone, "add", "--all");
    await git(world.clone, "commit", "-q", "-m", "merge side");
    await writeFile(file, "clean\n");
    await git(world.clone, "commit", "-q", "-am", "drop the token");

    const result = await scan(world);
    expect(result.code).toBe(1);
    expect(result.err).toContain("gitleaks git reported findings");
    expect(result.err).toContain("betterleaks git reported findings");
  }, 120_000);
});
