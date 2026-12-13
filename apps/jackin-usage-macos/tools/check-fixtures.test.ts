// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { afterEach, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  ALLOWED_FIXTURE_UUID_LIST,
  DEFAULT_SCENARIOS_DIR,
  formatViolation,
  isJsonObject,
  parseJsonStrict,
  validateScenarioTree,
  type JsonObject,
  type JsonValue,
} from "./check-fixtures";

const FAKE_JACKIN_PATH = join(import.meta.dir, "fake-jackin.ts");
const CHECK_FIXTURES_PATH = join(import.meta.dir, "check-fixtures.ts");

const EXPECTED_SCENARIO_EXIT_CODES: Readonly<Record<string, number>> = {
  "all-providers": 0,
  "browser-not-connected": 0,
  "exit-4": 4,
  "failed-auth": 0,
  "huge-details": 0,
  "jackin-missing": 127,
  "long-emails-340pt": 0,
  "never-read": 4,
  "owner-shape": 0,
  "refresh-timeout": 0,
  "rolled-over": 0,
  "schema-2": 0,
  "schema-4": 0,
  "unknown-provider-kind": 0,
};

const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

function runScript(params: {
  readonly scriptPath: string;
  readonly args: readonly string[];
  readonly env?: Readonly<Record<string, string | undefined>>;
}): { readonly exitCode: number; readonly stdout: string; readonly stderr: string } {
  const mergedEnv: { [key: string]: string } = {};
  for (const [key, value] of Object.entries(process.env)) {
    if (value !== undefined && key !== "FAKE_JACKIN_SCENARIO" && key !== "FAKE_JACKIN_DELAY_MS") {
      mergedEnv[key] = value;
    }
  }
  if (params.env !== undefined) {
    for (const [key, value] of Object.entries(params.env)) {
      if (value === undefined) {
        delete mergedEnv[key];
      } else {
        mergedEnv[key] = value;
      }
    }
  }
  const result = Bun.spawnSync({
    cmd: ["bun", "--no-env-file", "--config=/dev/null", "run", params.scriptPath, ...params.args],
    env: mergedEnv,
    stdout: "pipe",
    stderr: "pipe",
  });
  return {
    exitCode: result.exitCode,
    stdout: new TextDecoder().decode(result.stdout),
    stderr: new TextDecoder().decode(result.stderr),
  };
}

function runFake(
  args: readonly string[],
  env?: Readonly<Record<string, string | undefined>>,
): { readonly exitCode: number; readonly stdout: string; readonly stderr: string } {
  return runScript({ scriptPath: FAKE_JACKIN_PATH, args, env });
}

function runChecker(
  args: readonly string[],
): { readonly exitCode: number; readonly stdout: string; readonly stderr: string } {
  return runScript({ scriptPath: CHECK_FIXTURES_PATH, args });
}

function parseJsonObjectOrThrow(text: string): JsonObject {
  const parsed = parseJsonStrict(text);
  if (!parsed.ok || !isJsonObject(parsed.value)) {
    throw new Error(`Expected JSON object, got: ${text.slice(0, 200)}`);
  }
  return parsed.value;
}

function requireArray(value: JsonValue | undefined, label: string): readonly JsonValue[] {
  if (!Array.isArray(value)) {
    throw new Error(`Expected array for ${label}`);
  }
  return value;
}

function requireObject(value: JsonValue | undefined, label: string): JsonObject {
  if (!isJsonObject(value)) {
    throw new Error(`Expected object for ${label}`);
  }
  return value;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir !== undefined) {
      rmSync(dir, { recursive: true, force: true });
    }
  }
});

