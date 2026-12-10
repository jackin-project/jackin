// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { afterAll, describe, expect, test } from "bun:test";
import { mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { choosePolicyBase, filterHistoryIgnore } from "./secrets-scan.ts";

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

function fakeGithubToken(): string {
  const alphabet = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
  const bytes = crypto.getRandomValues(new Uint8Array(36));
  return `ghp_${Array.from(bytes, (byte) => alphabet[byte % alphabet.length]).join("")}`;
}

describe("choosePolicyBase", () => {
  const event = (eventName: string | undefined, extra: Record<string, string | boolean> = {}) =>
    choosePolicyBase({ eventName, baseRef: undefined, ref: undefined, eventPath: undefined, ...extra });

  test("a run without an event name throws instead of turning local", async () => {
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
  async function prepare(world: Scratch, env: Record<string, string>, ...flags: string[]) {
    return run(["bun", "--no-env-file", SCRIPT, "prepare", ...flags], world.clone, env);
  }

  test("every CI event prints its pinned base and only an explicit --local run prints none", async () => {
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

    expect((await prepare(world, {}, "--local")).out).toBe("");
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

  test("a run whose event name is missing fails closed, with the CI markers set, blanked or absent", async () => {
    const world = await scratchClone();
    const blank = { GITHUB_ACTIONS: "", CI: "", GITHUB_EVENT_NAME: "" };
    for (const marker of [{}, blank, { GITHUB_ACTIONS: "true" }, { CI: "true" }]) {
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
  async function scan(world: Scratch, env: Record<string, string> = {}, ...flags: string[]) {
    return run(["bun", "--no-env-file", SCRIPT, "scan", ...flags], world.clone, env);
  }

  const PULL = { ...CI, GITHUB_EVENT_NAME: "pull_request", GITHUB_BASE_REF: "main" };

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

  test("a base without .gitleaks-dir-ignore fails closed unless it is the default branch tip", async () => {
    const world = await scratchClone();
    await git(world.clone, "push", "-q", "origin", "main:release");
    await writeFile(join(world.clone, "more.txt"), "more\n");
    await commitAll(world.clone, "more");
    await git(world.clone, "push", "-q", "origin", "main");

    const stale = await scan(world, { ...PULL, GITHUB_BASE_REF: "release" });
    expect(stale.code).toBe(1);
    expect(stale.err).toContain("refusing the bootstrap fallback");

    const tip = await scan(world, PULL);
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

    const result = await scan(world, {}, "--local");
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

    const control = await scan(world, { SECRETS_POLICY_REF: "HEAD" }, "--local");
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

  test("the bootstrap fallback gives gitleaks dir the gitleaks ignore file only and betterleaks dir both", async () => {
    const world = await scratchClone();
    await writeFile(join(world.clone, ".betterleaksignore"), `${TOKEN_FILE}:github-pat:1\n`);
    await commitAll(world.clone, "a betterleaks-only ignore line on the default branch");
    await pushBase(world);
    await writeToken(world.clone);
    await commitAll(world.clone, "add a token");

    const result = await scan(world, PULL);
    expect(result.err).toContain("bootstrap:");
    expect(result.err).toContain("gitleaks dir reported findings");
    expect(result.err).not.toContain("betterleaks dir reported findings");
  }, 180_000);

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
    expect(result.err).toContain("pull_request reads the policy from origin/main");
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
    const direct = (env: Record<string, string>) => run(["bun", SCRIPT, "scan"], world.clone, env);

    const blanked = await direct({ GITHUB_ACTIONS: "", CI: "", GITHUB_EVENT_NAME: "" });
    expect(blanked.code).toBe(1);
    expect(blanked.err).toContain("GITHUB_EVENT_NAME");
    expect(blanked.err).not.toContain("policy files:");

    const loaded = await direct(PULL);
    expect(loaded.code, loaded.err).toBe(1);
    for (const leg of HISTORY_LEGS) {
      expect(loaded.err).toContain(leg);
    }
    expect(loaded.err).not.toContain("SECRETS_POLICY_REF");
  }, 240_000);

  test("a run without --local and without an event throws instead of reading the working tree", async () => {
    const world = await scratchClone();
    for (const mode of ["scan", "prepare"]) {
      const result = await run(["bun", "--no-env-file", SCRIPT, mode], world.clone);
      expect(result.code, mode).toBe(1);
      expect(result.err, mode).toContain("GITHUB_EVENT_NAME");
      expect(result.err, mode).not.toContain("policy files:");
      expect(result.out, mode).toBe("");
    }
  }, 60_000);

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

describe("task parity", () => {
  test("the scripts of ci/ carry no comments beyond the SPDX header", async () => {
    for (const name of ["secrets-scan.ts", "secrets-scan.test.ts"]) {
      const lines = (await readFile(join(import.meta.dir, name), "utf8")).split("\n");
      const comments = lines.filter((line) => /^\s*(\/\/|\/\*|\*)/.test(line) && !line.includes("SPDX-"));
      expect(comments, name).toEqual([]);
    }
  });

  test("every Bun command of mise.toml skips the env file, and no task selects local mode itself", async () => {
    const mise = await readFile(join(import.meta.dir, "..", "mise.toml"), "utf8");
    const bunLines = mise.split("\n").filter((line) => /\bbun\b/.test(line) && /(ci\/|test )/.test(line) && !line.trimStart().startsWith("description"));
    expect(bunLines.length).toBeGreaterThanOrEqual(3);
    for (const line of bunLines) {
      expect(line, line).toContain("bun --no-env-file");
    }
    expect(mise.split("\n").filter((line) => line.includes("--local") && !/^(usage|description) = /.test(line.trim()) && !line.includes("usage_local"))).toEqual([]);
    const workflows = await readFile(join(import.meta.dir, "..", ".github", "workflows", "ci.yml"), "utf8");
    expect(workflows).not.toContain("--local");
  });
});
