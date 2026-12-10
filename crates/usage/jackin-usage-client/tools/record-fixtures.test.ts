// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { afterEach, beforeEach, expect, test } from "bun:test";
import {
  chmod,
  copyFile,
  lstat,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { parseWire } from "./record-fixtures.ts";

const SCRIPT = join(import.meta.dir, "record-fixtures.ts");
const SRC = join(import.meta.dir, "..", "src");
const WIRE = join(SRC, "wire.rs");
const REPO = join(import.meta.dir, "..", "..", "..", "..");
const TOKEN = ["s", "k"].join("") + "-" + "q".repeat(24);
const REAL_EMAIL = "jane.doe@corp-secret.test";
const REAL_LABEL = "Jane Doe Personal";
const ZERO_WIDTH = String.fromCharCode(0x200b);

let root = "";
let fixtures = "";

beforeEach(async () => {
  root = await mkdtemp(join(tmpdir(), "record-fixtures-test-"));
  fixtures = join(root, "tests", "fixtures");
  await mkdir(join(root, "tools"), { recursive: true });
  await mkdir(fixtures, { recursive: true });
  await mkdir(join(root, "src"), { recursive: true });
  await copyFile(SCRIPT, join(root, "tools", "record-fixtures.ts"));
  for (const name of ["wire.rs", "model.rs"]) {
    await copyFile(join(SRC, name), join(root, "src", name));
  }
});

afterEach(async () => {
  await rm(root, { recursive: true, force: true });
});

async function run(args: string[], env: Record<string, string> = {}) {
  const proc = Bun.spawn([process.execPath, join(root, "tools", "record-fixtures.ts"), ...args], {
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

type Doc = Record<string, unknown>;

function accountsLabelled(first: string, extra: Doc = {}): Doc[] {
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

function labelled(label: string, usage: Doc) {
  return { schema: 3, generated_at: 1, accounts: accountsLabelled(label, { usage }) };
}

function failed(message: string): Doc {
  return { outcome: { state: "failed", kind: "limitation", message, recovery: "retry_or_wait" } };
}

function documentWith(extra: Doc = {}, first: Doc = {}): Doc {
  return { schema: 3, generated_at: 1, accounts: accountsLabelled("default", first), ...extra };
}

async function writeFixture(name: string, doc: unknown) {
  await mkdir(join(fixtures, name, ".."), { recursive: true });
  await writeFile(join(fixtures, name), `${JSON.stringify(doc, null, 2)}\n`);
}

async function checkDoc(doc: unknown) {
  await writeFixture("leaky.json", doc);
  return run(["--check"]);
}

async function fakeBinary(document: unknown): Promise<string> {
  const fake = join(root, "fake-jackin");
  const data = join(root, "fake-output.json");
  await writeFile(data, JSON.stringify(document));
  await writeFile(fake, `#!/bin/sh\ncat '${data}'\n`);
  await chmod(fake, 0o755);
  return fake;
}

async function record(document: unknown, args: string[] = []) {
  const result = await run(args, { JACKIN_BIN: await fakeBinary(document) });
  const read = async (name: string) =>
    result.code === 0 ? await Bun.file(join(fixtures, name)).json() : undefined;
  return { ...result, snapshot: await read("snapshot.json"), read };
}

function messageOf(snapshot: { accounts: { outcome: { message?: string } }[] }, index = 0) {
  return snapshot.accounts[index]?.outcome.message;
}

test("check reports file, kind and line of a leaked token but never the value", async () => {
  const doc = documentWith({}, failed(TOKEN));
  const { stdout, stderr, code } = await checkDoc(doc);
  expect(code).toBe(1);
  expect(stderr).toContain("leaky.json: token-like string at line");
  expect(stderr + stdout).not.toContain(TOKEN);
});

test("check never prints leaked emails or non-placeholder labels", async () => {
  const doc = documentWith({}, failed(REAL_EMAIL));
  (doc.accounts as Doc[])[1] = accountsLabelled(REAL_LABEL)[0] as Doc;
  const { stdout, stderr, code } = await checkDoc(doc);
  expect(code).toBe(1);
  expect(stderr).toContain("leaky.json: real email at line");
  expect(stderr).toContain("leaky.json: string outside the allowlist at line");
  for (const secret of [REAL_EMAIL, REAL_LABEL]) {
    expect(stderr + stdout).not.toContain(secret);
  }
});

test("check reports the line of each occurrence of a repeated leaked value", async () => {
  await writeFile(
    join(fixtures, "leaky.json"),
    `${JSON.stringify({ schema: 3, summary: { a: REAL_EMAIL, filler: 1, b: REAL_EMAIL } }, null, 2)}\n`,
  );
  const { stderr, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("leaky.json: real email at line 4");
  expect(stderr).toContain("leaky.json: real email at line 6");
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

test("a failed check on sanitised output leaves no fixture files behind", async () => {
  const { stdout, stderr, code } = await record({ ...documentWith(), schema: 4 });
  expect(code).toBe(1);
  expect(stderr).toContain("schema is not 3");
  expect(stdout).not.toContain("wrote ");
  expect(await readdir(fixtures)).toEqual([]);
});

const FREE_TEXT = {
  recommendation: "Jane Doe's workspace was suspended",
  path: "Credentials stored at /Users/janedoe/Library/Caches/x",
  offer: "Acme Corp Promo",
};

function spendRow(recommendation: string): Doc {
  return {
    rank: 1,
    account_id: "00000000-0000-4000-8000-000000000001",
    route: "running_client",
    urgency: "urgent_now",
    kind: "quota_window",
    recommendation,
    steps: [{ kind: "quota_window", recommendation }],
  };
}

function offerUsage(label: string, detail: string): Doc {
  return {
    usage: { resources: { freeTrial: { kind: "offer", state: "eligible", label, detail } } },
  };
}

test("F1: check flags free text in recommendations, offer labels and details", async () => {
  const doc = documentWith(
    { spend_priority: [spendRow(FREE_TEXT.recommendation)] },
    offerUsage(FREE_TEXT.offer, FREE_TEXT.path),
  );
  const { stderr, stdout, code } = await checkDoc(doc);
  expect(code).toBe(1);
  expect(stderr.match(/string outside the allowlist/g)?.length).toBeGreaterThanOrEqual(4);
  for (const text of Object.values(FREE_TEXT)) expect(stderr + stdout).not.toContain(text);
});

test("F1: recording replaces free text with placeholders and passes its own check", async () => {
  const document = documentWith(
    { spend_priority: [spendRow(FREE_TEXT.recommendation)] },
    { ...offerUsage(FREE_TEXT.offer, FREE_TEXT.path), ...failed(FREE_TEXT.path) },
  );
  const { stderr, code, read } = await record(document);
  expect(stderr).toBe("");
  expect(code).toBe(0);
  const written = JSON.stringify(await read("snapshot.json"));
  for (const text of Object.values(FREE_TEXT)) expect(written).not.toContain(text);
  const snapshot = await read("snapshot.json");
  expect(snapshot.spend_priority[0].recommendation).toMatch(/^text-\d+$/);
  expect(snapshot.spend_priority[0].steps[0].recommendation).toBe(
    snapshot.spend_priority[0].recommendation,
  );
  expect(snapshot.accounts[0].usage.resources.freeTrial).toMatchObject({
    kind: "offer",
    state: "eligible",
    label: expect.stringMatching(/^text-\d+$/),
    detail: expect.stringMatching(/^text-\d+$/),
  });
  expect(await run(["--check"])).toMatchObject({ code: 0 });
});

const EMAIL_SHAPES = [
  "jané@corp.test",
  "jane/user1@example.com",
  "o'user1@example.com",
  "a_b@x_y.test",
  "ｊane＠corp.test",
  `jane${ZERO_WIDTH}@corp.test`,
];

test("F2: check flags every email shape of the review and prints none", async () => {
  for (const email of EMAIL_SHAPES) {
    const { stderr, stdout, code } = await checkDoc(documentWith({}, failed(email)));
    expect(code).toBe(1);
    expect(stderr).toContain("leaky.json: real email at line");
    expect(stderr + stdout).not.toContain(email);
  }
});

test("F2: an email as a map key or a label is replaced, not kept", async () => {
  const usage = { resources: { [REAL_EMAIL]: { kind: "quota" } } };
  const { code, snapshot } = await record({
    ...documentWith({}, { usage }),
    accounts: accountsLabelled("jané@corp.test", { usage }),
  });
  expect(code).toBe(0);
  expect(snapshot.accounts[0].account.label).toBe("user1@example.com");
  expect(Object.keys(snapshot.accounts[0].usage.resources)).toEqual(["key-1"]);
});

test("F3: the required repository-steps check runs bun test and the fixture check", async () => {
  const mise = Bun.TOML.parse(await readFile(join(REPO, "mise.toml"), "utf8")) as {
    tasks: Record<string, { run?: string | string[]; depends?: string[] }>;
  };
  const steps = mise.tasks["check:repository-steps"];
  const reached = [steps, ...(steps?.depends ?? []).map((name) => mise.tasks[name])];
  const commands = reached.flatMap((task) => [task?.run ?? []].flat()).join("\n");
  expect(commands).toContain("bun test");
  expect(commands).toContain("record-fixtures.ts --check");
  const velnor = Bun.TOML.parse(await readFile(join(REPO, ".velnor", "rust-ci.toml"), "utf8")) as {
    lint: { task?: string; tools?: string[] }[];
  };
  const lint = velnor.lint.find((entry) => entry.task === "check:repository-steps");
  expect(lint?.tools).toContain("bun");
});

test("F4: a label as a totals key and a protocol-named string are replaced", async () => {
  const usage = {
    history: { ranges: { last30: { totals: { [REAL_LABEL]: 1 } } } },
  };
  const leaky = documentWith({}, { usage });
  (leaky.accounts as Doc[])[1] = {
    ...accountsLabelled("default")[1],
    outcome: { state: "skipped", reason: REAL_LABEL },
  };
  const { stderr, stdout, code } = await checkDoc(leaky);
  expect(code).toBe(1);
  expect((stderr.match(/string outside the allowlist/g) ?? []).length).toBeGreaterThanOrEqual(2);
  expect(stderr + stdout).not.toContain(REAL_LABEL);
  await rm(join(fixtures, "leaky.json"));
  const recorded = await record(leaky);
  expect(recorded.code).toBe(0);
  const written = JSON.stringify(recorded.snapshot);
  expect(written).not.toContain(REAL_LABEL);
  const [second] = recorded.snapshot.accounts.slice(1);
  expect(second.outcome.reason).toMatch(/^text-\d+$/);
  expect(Object.keys(recorded.snapshot.accounts[0].usage.history.ranges.last30.totals)).toEqual([
    "key-1",
  ]);
});

const TOKEN_SHAPES = [
  `sk${ZERO_WIDTH}-${"q".repeat(24)}`,
  "a".repeat(31),
  ["eyJhbGci", "eyJzdWIi", "c2lnbmF0dXJl"].join("."),
  "4".repeat(16),
  `${"4".repeat(4)} ${"1".repeat(4)} ${"1".repeat(4)} ${"1".repeat(4)}`,
];

test("F5: check flags token shapes that evaded the regex and prints none", async () => {
  for (const token of TOKEN_SHAPES) {
    const { stderr, stdout, code } = await checkDoc(documentWith({}, failed(token)));
    expect(code).toBe(1);
    expect(stderr).toContain("leaky.json:");
    expect(stderr + stdout).not.toContain(token);
  }
});

test("F5: recording replaces token shapes", async () => {
  for (const token of TOKEN_SHAPES) {
    const { code, snapshot } = await record(documentWith({}, failed(token)));
    expect(code).toBe(0);
    expect(messageOf(snapshot)).toMatch(/^text-\d+$/);
    expect(JSON.stringify(snapshot)).not.toContain(token);
  }
});

test("F6: a label of ok cannot corrupt free text, and case or accent variants are replaced", async () => {
  const messages = ["Book it, ok to retry", "JANE DOE PERSONAL", "Zoë"];
  const accounts = accountsLabelled("ok");
  accounts.forEach((account, index) => {
    if (index > 0) Object.assign(account, failed(messages[index] ?? ""));
  });
  accounts[0] = { ...accounts[0], ...failed(messages[0] ?? "") };
  const { code, snapshot } = await record({ schema: 3, generated_at: 1, accounts });
  expect(code).toBe(0);
  expect(snapshot.accounts[0].account.label).toBe("account-1");
  expect(snapshot.accounts[0].outcome.state).toBe("failed");
  for (const index of [0, 1, 2]) expect(messageOf(snapshot, index)).toMatch(/^text-\d+$/);
  expect(JSON.stringify(snapshot)).not.toContain("account-1 it");
  expect(JSON.stringify(snapshot)).not.toContain("Zoë");
});

test("F7: check scans nested directories and rejects stray, upper-case and symlinked files", async () => {
  const clean = documentWith();
  const outside = join(root, "outside.json");
  await writeFile(outside, JSON.stringify(clean));
  await writeFixture("ok.json", clean);
  expect((await run(["--check"])).code).toBe(0);

  await writeFixture("deep/er/leaky.json", documentWith({}, failed(REAL_EMAIL)));
  const nested = await run(["--check"]);
  expect(nested.code).toBe(1);
  expect(nested.stderr).toContain("deep/er/leaky.json: real email at line");
  await rm(join(fixtures, "deep"), { recursive: true });

  await writeFile(join(fixtures, "notes.txt"), REAL_EMAIL);
  await writeFile(join(fixtures, "UPPER.JSON"), REAL_EMAIL);
  await symlink(outside, join(fixtures, "link.json"));
  const stray = await run(["--check"]);
  expect(stray.code).toBe(1);
  expect(stray.stderr).toContain("notes.txt: not a .json file");
  expect(stray.stderr).toContain("UPPER.JSON: not a .json file");
  expect(stray.stderr).toContain("link.json: symlink");
  expect(stray.stderr + stray.stdout).not.toContain(REAL_EMAIL);
});

test("F8: a planted symlink at the temp name or the target never writes outside the fixtures", async () => {
  const outside = join(root, "outside.txt");
  for (const link of ["snapshot.json.tmp", "snapshot.json"]) {
    await rm(fixtures, { recursive: true, force: true });
    await mkdir(fixtures, { recursive: true });
    await writeFile(outside, "untouched");
    await symlink(outside, join(fixtures, link));
    const { code } = await record(documentWith());
    expect(await readFile(outside, "utf8")).toBe("untouched");
    expect(code).toBe(1);
    expect((await lstat(join(fixtures, link))).isSymbolicLink()).toBe(true);
    expect((await readdir(fixtures)).filter((n) => n.startsWith(".recording-"))).toEqual([]);
  }
});

test("F8: a stale staging directory from a crashed run is removed by the next recording", async () => {
  await mkdir(join(fixtures, ".recording-stale"));
  await writeFile(join(fixtures, ".recording-stale", "snapshot.json"), "{}");
  const { code } = await record(documentWith());
  expect(code).toBe(0);
  expect((await readdir(fixtures)).filter((n) => n.startsWith(".recording-"))).toEqual([]);
});

function withExtraAccount(): Doc {
  const [first] = accountsLabelled("default");
  const extra = {
    ...first,
    account: { ...(first?.account as Doc), id: "00000000-0000-4000-8000-000000000009" },
  };
  return { ...documentWith(), accounts: [...accountsLabelled("default"), extra] };
}

test("F9: recording refuses a changed account count unless the flag is given", async () => {
  expect((await record(documentWith())).code).toBe(0);
  const before = await readFile(join(fixtures, "snapshot.json"), "utf8");
  const refused = await record(withExtraAccount());
  expect(refused.code).toBe(1);
  expect(refused.stderr).toContain("--allow-profile-change");
  expect(await readFile(join(fixtures, "snapshot.json"), "utf8")).toBe(before);
  const allowed = await record(withExtraAccount(), ["--allow-profile-change"]);
  expect(allowed.code).toBe(0);
  expect(allowed.snapshot.accounts.length).toBe(4);
});

test("F9: --help documents the regeneration procedure and the pinned profile", async () => {
  const { stdout, code } = await run(["--help"]);
  expect(code).toBe(0);
  expect(stdout).toContain("--allow-profile-change");
  expect(stdout).toContain("20 accounts");
  expect(stdout).toContain("JACKIN_BIN");
});

test("an unknown argument exits 2 with the usage", async () => {
  const { stderr, code } = await run(["--bogus"]);
  expect(code).toBe(2);
  expect(stderr).toContain("usage:");
});

test("an account label equal to a schema key renames the label, not the key", async () => {
  const usage = { resources: { "prepaidCredits/usage": { kind: "amount" } } };
  const { stderr, code, snapshot } = await record(labelled("usage", usage));
  expect(stderr).toBe("");
  expect(code).toBe(0);
  const [first] = snapshot.accounts;
  expect(first.account.label).toBe("account-1");
  expect(Object.keys(first)).toEqual(["account", "outcome", "usage"]);
  expect(Object.keys(first.usage.resources)).toEqual(["key-1"]);
});

const HISTORY = {
  ranges: {
    last30: {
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
  const { stderr, code, snapshot } = await record(labelled("credits", usage));
  expect(stderr).toBe("");
  expect(code).toBe(0);
  const [first] = snapshot.accounts;
  expect(first.account.label).toBe("account-1");
  expect(Object.keys(first.usage.history)).toEqual(["ranges", "credits"]);
  const range = first.usage.history.ranges.last30;
  expect(Object.keys(range.totals)).toEqual(["credits", "turns", "tokens", "spend"]);
  expect(Object.keys(range.by_model)).toEqual(["key-1"]);
  expect(Object.keys(range.by_model["key-1"])).toEqual(["credits", "tokens"]);
  expect(Object.keys(first.usage.history.credits.days["2026-01-01"].totals)).toEqual(["credits"]);
  expect(Object.keys(first.usage.period_spend.today)).toEqual(["credits", "spend"]);
});

test("a model name that equals an account label is renamed while its metric keys survive", async () => {
  const usage = { history: { ranges: { last30: { by_model: { credits: { credits: 1 } } } } } };
  const { code, snapshot } = await record(labelled("credits", usage));
  expect(code).toBe(0);
  expect(snapshot.accounts[0].usage.history.ranges.last30.by_model).toEqual({
    "key-1": { credits: 1 },
  });
});

for (const label of ["ok", "claude", "failed", "kind"]) {
  test(`an account labelled ${label} keeps every protocol value`, async () => {
    const accounts: Doc[] = accountsLabelled(label);
    accounts[1] = {
      ...(accounts[1] as object),
      outcome: {
        state: "failed",
        kind: "failed",
        message: `${label} stopped`,
        recovery: "retry_or_wait",
      },
    };
    const { code, snapshot } = await record({ schema: 3, generated_at: 1, accounts });
    expect(code).toBe(0);
    expect(snapshot.accounts[0].account.label).toBe("account-1");
    expect(snapshot.accounts[0].account.provider).toBe("claude");
    expect(snapshot.accounts[0].outcome).toEqual({ state: "ok" });
    expect(snapshot.accounts[1].outcome.state).toBe("failed");
    expect(snapshot.accounts[1].outcome.kind).toMatch(/^text-\d+$/);
    expect(messageOf(snapshot, 1)).toMatch(/^text-\d+$/);
    expect(snapshot.accounts[1].outcome.recovery).toBe("retry_or_wait");
  });
}

test("an account labelled with an example.com address gets a numbered placeholder", async () => {
  const { stderr, code, snapshot } = await record({
    schema: 3,
    generated_at: 1,
    accounts: accountsLabelled("work@example.com"),
  });
  expect(stderr).toBe("");
  expect(code).toBe(0);
  expect(snapshot.accounts[0].account.label).toBe("user1@example.com");
});

test("recording what was recorded changes nothing", async () => {
  const usage = { resources: {}, history: HISTORY, plan: "Ultra" };
  const first = await record({
    ...labelled("Jane Doe", usage),
    spend_priority: [spendRow(FREE_TEXT.recommendation)],
  });
  expect(first.code).toBe(0);
  const names = ["snapshot.json", "evolved.json", "refresh.json"];
  const before = await Promise.all(names.map((n) => readFile(join(fixtures, n), "utf8")));
  const again = await run([], { JACKIN_BIN: await fakeBinary(JSON.parse(before[0] ?? "{}")) });
  expect(again.code).toBe(0);
  const after = await Promise.all(names.map((n) => readFile(join(fixtures, n), "utf8")));
  expect(after).toEqual(before);
});

test("the evolved fixture marks the first spend row with a route and urgency this client lacks", async () => {
  const row = {
    ...spendRow("text-1"),
    required_pct_per_hour: 1.5,
    pace_ratio: 2.5,
    steps: [{ kind: "quota_window" }],
  };
  const { code, read } = await record(documentWith({ spend_priority: [row] }));
  expect(code).toBe(0);
  const snapshot = await read("snapshot.json");
  const evolved = await read("evolved.json");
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

test("every failure kind of model.rs passes the check and an unlisted kind does not", async () => {
  const model = await Bun.file(join(SRC, "model.rs")).text();
  const block = /string_enum!\(FailureKind \{([\s\S]*?)\}\)/.exec(model)?.[1] ?? "";
  const kinds = [...block.matchAll(/=> "([^"]+)"/g)].map((m) => m[1] ?? "");
  expect(kinds.length).toBeGreaterThan(3);
  for (const kind of kinds) {
    const doc = documentWith({}, { outcome: { state: "failed", kind, message: "text-1" } });
    expect((await checkDoc(doc)).code).toBe(0);
  }
  const unlisted = documentWith({}, { outcome: { state: "failed", kind: "unlisted_kind" } });
  expect((await checkDoc(unlisted)).code).toBe(1);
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