describe("check-fixtures privacy and UUID allow-list", () => {
  test("passes on all 14 committed scenarios and skips dotfiles", () => {
    const report = validateScenarioTree([DEFAULT_SCENARIOS_DIR]);
    expect(report.filesChecked).toBe(14);
    expect(report.violations).toEqual([]);

    const cli = runChecker([]);
    expect(cli.exitCode).toBe(0);
    expect(cli.stderr).toBe("");
    expect(cli.stdout).toContain("Validated 14 fixture file(s).");
  });

  test("accepts allowed @example.invalid emails, subdomains, allow-listed UUIDs, and skips .DS_Store", () => {
    const dir = createTempDir("jackin-check-pass-");
    writeFileSync(join(dir, ".DS_Store"), "\x00\x01not-json", "utf8");
    const firstUuid = ALLOWED_FIXTURE_UUID_LIST[0];
    const lastUuid = ALLOWED_FIXTURE_UUID_LIST[ALLOWED_FIXTURE_UUID_LIST.length - 1];
    if (firstUuid === undefined || lastUuid === undefined) {
      throw new Error("Allow-list must not be empty");
    }
    writeFileSync(
      join(dir, "clean.json"),
      JSON.stringify({
        account: {
          id: firstUuid.toUpperCase(),
          email: "qa-user@example.invalid",
          label: "sub-user@team.example.invalid",
        },
        usage: {
          resources: {
            [`prepaidCredits/${lastUuid}`]: { kind: "balance", unit: "usd", available: 100 },
          },
        },
        note: "token @anthropic/claude and codex@00000001",
      }),
      "utf8",
    );

    const cli = runChecker([dir]);
    expect(cli.exitCode).toBe(0);
    expect(cli.stderr).toBe("");
  });

  test("rejects disallowed emails in fields, embedded messages, spend_priority, and keys", () => {
    const cases: readonly { readonly name: string; readonly payload: JsonValue; readonly expectedEmail: string }[] = [
      {
        name: "gmail account email",
        payload: { accounts: [{ account: { email: "a@gmail.com" } }] },
        expectedEmail: "a@gmail.com",
      },
      {
        name: "example.com email",
        payload: { accounts: [{ account: { email: "user@example.com" } }] },
        expectedEmail: "user@example.com",
      },
      {
        name: "spoofed suffix not-example.invalid",
        payload: { spend_priority: [{ account: "user@not-example.invalid" }] },
        expectedEmail: "user@not-example.invalid",
      },
      {
        name: "spoofed prefix example.invalid.evil.com",
        payload: { details: ["Signed in as user@example.invalid.evil.com"] },
        expectedEmail: "user@example.invalid.evil.com",
      },
      {
        name: "embedded email in outcome message",
        payload: { outcome: { state: "failed", message: "Refresh failed for alice@company.org on host" } },
        expectedEmail: "alice@company.org",
      },
      {
        name: "email in object key",
        payload: { lookup: { "key-owner@gmail.com": "value" } },
        expectedEmail: "key-owner@gmail.com",
      },
      {
        name: "chained double-at email smuggling",
        payload: { note: "ok@example.invalid@real@gmail.com" },
        expectedEmail: "real@gmail.com",
      },
      {
        name: "second-match chained double-at email smuggling",
        payload: { note: "a@example.invalid b@example.invalid@evil.com" },
        expectedEmail: "example.invalid@evil.com",
      },
    ];

    for (const testCase of cases) {
      const dir = createTempDir("jackin-email-fail-");
      const file = join(dir, "bad.json");
      writeFileSync(file, JSON.stringify(testCase.payload), "utf8");

      const report = validateScenarioTree([dir]);
      expect(report.violations.length, testCase.name).toBeGreaterThan(0);
      expect(report.violations.some((v) => v.kind === "disallowed_email" && v.email === testCase.expectedEmail)).toBe(
        true,
      );

      const cli = runChecker([dir]);
      expect(cli.exitCode, testCase.name).toBe(1);
      expect(cli.stderr, testCase.name).toContain(testCase.expectedEmail);
      expect(cli.stderr, testCase.name).toContain(file);
    }
  });

  test("rejects non-allow-listed UUIDs in account.id, spend_priority.account_id, resource keys, and details", () => {
    const rogueUuid = "550e8400-e29b-41d4-a716-446655440000";
    const zeroUuid = "00000000-0000-4000-8000-000000000001";
    const overMaxUuid = "10000000-0000-4000-8000-000000000100";

    const cases: readonly { readonly payload: JsonValue; readonly expectedUuid: string; readonly pointerPart: string }[] = [
      {
        payload: { accounts: [{ account: { id: rogueUuid } }] },
        expectedUuid: rogueUuid,
        pointerPart: "/accounts/0/account/id",
      },
      {
        payload: { spend_priority: [{ account_id: zeroUuid.toUpperCase() }] },
        expectedUuid: zeroUuid.toUpperCase(),
        pointerPart: "/spend_priority/0/account_id",
      },
      {
        payload: { usage: { resources: { [`prepaidCredits/${overMaxUuid}`]: { available: 100 } } } },
        expectedUuid: overMaxUuid,
        pointerPart: `/usage/resources/prepaidCredits~1${overMaxUuid}`,
      },
      {
        payload: { details: [`Target ${rogueUuid} timed out`] },
        expectedUuid: rogueUuid,
        pointerPart: "/details/0",
      },
    ];

    for (const testCase of cases) {
      const dir = createTempDir("jackin-uuid-fail-");
      const file = join(dir, "bad-uuid.json");
      writeFileSync(file, JSON.stringify(testCase.payload), "utf8");

      const report = validateScenarioTree([dir]);
      expect(report.violations.length).toBe(1);
      const first = report.violations[0];
      expect(first?.kind).toBe("disallowed_uuid");
      if (first?.kind === "disallowed_uuid") {
        expect(first.uuid).toBe(testCase.expectedUuid);
        expect(first.pointer).toContain(testCase.pointerPart);
        expect(formatViolation(first)).toContain(testCase.pointerPart);
      }

      const cli = runChecker([file]);
      expect(cli.exitCode).toBe(1);
      expect(cli.stderr).toContain(testCase.expectedUuid);
    }
  });

  test("rejects malformed JSON and missing paths", () => {
    const dir = createTempDir("jackin-json-bad-");
    writeFileSync(join(dir, "broken.json"), "{ not json", "utf8");
    expect(runChecker([dir]).exitCode).toBe(1);
    expect(runChecker([join(dir, "does-not-exist")]).exitCode).toBe(1);

    const emptyDir = createTempDir("jackin-empty-dir-");
    expect(runChecker([emptyDir]).exitCode).toBe(1);
  });
});

