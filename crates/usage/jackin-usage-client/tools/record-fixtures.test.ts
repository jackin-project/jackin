// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { afterEach, beforeEach, expect, test } from "bun:test";
import { chmod, copyFile, mkdir, mkdtemp, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { PROTOCOL_VALUE_FIELDS, parseWire } from "./record-fixtures.ts";

const SCRIPT = join(import.meta.dir, "record-fixtures.ts");
const WIRE = join(import.meta.dir, "..", "src", "wire.rs");
const TOKEN = ["s", "k"].join("") + "-" + "q".repeat(24);
const REAL_EMAIL = "jane.doe@corp-secret.test";
const REAL_LABEL = "Jane Doe Personal";

let root = "";
let fixtures = "";

beforeEach(async () => {
  root = await mkdtemp(join(tmpdir(), "record-fixtures-test-"));
  fixtures = join(root, "tests", "fixtures");
  await mkdir(join(root, "tools"), { recursive: true });
  await mkdir(fixtures, { recursive: true });
  await mkdir(join(root, "src"), { recursive: true });
  await copyFile(SCRIPT, join(root, "tools", "record-fixtures.ts"));
  await copyFile(WIRE, join(root, "src", "wire.rs"));
});

afterEach(async () => {
  await rm(root, { recursive: true, force: true });
});

async function run(args: string[], env: Record<string, string> = {}) {
  const proc = Bun.spawn(["bun", join(root, "tools", "record-fixtures.ts"), ...args], {
    env: { ...process.env, ...env },
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, code] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { stdout, stderr, code };
}

test("check reports file, kind and line of a leaked token but never the value", async () => {
  await writeFile(
    join(fixtures, "leaky.json"),
    `${JSON.stringify({ schema: 3, accounts: [], note: TOKEN }, null, 2)}\n`,
  );
  const { stdout, stderr, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("leaky.json: token-like string at line 4");
  expect(stderr + stdout).not.toContain(TOKEN);
});

test("check never prints leaked emails or non-placeholder labels", async () => {
  const doc = {
    schema: 3,
    accounts: [
      {
        account: {
          id: "00000000-0000-4000-8000-000000000001",
          provider: "claude",
          label: REAL_LABEL,
        },
      },
    ],
    contact: REAL_EMAIL,
  };
  await writeFile(join(fixtures, "leaky.json"), `${JSON.stringify(doc, null, 2)}\n`);
  const { stdout, stderr, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("leaky.json: real email at line");
  expect(stderr).toContain("leaky.json: account label is not a placeholder at line");
  for (const secret of [REAL_EMAIL, REAL_LABEL]) {
    expect(stderr + stdout).not.toContain(secret);
  }
});

test("a failed check on sanitised output leaves no fixture files behind", async () => {
  const fake = join(root, "fake-jackin");
  const accounts = [1, 2, 3].map((n) => ({
    account: {
      id: `00000000-0000-4000-8000-00000000000${n}`,
      provider: "claude",
      label: "default",
    },
    outcome: { state: "ok" },
  }));
  const document = JSON.stringify({ schema: 4, generated_at: 1, accounts });
  await writeFile(fake, `#!/bin/sh\necho '${document}'\n`);
  await chmod(fake, 0o755);
  const { stdout, stderr, code } = await run([], { JACKIN_BIN: fake });
  expect(code).toBe(1);
  expect(stderr).toContain("schema is not 3");
  expect(stdout).not.toContain("wrote ");
  expect(await readdir(fixtures)).toEqual([]);
});

test("check reports the line of each occurrence of a repeated leaked value", async () => {
  await writeFile(
    join(fixtures, "leaky.json"),
    `${JSON.stringify({ schema: 3, first: REAL_EMAIL, filler: 1, second: REAL_EMAIL }, null, 2)}\n`,
  );
  const { stderr, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("leaky.json: real email at line 3");
  expect(stderr).toContain("leaky.json: real email at line 5");
});

test("check on an invalid fixture with an unquoted identifier token prints a fixed message and no parser text", async () => {
  const leaked = "leakedIdentifierToken";
  await writeFile(join(fixtures, "broken.json"), `{"schema": 3, "note": ${leaked}}\n`);
  const { stdout, stderr, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("broken.json: not valid JSON");
  expect(stderr + stdout).not.toContain(leaked);
});

test("recording from a binary whose output holds an unquoted identifier token prints a fixed message and no parser text", async () => {
  const leaked = "leakedIdentifierToken";
  const fake = join(root, "fake-jackin");
  await writeFile(fake, `#!/bin/sh\necho '{"schema": 3, "note": ${leaked}}'\n`);
  await chmod(fake, 0o755);
  const { stdout, stderr, code } = await run([], { JACKIN_BIN: fake });
  expect(code).toBe(1);
  expect(stderr).toContain(`${fake}: output is not a JSON document`);
  expect(stderr + stdout).not.toContain(leaked);
  expect(await readdir(fixtures)).toEqual([]);
});

type Label = string;

function accountsLabelled(first: Label, extra: Record<string, unknown> = {}) {
  return [1, 2, 3].map((n) => ({
    account: {
      id: `00000000-0000-4000-8000-00000000000${n}`,
      provider: "claude",
      label: n === 1 ? first : "default",
    },
    outcome: { state: "ok" },
    ...(n === 1 ? extra : {}),
  }));
}

async function record(accounts: unknown[]) {
  const fake = join(root, "fake-jackin");
  const data = join(root, "fake-output.json");
  await writeFile(data, JSON.stringify({ schema: 3, generated_at: 1, accounts }));
  await writeFile(fake, `#!/bin/sh\ncat '${data}'\n`);
  await chmod(fake, 0o755);
  const result = await run([], { JACKIN_BIN: fake });
  const snapshot =
    result.code === 0 ? await Bun.file(join(fixtures, "snapshot.json")).json() : undefined;
  return { ...result, snapshot };
}

test("an account label equal to a schema key renames the label, not the key", async () => {
  const usage = { resources: { "prepaidCredits/usage": { kind: "amount" } } };
  const { stderr, code, snapshot } = await record(accountsLabelled("usage", { usage }));
  expect(stderr).toBe("");
  expect(code).toBe(0);
  const [first] = snapshot.accounts;
  expect(first.account.label).toBe("account-1");
  expect(Object.keys(first)).toEqual(["account", "outcome", "usage"]);
  expect(Object.keys(first.usage.resources)).toEqual(["prepaidCredits/account-1"]);
});

const HISTORY = {
  ranges: {
    "7d": {
      observedDays: 7,
      totals: { credits: 5, turns: 2, tokens: 9, spend: 1 },
      by_model: { "model-x": { credits: 1, tokens: 2 } },
    },
  },
  credits: { days: { "2026-01-01": { totals: { credits: 3 } } } },
};

test("an account labelled credits keeps the metric keys of totals and period spend", async () => {
  const usage = {
    resources: {},
    history: HISTORY,
    period_spend: { today: { credits: 1, spend: 2 } },
  };
  const { stderr, code, snapshot } = await record(accountsLabelled("credits", { usage }));
  expect(stderr).toBe("");
  expect(code).toBe(0);
  const [first] = snapshot.accounts;
  expect(first.account.label).toBe("account-1");
  expect(Object.keys(first.usage.history)).toEqual(["ranges", "credits"]);
  expect(Object.keys(first.usage.history.ranges["7d"].totals)).toEqual([
    "credits",
    "turns",
    "tokens",
    "spend",
  ]);
  expect(Object.keys(first.usage.history.ranges["7d"].by_model["model-x"])).toEqual([
    "credits",
    "tokens",
  ]);
  expect(Object.keys(first.usage.history.credits.days["2026-01-01"].totals)).toEqual(["credits"]);
  expect(Object.keys(first.usage.period_spend.today)).toEqual(["credits", "spend"]);
});

test("a model name that equals an account label is renamed while its metric keys survive", async () => {
  const usage = {
    history: { ranges: { "7d": { by_model: { credits: { credits: 1 } } } } },
  };
  const { code, snapshot } = await record(accountsLabelled("credits", { usage }));
  expect(code).toBe(0);
  const [first] = snapshot.accounts;
  expect(first.usage.history.ranges["7d"].by_model).toEqual({ "account-1": { credits: 1 } });
});

for (const label of ["ok", "claude", "failed", "kind"]) {
  test(`an account labelled ${label} keeps every protocol value`, async () => {
    const accounts: unknown[] = accountsLabelled(label);
    accounts[1] = {
      ...(accounts[1] as object),
      outcome: {
        state: "failed",
        kind: "failed",
        message: `${label} stopped`,
        recovery: "retry_or_wait",
      },
    };
    const { code, snapshot } = await record(accounts);
    expect(code).toBe(0);
    expect(snapshot.accounts[0].account.label).toBe("account-1");
    expect(snapshot.accounts[0].account.provider).toBe("claude");
    expect(snapshot.accounts[0].outcome).toEqual({ state: "ok" });
    expect(snapshot.accounts[1].outcome.state).toBe("failed");
    expect(snapshot.accounts[1].outcome.kind).toBe("failed");
    expect(snapshot.accounts[1].outcome.message).toBe("account-1 stopped");
    expect(snapshot.accounts[1].outcome.recovery).toBe("retry_or_wait");
  });
}

test("an account labelled with an example.com address keeps the placeholder it is given", async () => {
  const accounts: unknown[] = accountsLabelled("work@example.com");
  const { stderr, code, snapshot } = await record(accounts);
  expect(stderr).toBe("");
  expect(code).toBe(0);
  expect(snapshot.accounts[0].account.label).toBe("user1@example.com");
});

test("the evolved fixture marks the first spend row with a route and urgency this client lacks", async () => {
  const row = {
    rank: 1,
    account_id: "00000000-0000-4000-8000-000000000001",
    route: "running_client",
    urgency: "urgent_now",
    kind: "quota_window",
    required_pct_per_hour: 1.5,
    pace_ratio: 2.5,
    steps: [{ kind: "quota_window" }],
  };
  const fake = join(root, "fake-jackin");
  const data = join(root, "fake-output.json");
  const document = {
    schema: 3,
    generated_at: 1,
    accounts: accountsLabelled("default"),
    spend_priority: [row],
  };
  await writeFile(data, JSON.stringify(document));
  await writeFile(fake, `#!/bin/sh\ncat '${data}'\n`);
  await chmod(fake, 0o755);
  expect((await run([], { JACKIN_BIN: fake })).code).toBe(0);
  const snapshot = await Bun.file(join(fixtures, "snapshot.json")).json();
  const evolved = await Bun.file(join(fixtures, "evolved.json")).json();
  expect(snapshot.spend_priority[0]).toMatchObject({
    route: "running_client",
    urgency: "urgent_now",
  });
  expect(snapshot.spend_priority[0].required_pct_per_hour).toBe(1.5);
  expect(snapshot.spend_priority[0].pace_ratio).toBe(2.5);
  expect(evolved.spend_priority[0]).toMatchObject({
    route: "relay",
    urgency: "paused",
    kind: "teleport",
  });
  expect(evolved.spend_priority[0].required_pct_per_hour).toBe(1.5);
  expect(evolved.spend_priority[0].pace_ratio).toBe(2.5);
});

test("check finds a value hidden behind a duplicate key in the raw text", async () => {
  await writeFile(
    join(fixtures, "dup.json"),
    `{"schema": 3, "note": "${REAL_EMAIL}", "note": "harmless"}\n`,
  );
  const { stderr, stdout, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("dup.json: real email at line 1");
  expect(stderr + stdout).not.toContain(REAL_EMAIL);
});

test("the schema keys come from the serde names in wire.rs", async () => {
  const schema = parseWire(await Bun.file(WIRE).text());
  const names = (record: string): string[] => [...(schema.records.get(record)?.keys() ?? [])];
  expect(names("Range")).toEqual(["observedDays", "expectedDays", "totals", "by_model"]);
  expect(names("Reset")).toContain("expiresAt");
  expect(names("Reset")).toContain("givesBackWeekly");
  expect(names("PeriodSpend")).toEqual(["today", "thisWeek", "thisMonth"]);
  expect(names("Spend")).toEqual(
    expect.arrayContaining(["route", "urgency", "required_pct_per_hour", "pace_ratio"]),
  );
  expect(names("Outcome")).toEqual(expect.arrayContaining(["state", "kind", "reason", "retry_at"]));
  expect(names("Reading")).toEqual(
    expect.arrayContaining(["kind", "used", "expires_at", "rolled_over"]),
  );
  expect(names("$root")).toEqual(expect.arrayContaining(["schema", "generated_at", "accounts"]));
});

test("every protocol value field is a field of the wire schema", async () => {
  const schema = parseWire(await Bun.file(WIRE).text());
  const all = new Set([...schema.records.values()].flatMap((fields) => [...fields.keys()]));
  for (const name of PROTOCOL_VALUE_FIELDS) expect(all.has(name)).toBe(true);
});