describe("fake-jackin CLI contract across all 14 scenarios", () => {
  test("serves usage --json across every scenario with expected exit code and payload shape", () => {
    for (const [scenario, expectedExit] of Object.entries(EXPECTED_SCENARIO_EXIT_CODES)) {
      const res = runFake(["usage", "--json"], {
        FAKE_JACKIN_SCENARIO: scenario,
        FAKE_JACKIN_DELAY_MS: "0",
      });
      expect(res.exitCode, scenario).toBe(expectedExit);

      if (scenario === "jackin-missing") {
        expect(res.stdout).toBe("");
        expect(res.stderr).toBe("jackin: No such file or directory\n");
        continue;
      }

      expect(res.stderr, scenario).toBe("");
      const doc = parseJsonObjectOrThrow(res.stdout);
      if (scenario === "schema-2") {
        expect(doc.schema).toBe(2);
      } else if (scenario === "schema-4") {
        expect(doc.schema).toBe(4);
        expect(requireObject(doc.accounts, "schema-4 accounts").breaking).toBe(true);
      } else {
        expect(doc.schema, scenario).toBe(3);
      }
    }
  });

  test("accepts usage --refresh --json and usage refresh --json, --scheduled, --account, and --provider", () => {
    for (const args of [
      ["usage", "--refresh", "--json"],
      ["usage", "refresh", "--json"],
      ["usage", "refresh", "--scheduled", "--json"],
    ]) {
      const res = runFake(args, { FAKE_JACKIN_SCENARIO: "all-providers" });
      expect(res.exitCode).toBe(0);
      const doc = parseJsonObjectOrThrow(res.stdout);
      expect(requireArray(doc.providers, "providers").length).toBe(13);
      expect(requireArray(doc.accounts, "accounts").length).toBe(13);
    }

    const byProvider = runFake(["usage", "refresh", "--provider", "claude", "--json"], {
      FAKE_JACKIN_SCENARIO: "all-providers",
    });
    expect(byProvider.exitCode).toBe(0);
    const providerAccounts = requireArray(parseJsonObjectOrThrow(byProvider.stdout).accounts, "accounts");
    expect(providerAccounts.length).toBe(1);
    const firstId = requireObject(requireObject(providerAccounts[0], "first").account, "account").id;
    expect(typeof firstId).toBe("string");

    if (typeof firstId === "string") {
      const byAccount = runFake(["usage", "refresh", "--account", firstId, "--json"], {
        FAKE_JACKIN_SCENARIO: "all-providers",
      });
      expect(byAccount.exitCode).toBe(0);
      expect(requireArray(parseJsonObjectOrThrow(byAccount.stdout).accounts, "accounts").length).toBe(1);
    }

    expect(runFake(["usage", "--scheduled", "--json"]).exitCode).toBe(2);
  });

  test("defaults FAKE_JACKIN_SCENARIO to owner-shape when unset and rejects unknown scenarios", () => {
    const def = runFake(["usage", "--json"]);
    expect(def.exitCode).toBe(0);
    const owner = parseJsonObjectOrThrow(def.stdout);
    const accounts = requireArray(owner.accounts, "owner-shape accounts");
    expect(accounts.length).toBe(20);
    const counts = new Map<string, number>();
    for (const entry of accounts) {
      const provider = requireObject(requireObject(entry, "entry").account, "account").provider;
      if (typeof provider === "string") {
        counts.set(provider, (counts.get(provider) ?? 0) + 1);
      }
    }
    expect(counts.size).toBe(13);
    expect(counts.get("claude")).toBe(4);
    expect(counts.get("codex")).toBe(3);
    expect(counts.get("openai-platform")).toBe(3);
    const spend = requireArray(owner.spend_priority, "spend_priority");
    expect(spend.length).toBeGreaterThan(0);
    const firstSpend = requireObject(spend[0], "first spend row");
    expect(requireArray(firstSpend.steps, "steps").length).toBeGreaterThanOrEqual(2);

    const unknown = runFake(["usage", "--json"], { FAKE_JACKIN_SCENARIO: "no-such-scenario" });
    expect(unknown.exitCode).toBe(2);
    expect(unknown.stderr).toContain("unknown scenario");

    const traversal = runFake(["usage", "--json"], { FAKE_JACKIN_SCENARIO: "../owner-shape" });
    expect(traversal.exitCode).toBe(2);
  });

  test("handles --version across valid scenarios and jackin-missing", () => {
    for (const scenario of ["owner-shape", "exit-4", "never-read", "refresh-timeout", "schema-2"]) {
      const res = runFake(["--version"], { FAKE_JACKIN_SCENARIO: scenario });
      expect(res.exitCode, scenario).toBe(0);
      expect(res.stdout, scenario).toBe("jackin 0.1.0 (50a6115a)\n");
      expect(res.stderr, scenario).toBe("");
    }

    const missing = runFake(["--version"], { FAKE_JACKIN_SCENARIO: "jackin-missing" });
    expect(missing.exitCode).toBe(127);
    expect(missing.stdout).toBe("");
    expect(missing.stderr).toBe("jackin: No such file or directory\n");
  });

  test("handles usage details --json, --account flag order, case-insensitive UUIDs, and unknown account errors", () => {
    const targetId = "10000014-0000-4000-8000-000000000014";
    for (const args of [
      ["usage", "details", "--json", "--account", targetId],
      ["usage", "--json", "details", "--account", targetId.toUpperCase()],
      ["usage", "--account", targetId, "details", "--json"],
      ["usage", "details", "--json", `--account=${targetId}`],
    ]) {
      const res = runFake(args, { FAKE_JACKIN_SCENARIO: "owner-shape" });
      expect(res.exitCode).toBe(0);
      const doc = parseJsonObjectOrThrow(res.stdout);
      const accounts = requireArray(doc.accounts, "filtered accounts");
      expect(accounts.length).toBe(1);
      const first = requireObject(accounts[0], "filtered account");
      expect(requireObject(first.account, "account").id).toBe(targetId);
      const usage = requireObject(first.usage, "usage");
      expect(isJsonObject(usage.period_spend)).toBe(true);
    }

    const missingAcct = runFake(
      ["usage", "details", "--json", "--account", "10000099-0000-4000-8000-000000000099"],
      { FAKE_JACKIN_SCENARIO: "owner-shape" },
    );
    expect(missingAcct.exitCode).toBe(2);
    expect(missingAcct.stdout).toBe("");
    expect(missingAcct.stderr).toBe("error: no matching usage account\n");

    const schema4 = runFake(["usage", "details", "--json", "--account", targetId], {
      FAKE_JACKIN_SCENARIO: "schema-4",
    });
    expect(schema4.exitCode).toBe(0);
    expect(parseJsonObjectOrThrow(schema4.stdout).schema).toBe(4);

    const schema2 = runFake(["usage", "details", "--json"], { FAKE_JACKIN_SCENARIO: "schema-2" });
    expect(schema2.exitCode).toBe(0);
    expect(parseJsonObjectOrThrow(schema2.stdout).schema).toBe(2);

    const exit4 = runFake(["usage", "details", "--json"], { FAKE_JACKIN_SCENARIO: "exit-4" });
    expect(exit4.exitCode).toBe(4);
    expect(requireArray(parseJsonObjectOrThrow(exit4.stdout).accounts, "exit-4 details").length).toBe(0);

    const neverRead = runFake(["usage", "details", "--json"], { FAKE_JACKIN_SCENARIO: "never-read" });
    expect(neverRead.exitCode).toBe(4);
    expect(requireArray(parseJsonObjectOrThrow(neverRead.stdout).accounts, "never-read details").length).toBe(2);

    const missing = runFake(["usage", "details", "--json"], { FAKE_JACKIN_SCENARIO: "jackin-missing" });
    expect(missing.exitCode).toBe(127);
    expect(missing.stdout).toBe("");
    expect(missing.stderr).toBe("jackin: No such file or directory\n");
  });

  test("validates huge-details payload size (>280 KB, <8 MB), 365-day history, and activity as_of parity", () => {
    const res = runFake(["usage", "details", "--json"], { FAKE_JACKIN_SCENARIO: "huge-details" });
    expect(res.exitCode).toBe(0);
    const byteLength = Buffer.byteLength(res.stdout, "utf8");
    expect(byteLength).toBeGreaterThan(280 * 1024);
    expect(byteLength).toBeLessThan(8 * 1024 * 1024);

    const doc = parseJsonObjectOrThrow(res.stdout);
    const accounts = requireArray(doc.accounts, "huge-details accounts");
    expect(accounts.length).toBe(2);

    const first = requireObject(accounts[0], "first account");
    const firstUsage = requireObject(first.usage, "first usage");
    const history = requireObject(firstUsage.history, "history");
    const countsDays = requireObject(requireObject(history.counts, "counts").days, "counts.days");
    expect(Object.keys(countsDays).length).toBe(365);
    expect(isJsonObject(history.ranges)).toBe(true);
    expect(requireArray(firstUsage.resets, "resets").length).toBeGreaterThan(0);
    expect(requireArray(first.details, "first details").length).toBeGreaterThan(365);

    const second = requireObject(accounts[1], "second account");
    const secondUsage = requireObject(second.usage, "second usage");
    const activity = requireObject(secondUsage.activity, "activity");
    const generatedAt = doc.generated_at;
    expect(typeof generatedAt).toBe("number");
    if (typeof generatedAt === "number") {
      const utcDate = new Date(generatedAt * 1000).toISOString().slice(0, 10);
      expect(activity.as_of).toBe(utcDate);
    }
    const activityDays = requireObject(activity.days, "activity.days");
    expect(Object.keys(activityDays).length).toBe(365);
    expect(isJsonObject(activity.yesterday)).toBe(true);
    expect(isJsonObject(activity.prior30Days)).toBe(true);
    expect(requireArray(second.details, "second details").length).toBeGreaterThan(365);
  });

  test("verifies scenario-specific fields for failed-auth, browser-not-connected, rolled-over, unknown-provider-kind, and long-emails-340pt", () => {
    const failedAuth = parseJsonObjectOrThrow(
      runFake(["usage", "--json"], { FAKE_JACKIN_SCENARIO: "failed-auth" }).stdout,
    );
    const failedAccounts = requireArray(failedAuth.accounts, "failed-auth accounts");
    expect(failedAccounts.length).toBe(2);
    const failedOne = requireObject(failedAccounts[0], "failed-auth[0]");
    const failedTwo = requireObject(failedAccounts[1], "failed-auth[1]");
    expect(requireObject(failedOne.outcome, "outcome").kind).toBe("authentication");
    expect(requireObject(failedOne.outcome, "outcome").recovery).toBe("reconnect");
    expect(isJsonObject(failedOne.usage)).toBe(true);
    expect(failedTwo.usage).toBeNull();

    const browser = parseJsonObjectOrThrow(
      runFake(["usage", "--json"], { FAKE_JACKIN_SCENARIO: "browser-not-connected" }).stdout,
    );
    const browserAccounts = requireArray(browser.accounts, "browser accounts");
    expect(browserAccounts.length).toBe(2);
    expect(requireObject(browserAccounts[0], "browser[0]").acquisition).toBe("browser_capture");
    expect(requireObject(requireObject(browserAccounts[0], "browser[0]").outcome, "outcome").reason).toBe(
      "browser_not_connected",
    );
    expect(requireObject(requireObject(browserAccounts[1], "browser[1]").outcome, "outcome").recovery).toBe(
      "recapture",
    );

    const rolled = parseJsonObjectOrThrow(
      runFake(["usage", "--json"], { FAKE_JACKIN_SCENARIO: "rolled-over" }).stdout,
    );
    const rolledAccount = requireObject(requireArray(rolled.accounts, "rolled")[0], "rolled[0]");
    const rolledResources = requireObject(requireObject(rolledAccount.usage, "usage").resources, "resources");
    const session = requireObject(rolledResources.session, "session");
    expect(session.rolled_over).toBe(true);
    expect(typeof session.used === "number" && session.used > 0).toBe(true);
    expect(typeof session.starts_at).toBe("number");
    expect(typeof session.resets_at).toBe("number");
    expect(requireObject(rolledResources.weekly, "weekly").rolled_over).toBeUndefined();

    const unknown = parseJsonObjectOrThrow(
      runFake(["usage", "--json"], { FAKE_JACKIN_SCENARIO: "unknown-provider-kind" }).stdout,
    );
    const unknownProviders = requireArray(unknown.providers, "unknown providers");
    expect(unknownProviders.some((p) => isJsonObject(p) && p.id === "quantum-ai" && p.name === "Quantum AI")).toBe(true);
    const unknownAccounts = requireArray(unknown.accounts, "unknown accounts");
    expect(requireObject(unknownAccounts[0], "u[0]").acquisition).toBe("quantum_link");
    expect(requireObject(unknownAccounts[0], "u[0]").freshness).toBe("quantum_fresh");
    expect(requireObject(requireObject(unknownAccounts[0], "u[0]").outcome, "outcome").state).toBe("hovering");
    expect(
      requireObject(
        requireObject(requireObject(unknownAccounts[0], "u[0]").usage, "usage").resources,
        "resources",
      ).quantumPulse,
    ).toMatchObject({ kind: "quantum_burst" });
    expect(requireObject(requireObject(unknownAccounts[1], "u[1]").outcome, "outcome").reason).toBe("solar_flare");
    expect(requireObject(requireObject(unknownAccounts[2], "u[2]").outcome, "outcome").recovery).toBe("telepathy");

    const longEmails = parseJsonObjectOrThrow(
      runFake(["usage", "--json"], { FAKE_JACKIN_SCENARIO: "long-emails-340pt" }).stdout,
    );
    const longAccounts = requireArray(longEmails.accounts, "long-email accounts");
    const plansSeen = new Set<string | null>();
    for (const entry of longAccounts) {
      const acctObj = requireObject(entry, "long entry");
      const email = requireObject(acctObj.account, "account").email;
      expect(typeof email === "string" && email.length > 60 && email.endsWith("@example.invalid")).toBe(true);
      const plan = requireObject(acctObj.usage, "usage").plan;
      if (plan === null || typeof plan === "string") {
        plansSeen.add(plan);
      }
    }
    expect(plansSeen.has("SuperGrok Heavy")).toBe(true);
    expect(plansSeen.has("Google AI Ultra")).toBe(true);
    expect(plansSeen.has("Enterprise")).toBe(true);
    expect(plansSeen.has(null)).toBe(true);
  });

  test("honors real refresh-timeout delay and FAKE_JACKIN_DELAY_MS override", async () => {
    const cleanEnv: { [key: string]: string } = {};
    for (const [key, value] of Object.entries(process.env)) {
      if (value !== undefined && key !== "FAKE_JACKIN_SCENARIO" && key !== "FAKE_JACKIN_DELAY_MS") {
        cleanEnv[key] = value;
      }
    }

    const startReal = performance.now();
    const realChild = Bun.spawn({
      cmd: ["bun", "--no-env-file", "--config=/dev/null", "run", FAKE_JACKIN_PATH, "usage", "--json"],
      env: {
        ...cleanEnv,
        FAKE_JACKIN_SCENARIO: "refresh-timeout",
      },
      stdout: "pipe",
      stderr: "pipe",
    });
    try {
      await Bun.sleep(180);
      expect(realChild.exitCode).toBeNull();
      expect(performance.now() - startReal).toBeGreaterThan(150);
    } finally {
      if (realChild.exitCode === null) {
        realChild.kill("SIGTERM");
      }
      await realChild.exited;
    }

    const startOverride = performance.now();
    const child = Bun.spawn({
      cmd: ["bun", "--no-env-file", "--config=/dev/null", "run", FAKE_JACKIN_PATH, "usage", "--json"],
      env: {
        ...cleanEnv,
        FAKE_JACKIN_SCENARIO: "refresh-timeout",
        FAKE_JACKIN_DELAY_MS: "180",
      },
      stdout: "pipe",
      stderr: "pipe",
    });
    const exitCode = await child.exited;
    const elapsedMs = performance.now() - startOverride;
    const stdout = await new Response(child.stdout).text();
    expect(exitCode).toBe(0);
    expect(elapsedMs).toBeGreaterThan(150);
    expect(parseJsonObjectOrThrow(stdout).schema).toBe(3);

    const invalidDelay = runFake(["usage", "--json"], {
      FAKE_JACKIN_SCENARIO: "refresh-timeout",
      FAKE_JACKIN_DELAY_MS: "-1",
    });
    expect(invalidDelay.exitCode).toBe(2);
    expect(invalidDelay.stderr).toContain("FAKE_JACKIN_DELAY_MS");
  });

  test("rejects unsupported CLI invocations with exit code 2", () => {
    for (const args of [
      [],
      ["unknown"],
      ["usage"],
      ["usage", "details"],
      ["usage", "--json", "--bogus"],
      ["usage", "details", "--json", "--account"],
      ["usage", "details", "--json", "--bogus"],
      ["usage", "--json", "--account", "10000001-0000-4000-8000-000000000001"],
      ["--version", "--extra"],
    ]) {
      const res = runFake(args, { FAKE_JACKIN_SCENARIO: "owner-shape" });
      expect(res.exitCode, args.join(" ")).toBe(2);
      expect(res.stdout, args.join(" ")).toBe("");
      expect(res.stderr.length, args.join(" ")).toBeGreaterThan(0);
    }
  });
});
