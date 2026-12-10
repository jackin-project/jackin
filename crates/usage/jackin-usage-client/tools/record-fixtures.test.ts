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
import * as tool from "./record-fixtures.ts";

const SCRIPT = join(import.meta.dir, "record-fixtures.ts");
const SRC = join(import.meta.dir, "..", "src");
const WIRE = join(SRC, "wire.rs");
const REPO = join(import.meta.dir, "..", "..", "..", "..");
const TOKEN = ["s", "k"].join("") + "-" + "q".repeat(24);
const REAL_EMAIL = "jane.doe@corp-secret.test";
const REAL_LABEL = "Jane Doe Personal";
const ZERO_WIDTH = String.fromCharCode(0x200b);
const SLOW = 60_000;
const GENERATED = 1_796_871_752;
const SHAPE = {
  account: /^account-[1-9]\d{0,3}$/,
  email: /^user[1-9]\d{0,3}@example\.com$/,
  key: /^key-[1-9]\d{0,3}$/,
  text: /^text-[1-9]\d{0,3}$/,
};

function onlyKey(value: object): string {
  const keys = Object.keys(value);
  expect(keys).toHaveLength(1);
  expect(keys[0]).toMatch(SHAPE.key);
  return keys[0] ?? "";
}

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
  return { schema: 3, generated_at: GENERATED, accounts: accountsLabelled(label, { usage }) };
}

function failed(message: string): Doc {
  return { outcome: { state: "failed", kind: "limitation", message, recovery: "retry_or_wait" } };
}

function documentWith(extra: Doc = {}, first: Doc = {}): Doc {
  return {
    schema: 3,
    generated_at: GENERATED,
    accounts: accountsLabelled("default", first),
    ...extra,
  };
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
  await writeFile(data, typeof document === "string" ? document : JSON.stringify(document));
  await writeFile(fake, `#!/bin/sh\ncat '${data}'\n`);
  await chmod(fake, 0o755);
  return fake;
}

const ALLOW = "--allow-profile-change";

async function record(document: unknown, args: string[] = []) {
  const result = await run(args, { JACKIN_BIN: await fakeBinary(document) });
  const read = async (name: string) =>
    result.code === 0 ? await Bun.file(join(fixtures, name)).json() : undefined;
  return { ...result, snapshot: await read("snapshot.json"), read };
}

function recordAllowing(document: unknown, args: string[] = []) {
  return record(document, args.includes(ALLOW) ? args : [ALLOW, ...args]);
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

test("check rejects a duplicate key and prints neither value", async () => {
  await writeFile(
    join(fixtures, "dup.json"),
    `{"schema": 3, "note": "${REAL_EMAIL}", "note": "harmless"}\n`,
  );
  const { stderr, stdout, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("dup.json: duplicate key at line 1");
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
  const { stdout, stderr, code } = await recordAllowing({ ...documentWith(), schema: 4 });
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
  const { stderr, code, read } = await recordAllowing(document);
  expect(stderr).toBe("");
  expect(code).toBe(0);
  const written = JSON.stringify(await read("snapshot.json"));
  for (const text of Object.values(FREE_TEXT)) expect(written).not.toContain(text);
  const snapshot = await read("snapshot.json");
  expect(snapshot.spend_priority[0].recommendation).toMatch(SHAPE.text);
  expect(snapshot.spend_priority[0].steps[0].recommendation).toBe(
    snapshot.spend_priority[0].recommendation,
  );
  expect(snapshot.accounts[0].usage.resources.freeTrial).toMatchObject({
    kind: "offer",
    state: "eligible",
    label: expect.stringMatching(SHAPE.text),
    detail: expect.stringMatching(SHAPE.text),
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
}, SLOW);

test("F2: an email as a map key or a label is replaced, not kept", async () => {
  const usage = { resources: { [REAL_EMAIL]: { kind: "quota" } } };
  const { code, snapshot } = await recordAllowing({
    ...documentWith({}, { usage }),
    accounts: accountsLabelled("jané@corp.test", { usage }),
  });
  expect(code).toBe(0);
  expect(snapshot.accounts[0].account.label).toMatch(SHAPE.email);
  onlyKey(snapshot.accounts[0].usage.resources);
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
  const recorded = await recordAllowing(leaky);
  expect(recorded.code).toBe(0);
  const written = JSON.stringify(recorded.snapshot);
  expect(written).not.toContain(REAL_LABEL);
  const [second] = recorded.snapshot.accounts.slice(1);
  expect(second.outcome.reason).toMatch(SHAPE.text);
  onlyKey(recorded.snapshot.accounts[0].usage.history.ranges.last30.totals);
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

test(
  "F5: recording replaces token shapes",
  async () => {
    for (const token of TOKEN_SHAPES) {
      const { code, snapshot } = await recordAllowing(documentWith({}, failed(token)));
      expect(code).toBe(0);
      expect(messageOf(snapshot)).toMatch(SHAPE.text);
      expect(JSON.stringify(snapshot)).not.toContain(token);
    }
  },
  SLOW,
);

test("F6: a label of ok cannot corrupt free text, and case or accent variants are replaced", async () => {
  const messages = ["Book it, ok to retry", "JANE DOE PERSONAL", "Zoë"];
  const accounts = accountsLabelled("ok");
  accounts.forEach((account, index) => {
    if (index > 0) Object.assign(account, failed(messages[index] ?? ""));
  });
  accounts[0] = { ...accounts[0], ...failed(messages[0] ?? "") };
  const { code, snapshot } = await recordAllowing({ schema: 3, generated_at: GENERATED, accounts });
  expect(code).toBe(0);
  expect(snapshot.accounts[0].account.label).toMatch(SHAPE.account);
  expect(snapshot.accounts[0].outcome.state).toBe("failed");
  for (const index of [0, 1, 2]) expect(messageOf(snapshot, index)).toMatch(SHAPE.text);
  expect(JSON.stringify(snapshot)).not.toMatch(/account-\d+ it/);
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
    const { code } = await recordAllowing(documentWith());
    expect(await readFile(outside, "utf8")).toBe("untouched");
    expect(code).toBe(1);
    expect((await lstat(join(fixtures, link))).isSymbolicLink()).toBe(true);
    expect((await readdir(fixtures)).filter((n) => n.startsWith(".recording-"))).toEqual([]);
  }
});

test("F8: a stale staging directory from a crashed run is removed by the next recording", async () => {
  await mkdir(join(fixtures, ".recording-stale"));
  await writeFile(join(fixtures, ".recording-stale", "snapshot.json"), "{}");
  const { code } = await recordAllowing(documentWith());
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
  expect((await recordAllowing(documentWith())).code).toBe(0);
  const before = await readFile(join(fixtures, "snapshot.json"), "utf8");
  const refused = await record(withExtraAccount());
  expect(refused.code).toBe(1);
  expect(refused.stderr).toContain("--allow-profile-change");
  expect(await readFile(join(fixtures, "snapshot.json"), "utf8")).toBe(before);
  const allowed = await recordAllowing(withExtraAccount(), ["--allow-profile-change"]);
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
  const { stderr, code, snapshot } = await recordAllowing(labelled("usage", usage));
  expect(stderr).toBe("");
  expect(code).toBe(0);
  const [first] = snapshot.accounts;
  expect(first.account.label).toMatch(SHAPE.account);
  expect(Object.keys(first)).toEqual(["account", "outcome", "usage"]);
  onlyKey(first.usage.resources);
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
  const { stderr, code, snapshot } = await recordAllowing(labelled("credits", usage));
  expect(stderr).toBe("");
  expect(code).toBe(0);
  const [first] = snapshot.accounts;
  expect(first.account.label).toMatch(SHAPE.account);
  expect(Object.keys(first.usage.history)).toEqual(["ranges", "credits"]);
  const range = first.usage.history.ranges.last30;
  expect(Object.keys(range.totals)).toEqual(["credits", "turns", "tokens", "spend"]);
  expect(Object.keys(range.by_model[onlyKey(range.by_model)])).toEqual(["credits", "tokens"]);
  expect(Object.keys(first.usage.history.credits.days["2026-01-01"].totals)).toEqual(["credits"]);
  expect(Object.keys(first.usage.period_spend.today)).toEqual(["credits", "spend"]);
});

test("a model name that equals an account label is renamed while its metric keys survive", async () => {
  const usage = { history: { ranges: { last30: { by_model: { credits: { credits: 1 } } } } } };
  const { code, snapshot } = await recordAllowing(labelled("credits", usage));
  expect(code).toBe(0);
  const byModel = snapshot.accounts[0].usage.history.ranges.last30.by_model;
  expect(byModel[onlyKey(byModel)]).toEqual({ credits: 1 });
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
    const { code, snapshot } = await recordAllowing({ schema: 3, generated_at: GENERATED, accounts });
    expect(code).toBe(0);
    expect(snapshot.accounts[0].account.label).toMatch(SHAPE.account);
    expect(snapshot.accounts[0].account.provider).toBe("claude");
    expect(snapshot.accounts[0].outcome).toEqual({ state: "ok" });
    expect(snapshot.accounts[1].outcome.state).toBe("failed");
    expect(snapshot.accounts[1].outcome.kind).toMatch(SHAPE.text);
    expect(messageOf(snapshot, 1)).toMatch(SHAPE.text);
    expect(snapshot.accounts[1].outcome.recovery).toBe("retry_or_wait");
  });
}

test("an account labelled with an example.com address gets a numbered placeholder", async () => {
  const { stderr, code, snapshot } = await recordAllowing({
    schema: 3,
    generated_at: GENERATED,
    accounts: accountsLabelled("work@example.com"),
  });
  expect(stderr).toBe("");
  expect(code).toBe(0);
  expect(snapshot.accounts[0].account.label).toMatch(SHAPE.email);
});

test("recording what was recorded changes nothing", async () => {
  const usage = { resources: {}, history: HISTORY, plan: "Ultra" };
  const first = await recordAllowing({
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
  const { code, read } = await recordAllowing(documentWith({ spend_priority: [row] }));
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
  const schema = tool.parseWire(await Bun.file(WIRE).text());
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

const CARD = Number("4".repeat(16));
const CARD_TEXT = String(CARD);

function credits(fields: Doc, extra: Doc = {}): Doc {
  return documentWith(
    {},
    { usage: { resources: { credits: { kind: "amount", ...fields } }, ...extra } },
  );
}

async function recordedCredits(fields: Doc) {
  const { code, stderr, read } = await recordAllowing(credits(fields));
  expect(stderr).toBe("");
  expect(code).toBe(0);
  const snapshot = await read("snapshot.json");
  return { snapshot, reading: snapshot.accounts[0].usage.resources.credits, read };
}

const PLANTED: [string, Doc][] = [
  ["an unknown key", credits({ region: CARD })],
  ["a text key", credits({ model: CARD })],
  ["usd", credits({ usd: CARD })],
  ["a Num field", credits({ used: CARD })],
  ["a timestamp", credits({ starts_at: CARD })],
  ["period spend", documentWith({}, { usage: { period_spend: { today: { spend: CARD } } } })],
  [
    "a total",
    documentWith({}, { usage: { history: { ranges: { last30: { totals: { turns: CARD } } } } } }),
  ],
  ["the generation time", documentWith({ generated_at: CARD })],
  ["a spend rank", documentWith({ spend_priority: [{ ...spendRow("text-1"), rank: CARD }] })],
  [
    "a catalog count",
    documentWith({ providers: [{ id: "claude", name: "Claude", account_count: CARD }] }),
  ],
];

test(
  "F-A: check flags a 16-digit number at every position and prints none",
  async () => {
    for (const [where, doc] of PLANTED) {
      const { stderr, stdout, code } = await checkDoc(doc);
      expect([where, code]).toEqual([where, 1]);
      expect(stderr).toMatch(/leaky\.json: number [a-z ]+ at line \d+/);
      expect(stderr + stdout).not.toContain(CARD_TEXT);
    }
  },
  SLOW,
);

const OUT_OF_DOMAIN: [string, Doc][] = [
  ["percent above 100", credits({ remaining_percent: 150 })],
  ["fraction above 1", credits({ utilization: 2 })],
  ["negative amount", credits({ used: -1 })],
  ["negative usd", credits({ usd: -0.5 })],
  ["timestamp before 2020", credits({ resets_at: 5 })],
  ["timestamp after 2100", credits({ resets_at: 99_999_999_999 })],
  ["fractional count", credits({ window_seconds: 1.5 })],
  ["exponent out of range", credits({ exponent: 40 })],
  ["boolean under a text key", credits({ unit: true })],
  ["boolean under a number key", credits({ used: false })],
  ["null under a required key", credits({ kind: null })],
  ["null under an extra key", credits({ region: null })],
  ["number under a string key", credits({ currency: 7 })],
];

test(
  "F-A: check flags every value outside the domain of its key",
  async () => {
    for (const [what, doc] of OUT_OF_DOMAIN) {
      const { code, stderr } = await checkDoc(doc);
      expect([what, code]).toEqual([what, 1]);
      expect(stderr).toContain("leaky.json:");
    }
  },
  SLOW,
);

test("F-A: check accepts values inside the domain of their keys", async () => {
  const doc = credits(
    {
      remaining_percent: 40,
      utilization: 0.5,
      used: 12.5,
      limit: "2000",
      usd: 406.72,
      exponent: 2,
      window_seconds: 18000,
      starts_at: 1_796_870_234,
      expires_at: [1_797_113_965, 1_798_264_252],
      rolled_over: true,
      remaining: null,
      resets_at: null,
    },
    {
      auto_renew: true,
      resets: [{ kind: "full", expiresAt: 1_797_113_965, remaining: 1, usable: true }],
    },
  );
  const { stderr, code } = await checkDoc(doc);
  expect(stderr).toBe("");
  expect(code).toBe(0);
});

const PACE = { required_pct_per_hour: 3.37, pace_ratio: 5.66 };

function paced(fields: Doc): Doc {
  return documentWith({ spend_priority: [{ ...spendRow("text-1"), ...fields }] });
}

test("F-3: every field keeps the digits jackin emits for it and no more", async () => {
  expect(await checkDoc(paced(PACE))).toMatchObject({ code: 0, stderr: "" });
  const bad: [string, Doc, string][] = [
    ["a third decimal of a round2 field", paced({ ...PACE, pace_ratio: 5.661 }), "too many digits"],
    ["a round2 field above its range", paced({ ...PACE, required_pct_per_hour: 1e7 }), "domain"],
    ["a five digit rank", paced({ rank: 12_345 }), "too many digits"],
    ["a long fraction", credits({ utilization: 0.1 + 0.2 }), "too many digits"],
    ["a long timestamp", credits({ resets_at: 1_796_870_234.5 }), "too many digits"],
  ];
  for (const [what, doc, kind] of bad) {
    const { stderr, code } = await checkDoc(doc);
    expect([what, code]).toEqual([what, 1]);
    expect([what, stderr]).toEqual([what, expect.stringContaining(kind)]);
  }
});

test("F-3: recording rounds a round2 field to 2 decimals and a ratio to 12 digits", async () => {
  const { snapshot } = await recordAllowing(paced({ required_pct_per_hour: 3.14159, pace_ratio: 5.6666 }));
  expect(snapshot.spend_priority[0]).toMatchObject({ required_pct_per_hour: 3.14, pace_ratio: 5.67 });
  const { reading } = await recordedCredits({ utilization: 1 / 3, remaining_percent: 100 / 3 });
  expect(reading).toMatchObject({ utilization: 0.333333333333, remaining_percent: 33.3333333333 });
});

test("F-4: check rejects any duplicate key, with the line of the second one", async () => {
  const text = [
    "{",
    '  "schema": 3,',
    '  "generated_at": 1796871752,',
    '  "summary": {',
    '    "total": 1,',
    '    "failed": 0,',
    '    "total": 1',
    "  }",
    "}",
    "",
  ].join("\n");
  await writeFile(join(fixtures, "dup.json"), text);
  const { stderr, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("dup.json: duplicate key at line 7");
});

test("F-4: a literal is checked against its own position, not against any role", async () => {
  const text = [
    "{",
    '  "schema": 3,',
    '  "generated_at": 1796871752,',
    '  "accounts": [',
    '    { "account": { "id": "00000000-0000-4000-8000-000000000001", "provider": "claude", "label": "default" },',
    '      "outcome": { "state": "ok" },',
    '      "usage": { "resources": { "credits": { "kind": "amount", "unit": "full" } } } }',
    "  ]",
    "}",
    "",
  ].join("\n");
  await writeFile(join(fixtures, "wrong-place.json"), text);
  const { stderr, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("wrong-place.json: string outside the allowlist at line 7");
});

test("F-6: a number written in exponent notation is reported at its own line", async () => {
  const text = [
    "{",
    '  "schema": 3,',
    '  "generated_at": 1796871752,',
    '  "summary": {',
    '    "total": 1E999,',
    '    "failed": 2.5e10',
    "  }",
    "}",
    "",
  ].join("\n");
  await writeFile(join(fixtures, "exp.json"), text);
  const { stderr, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("exp.json: number outside its domain at line 5");
  expect(stderr).toContain("exp.json: number outside its domain at line 6");
  expect(stderr).not.toContain("line unknown");
});

test("F-6: a recording logs how many numbers it rewrote and dropped, never which", async () => {
  const { stdout, code } = await recordAllowing(
    credits({ remaining_percent: 150, used: CARD, region: CARD, rank: 5 }),
  );
  expect(code).toBe(0);
  expect(stdout).toContain("rewrote 10 out-of-domain numbers, dropped 10 numbers outside the schema");
  for (const value of [CARD_TEXT, "150"]) expect(stdout).not.toContain(value);
  const clean = await recordAllowing(credits({ remaining_percent: 40 }));
  expect(clean.stdout).toContain("rewrote 0 out-of-domain numbers, dropped 0 numbers");
});

test("F-6: --help names the extra fields, the evolved.json numbers, the caps and the residual bound", async () => {
  const { stdout, code } = await run(["--help"]);
  expect(code).toBe(0);
  for (const phrase of [
    "oldest_reset_at and period_start are timestamps",
    "nested and",
    "shiny_new_field",
    "round2",
    "Residual bound",
    "up to 12 significant digits",
    "duplicate key",
    "details.json",
  ]) {
    expect(stdout).toContain(phrase);
  }
});

test("F-A: a number hidden behind a duplicate key is refused as a duplicate", async () => {
  await writeFile(
    join(fixtures, "dup.json"),
    `{"schema": 3, "generated_at": 1796871752, "region": ${CARD_TEXT}, "region": 1}\n`,
  );
  const { stderr, stdout, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("dup.json: duplicate key at line 1");
  expect(stderr + stdout).not.toContain(CARD_TEXT);
});

test("F-A: a number beyond the range of a double is found in the raw text", async () => {
  await writeFile(join(fixtures, "huge.json"), `{"schema": 3, "generated_at": 1e999}\n`);
  const { stderr, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("huge.json:");
});

test("F-A: recording drops a number outside the schema, resets one outside its domain, and keeps the rest", async () => {
  const { snapshot, reading, read } = await recordedCredits({
    region: CARD,
    model: 7,
    usd: CARD,
    used: CARD,
    remaining_percent: 150,
    utilization: 0.1 + 0.2,
    limit: 12.5,
    resets_at: 1_796_880_602,
    rolled_over: true,
    flag: true,
  });
  expect(Object.keys(reading)).not.toContain("region");
  expect(Object.keys(reading)).not.toContain("model");
  expect(Object.keys(reading)).not.toContain("flag");
  expect(reading).toMatchObject({
    usd: 0,
    used: 0,
    remaining_percent: 0,
    utilization: 0.3,
    limit: 12.5,
    resets_at: 1_796_880_602,
    rolled_over: true,
  });
  expect(JSON.stringify(snapshot)).not.toContain(CARD_TEXT);
  expect(await run(["--check"])).toMatchObject({ code: 0 });
  expect(JSON.stringify(await read("evolved.json"))).not.toContain(CARD_TEXT);
});

test(
  "F-A: recording a planted number at every position writes none of it and passes the check",
  async () => {
    for (const [where, doc] of PLANTED) {
      const { code, stderr } = await recordAllowing(doc, ["--allow-profile-change"]);
      expect([where, code, stderr]).toEqual([where, 0, ""]);
      expect(JSON.stringify(await Bun.file(join(fixtures, "snapshot.json")).json())).not.toContain(
        CARD_TEXT,
      );
      expect(await run(["--check"])).toMatchObject({ code: 0 });
    }
  },
  SLOW,
);

test("F-A: every numeric field of wire.rs has a domain, and a new one fails closed", async () => {
  const wire = await Bun.file(WIRE).text();
  expect(tool.unclassifiedNumbers(tool.parseWire(wire))).toEqual([]);
  const grown = wire.replace(
    "pub(crate) struct Summary {",
    "pub(crate) struct Summary {\n    pub(crate) weight: Option<u64>,",
  );
  expect(tool.unclassifiedNumbers(tool.parseWire(grown))).toEqual(["Summary.weight"]);
  expect(() => tool.buildRules(grown, "")).toThrow("Summary.weight");
});

const NINE = "4155551234";
const BEYOND: [string, Doc][] = [
  ["text", documentWith({}, failed(`text-${CARD_TEXT}`))],
  ["account label", { ...documentWith(), accounts: accountsLabelled(`account-${NINE}`) }],
  ["email label", { ...documentWith(), accounts: accountsLabelled(`user${NINE}@example.com`) }],
  ["project", credits({ project: `project-${NINE}` })],
  ["key", documentWith({}, { usage: { resources: { [`key-${NINE}`]: { kind: "amount" } } } })],
  [
    "uuid",
    {
      ...documentWith(),
      accounts: accountsLabelled("default").map((a, i) =>
        i === 0
          ? { ...a, account: { ...(a.account as Doc), id: "00000000-0000-4000-8000-411111111111" } }
          : a,
      ),
    },
  ],
  ["leading zero", documentWith({}, failed("text-01"))],
];

test(
  "F-B: check flags a placeholder with more digits than the tool issues",
  async () => {
    for (const [what, doc] of BEYOND) {
      const { stderr, stdout, code } = await checkDoc(doc);
      expect([what, code]).toEqual([what, 1]);
      expect(stderr + stdout).not.toContain(NINE);
    }
  },
  SLOW,
);

test(
  "F-B: recording replaces an over-long placeholder with one of the issued shape",
  async () => {
    for (const [what, doc] of BEYOND) {
      const { code, snapshot } = await recordAllowing(doc);
      expect([what, code]).toEqual([what, 0]);
      expect(JSON.stringify(snapshot)).not.toContain(NINE);
      expect(JSON.stringify(snapshot)).not.toContain("411111111111");
    }
  },
  SLOW,
);

test(
  "F-B: recording fails closed when a kind needs more placeholders than the grammar holds",
  async () => {
    const lines = Array.from({ length: 10_001 }, (_, n) => `line ${n}`);
    const { code, stderr } = await recordAllowing(documentWith({}, { details: lines }));
    expect(code).toBe(1);
    expect(stderr).toContain("more than 9999 distinct text values");
    expect(await readdir(fixtures)).toEqual([]);
  },
  SLOW,
);

test("F-C: a numeric string keeps at most 12 significant digits", async () => {
  const twelve = "123456789012";
  const fine = credits({ used: twelve, limit: "0.000000000001234", remaining: "12.50" });
  expect(await checkDoc(fine)).toMatchObject({ code: 0 });
  for (const text of ["371449635398431", "1234567890123", "1.23456789012345", "1e999"]) {
    const { stderr, stdout, code } = await checkDoc(credits({ used: text }));
    expect([text, code]).toEqual([text, 1]);
    expect(stderr + stdout).not.toContain(text);
  }
  await rm(join(fixtures, "leaky.json"));
  const { reading } = await recordedCredits({ used: "371449635398431", limit: twelve });
  expect(reading.used).toBe("0");
  expect(reading.limit).toBe(twelve);
});

function profile(change: string): Doc {
  const accounts = accountsLabelled("default");
  if (change === "providers") {
    accounts[1] = {
      ...(accounts[1] as Doc),
      account: { ...((accounts[1] as Doc).account as Doc), provider: "codex" },
    };
  }
  const extra: Doc = {};
  if (change === "spend") extra.spend_priority = [spendRow("text-1")];
  const first: Doc =
    change === "resets"
      ? { usage: { resets: [{ kind: "full", expiresAt: 1_797_113_965, remaining: 1 }] } }
      : {};
  accounts[0] = { ...(accounts[0] as Doc), ...first };
  return { schema: 3, generated_at: GENERATED, accounts, ...extra };
}

test(
  "F-D: recording refuses a changed profile shape unless the flag is given",
  async () => {
    for (const change of ["providers", "spend", "resets"]) {
      await rm(fixtures, { recursive: true, force: true });
      await mkdir(fixtures, { recursive: true });
      expect((await recordAllowing(profile("same"))).code).toBe(0);
      const before = await readFile(join(fixtures, "snapshot.json"), "utf8");
      const refused = await record(profile(change));
      expect([change, refused.code]).toEqual([change, 1]);
      expect(refused.stderr).toContain("--allow-profile-change");
      expect(await readFile(join(fixtures, "snapshot.json"), "utf8")).toBe(before);
      const allowed = await recordAllowing(profile(change), ["--allow-profile-change"]);
      expect([change, allowed.code]).toEqual([change, 0]);
    }
  },
  SLOW,
);

const RESET_LINES = [
  "Reset 1 · full · Ready · expires 2026-12-12T22:19:25Z",
  "Reset 2 · weekly · Ready",
  "Reset 12345 · full · Ready",
  "Reset 1 · bogus · Ready",
  "Ready",
];

test("F-E: a reset line keeps its number and kind and replaces the rest", async () => {
  const { code, snapshot } = await recordAllowing(documentWith({}, { details: RESET_LINES }));
  expect(code).toBe(0);
  const lines: string[] = snapshot.accounts[0].details;
  expect(lines[0]).toMatch(/^Reset 1 · full · text-[1-9]\d{0,3}$/);
  expect(lines[1]).toMatch(/^Reset 2 · weekly · text-[1-9]\d{0,3}$/);
  for (const line of lines.slice(2)) expect(line).toMatch(SHAPE.text);
  expect(JSON.stringify(snapshot)).not.toContain("Ready");
  expect(await run(["--check"])).toMatchObject({ code: 0 });
});

test("F-E: check flags a reset line whose rest is not a placeholder or whose prefix is not valid", async () => {
  const bad = [
    "Reset 1 · full · Ready",
    "Reset 12345 · full · text-1",
    "Reset 1 · bogus · text-1",
    "Reset 1 · limitation · text-1",
  ];
  for (const line of bad) {
    const { code } = await checkDoc(documentWith({}, { details: [line] }));
    expect([line, code]).toEqual([line, 1]);
  }
  expect(await checkDoc(documentWith({}, { details: ["Reset 1 · full · text-1"] }))).toMatchObject({
    code: 0,
  });
});

test("F-G: equal raw values share a placeholder, distinct ones differ, whatever the numbering", async () => {
  const accounts = accountsLabelled("default");
  const words = ["alpha stopped", "alpha stopped", "beta stopped"];
  accounts.forEach((account, index) => Object.assign(account, failed(words[index] ?? "")));
  const { code, snapshot } = await recordAllowing({ schema: 3, generated_at: GENERATED, accounts });
  expect(code).toBe(0);
  const [a, b, c] = [0, 1, 2].map((index) => messageOf(snapshot, index));
  for (const message of [a, b, c]) expect(message).toMatch(SHAPE.text);
  expect(a).toBe(b);
  expect(a).not.toBe(c);
});

test("F-H: an enum is read up to its own closing brace, however it is indented", async () => {
  const source = [
    "mod inner {",
    "    pub(crate) enum First {",
    "        One,",
    "        Two { x: u8 },",
    '        #[serde(rename = "x")]',
    "        ThreeParts(Vec<u8>),",
    "    }",
    "}",
    "pub(crate) enum Second {",
    "    Other,",
    "}",
  ].join("\n");
  const enums = tool.parseEnums(source, "");
  expect([...(enums.get("First") ?? [])]).toEqual(["one", "two", "three_parts"]);
  expect([...(enums.get("Second") ?? [])]).toEqual(["other"]);
  const real = tool.parseEnums(await Bun.file(WIRE).text(), "");
  expect([...(real.get("Outcome") ?? [])]).toEqual(["ok", "failed", "skipped"]);
});

const FUTURE_TOKEN = ["satellite", "uplink"].join("_");

function acquiring(token: string): Doc {
  return documentWith({}, { acquisition: token });
}

test(
  "F-I: a constructed value is allowed only in the derived file that holds it",
  async () => {
    const doc = acquiring(FUTURE_TOKEN);
    expect((await checkDoc(doc)).code).toBe(1);
    await rm(join(fixtures, "leaky.json"));
    await writeFixture("evolved.json", doc);
    expect((await run(["--check"])).code).toBe(0);
    await rm(join(fixtures, "evolved.json"));
    await writeFixture("deep/evolved.json", doc);
    expect((await run(["--check"])).code).toBe(1);
    await rm(join(fixtures, "deep"), { recursive: true });
    await writeFixture("evolved.json", acquiring("Acme Corp Promo"));
    const leak = await run(["--check"]);
    expect(leak.code).toBe(1);
    expect(leak.stderr + leak.stdout).not.toContain("Acme");
    await writeFixture("evolved.json", documentWith({}, credits({ region: CARD })));
    expect((await run(["--check"])).code).toBe(1);
  },
  SLOW,
);

test("F-I: the production vocabulary holds no constructed value", async () => {
  const wire = await Bun.file(WIRE).text();
  const model = await Bun.file(join(SRC, "model.rs")).text();
  const base = tool.buildRules(wire, model);
  const later = tool.rulesFor(base, "evolved.json");
  expect(base.vocab.get("acquisition")?.has(FUTURE_TOKEN)).toBe(false);
  expect(later.vocab.get("acquisition")?.has(FUTURE_TOKEN)).toBe(true);
  expect(base.extras).not.toHaveProperty("shiny_new_field");
  expect(base.resources.has("telemetry")).toBe(false);
  expect(tool.rulesFor(base, "snapshot.json")).toBe(base);
});

test("F-I: --help states the rule the tool applies", async () => {
  const { stdout, code } = await run(["--help"]);
  expect(code).toBe(0);
  for (const phrase of [
    "default-deny",
    "12 significant digits",
    "wire.rs declares numeric",
    "4 digits",
    "evolved.json",
    "Reset N · kind · ",
  ]) {
    expect(stdout).toContain(phrase);
  }
  expect(stdout).not.toContain("only placeholders this tool emitted");
});

type CiJob = {
  needs?: string | string[];
  steps?: { run?: string; with?: { install_args?: string } }[];
};

function jobsRunning(jobs: Record<string, CiJob>, task: string): string[] {
  return Object.entries(jobs)
    .filter(([, job]) => job.steps?.some((step) => step.run?.includes(task)))
    .map(([name]) => name);
}

function requiredWaitsFor(jobs: Record<string, CiJob>, task: string): boolean {
  const running = jobsRunning(jobs, task);
  const needs = [jobs.required?.needs ?? []].flat();
  return running.length > 0 && running.every((name) => needs.includes(name));
}

test("F-J: the generated required job waits for the job that runs check:repository-steps", async () => {
  const ci = Bun.YAML.parse(
    await readFile(join(REPO, ".github", "workflows", "ci.yml"), "utf8"),
  ) as {
    jobs: Record<string, CiJob>;
  };
  expect(requiredWaitsFor(ci.jobs, "check:repository-steps")).toBe(true);
  const [job] = jobsRunning(ci.jobs, "check:repository-steps");
  const installs = ci.jobs[job ?? ""]?.steps
    ?.map((step) => step.with?.install_args ?? "")
    .join(" ");
  expect(installs).toContain("bun");
  const dropped = structuredClone(ci.jobs);
  const required = dropped.required;
  if (required === undefined) throw new Error("no required job");
  required.needs = [required.needs ?? []].flat().filter((name) => name !== job);
  expect(requiredWaitsFor(dropped, "check:repository-steps")).toBe(false);
});

const PRIMITIVES = [
  "u8", "u16", "u32", "u64", "u128", "usize",
  "i8", "i16", "i32", "i64", "i128", "isize",
  "f32", "f64",
];

function summaryField(wire: string, declaration: string): string {
  return wire.replace("pub(crate) struct Summary {", `pub(crate) struct Summary {\n    ${declaration}`);
}

test("F-5: every integer and float primitive is classified, bare or wrapped", async () => {
  const wire = await Bun.file(WIRE).text();
  for (const primitive of PRIMITIVES) {
    for (const wrapped of [primitive, `Option<${primitive}>`, `Vec<${primitive}>`, `Option<Vec<${primitive}>>`]) {
      const named = summaryField(wire, `pub(crate) total_again: ${wrapped},`);
      expect([wrapped, tool.unclassifiedNumbers(tool.parseWire(named))]).toEqual([
        wrapped,
        ["Summary.total_again"],
      ]);
      const covered = summaryField(wire, `pub(crate) rank: ${wrapped},`);
      expect([wrapped, tool.unclassifiedNumbers(tool.parseWire(covered))]).toEqual([wrapped, []]);
    }
  }
});

test("F-5: an unclassified numeric type fails the load", async () => {
  const wire = await Bun.file(WIRE).text();
  for (const type of ["NonZeroU32", "Decimal", "Duration", "(u32, u32)"]) {
    const grown = summaryField(wire, `pub(crate) total_again: Option<${type}>,`);
    expect(() => tool.buildRules(grown, "")).toThrow(`Summary.total_again (type ${type})`);
  }
  const wrapped = wire.replace("Number(f64),", "Number(NonZeroU32),");
  expect(() => tool.buildRules(wrapped, "")).toThrow("Num (type NonZeroU32)");
});

test("F-5: a scratch wire.rs with a u16 key checks like any other number", async () => {
  const wire = await Bun.file(WIRE).text();
  await writeFile(join(root, "src", "wire.rs"), wire.replace("pub(crate) total: u32,", "pub(crate) total: u16,"));
  const doc = { schema: 3, generated_at: GENERATED, summary: { total: 3 } };
  expect(await checkDoc(doc)).toMatchObject({ code: 0, stderr: "" });
  await writeFile(
    join(root, "src", "wire.rs"),
    wire.replace("pub(crate) total: u32,", "pub(crate) total: NonZeroU32,"),
  );
  const refused = await run(["--check"]);
  expect(refused.code).not.toBe(0);
  expect(refused.stderr).toContain("Summary.total (type NonZeroU32)");
});

const COMMITTED = join(import.meta.dir, "..", "tests", "fixtures");
const REAL_FILES = ["snapshot", "details", "usage", "empty", "refresh-empty", "refresh", "evolved"];

type Pristine = Record<string, unknown>;

async function realFixtures(): Promise<Pristine> {
  const out: Pristine = {};
  for (const name of REAL_FILES) out[name] = await Bun.file(join(COMMITTED, `${name}.json`)).json();
  return out;
}

async function replayBinary(input: Pristine): Promise<string> {
  const data = join(root, "replay");
  await mkdir(data, { recursive: true });
  for (const [name, doc] of Object.entries(input)) {
    await writeFile(join(data, `${name}.json`), JSON.stringify(doc));
  }
  const fake = join(root, "fake-jackin");
  const script = [
    "#!/bin/sh",
    `d='${data}'`,
    'case "$HOME" in *jackin-empty-*) home=empty ;; *) home=real ;; esac',
    'case "$2" in',
    '  snapshot) cat "$d/snapshot.json" ;;',
    '  details) cat "$d/details.json" ;;',
    '  refresh) cat "$d/refresh-empty.json" ;;',
    '  *) if [ "$home" = empty ]; then cat "$d/empty.json"; else cat "$d/usage.json"; fi ;;',
    "esac",
    "",
  ].join("\n");
  await writeFile(fake, script);
  await chmod(fake, 0o755);
  return fake;
}

async function seedCommitted(): Promise<void> {
  for (const name of REAL_FILES) await copyFile(join(COMMITTED, `${name}.json`), join(fixtures, `${name}.json`));
}

async function replay(input: Pristine, args: string[] = []) {
  return run(args, { JACKIN_BIN: await replayBinary(input) });
}

async function fixtureBytes(): Promise<string[]> {
  return Promise.all(REAL_FILES.map((name) => readFile(join(fixtures, `${name}.json`), "utf8")));
}

test("the committed fixtures replay byte-identically and pass the check", async () => {
  await seedCommitted();
  const before = await fixtureBytes();
  const { code, stderr, stdout } = await replay(await realFixtures());
  expect([code, stderr]).toEqual([0, ""]);
  expect(stdout).toContain("rewrote 0 out-of-domain numbers, dropped 0 numbers");
  expect(await fixtureBytes()).toEqual(before);
});

test(
  "F-2: the profile guard counts the reset grants of details.json in the real layout",
  async () => {
    await seedCommitted();
    const before = await fixtureBytes();
    const input = await realFixtures();
    const details = structuredClone(input.details) as { accounts: { usage?: { resets?: unknown[] } }[] };
    const holder = details.accounts.find((account) => (account.usage?.resets?.length ?? 0) > 0);
    expect(holder?.usage?.resets?.length).toBeGreaterThan(0);
    holder?.usage?.resets?.pop();
    const refused = await replay({ ...input, details });
    expect(refused.code).toBe(1);
    expect(refused.stderr).toContain('"resetGrants":12');
    expect(refused.stderr).toContain("--allow-profile-change");
    expect(await fixtureBytes()).toEqual(before);
    const allowed = await replay({ ...input, details }, [ALLOW]);
    expect(allowed.code).toBe(0);
  },
  SLOW,
);

test(
  "F-2: a missing or empty committed baseline is refused unless the flag is given",
  async () => {
    const input = await realFixtures();
    const missing = await replay(input);
    expect(missing.code).toBe(1);
    expect(missing.stderr).toContain("--allow-profile-change");
    expect(await readdir(fixtures)).toEqual([]);
    await writeFile(
      join(fixtures, "snapshot.json"),
      `${JSON.stringify({ schema: 3, generated_at: GENERATED, accounts: [] })}\n`,
    );
    const empty = await replay(input);
    expect(empty.code).toBe(1);
    expect(empty.stderr).toContain("--allow-profile-change");
    expect(await readdir(fixtures)).toEqual(["snapshot.json"]);
    const allowed = await replay(input, [ALLOW]);
    expect(allowed.code).toBe(0);
    await rm(join(fixtures, "snapshot.json"));
    await rm(join(fixtures, "details.json"));
    expect((await replay(input)).code).toBe(1);
  },
  SLOW,
);

async function modelSource(): Promise<string> {
  return Bun.file(join(SRC, "model.rs")).text();
}

test("R3-1: a field of any visibility, name or spelling is read", async () => {
  const wire = await Bun.file(WIRE).text();
  for (const visibility of ["pub", "pub(crate)", "pub(super)", "pub(in crate::wire)", ""]) {
    const grown = summaryField(wire, `${visibility} total_again: u64,`.trim());
    expect([visibility, tool.unclassifiedNumbers(tool.parseWire(grown))]).toEqual([
      visibility,
      ["Summary.total_again"],
    ]);
  }
  for (const [declaration, name] of [
    ["pub Total_Again: u64,", "Total_Again"],
    ["pub r#type: u64,", "type"],
    ["pub pub_total: u64,", "pub_total"],
  ] as const) {
    const schema = tool.parseWire(summaryField(wire, declaration));
    expect([declaration, schema.records.get("Summary")?.has(name)]).toEqual([declaration, true]);
  }
});

test("R3-1: a field after an inline attribute is read", async () => {
  const wire = await Bun.file(WIRE).text();
  const grown = summaryField(wire, "#[serde(default)] pub(crate) total_again: u64,");
  expect(tool.unclassifiedNumbers(tool.parseWire(grown))).toEqual(["Summary.total_again"]);
  const renamed = summaryField(wire, '#[serde(rename = "a,b")] pub(crate) total_again: u64,');
  expect(tool.parseWire(renamed).records.get("Summary")?.has("a,b")).toBe(true);
});

test("R3-1: a non-ASCII field name is read", async () => {
  const wire = await Bun.file(WIRE).text();
  const grown = summaryField(wire, "pub(crate) café: u64,");
  expect(tool.unclassifiedNumbers(tool.parseWire(grown))).toEqual(["Summary.café"]);
});

test("R3-1: a visibility with no space before the name is read", async () => {
  const wire = await Bun.file(WIRE).text();
  const grown = summaryField(wire, "pub(crate)total_again: u64,");
  expect(tool.unclassifiedNumbers(tool.parseWire(grown))).toEqual(["Summary.total_again"]);
});

test("R3-1: an attribute in a struct variant is read, one line or several", async () => {
  const wire = await Bun.file(WIRE).text();
  const inline = wire.replace(
    "Skipped {",
    "Skipped {\n        #[serde(default)] total_again: u64,",
  );
  expect(tool.unclassifiedNumbers(tool.parseWire(inline))).toEqual(["Outcome.total_again"]);
  const own = wire.replace("Skipped {", "Skipped {\n        #[serde(default)]\n        total_again: u64,");
  expect(tool.unclassifiedNumbers(tool.parseWire(own))).toEqual(["Outcome.total_again"]);
  const oneLine = wire.replace(
    "Skipped {",
    "Skipped { #[serde(default)] total_again: u64, ignored: String },\n    Other {",
  );
  expect(tool.unclassifiedNumbers(tool.parseWire(oneLine))).toEqual(["Outcome.total_again"]);
});

test("R3-1: an unreferenced generic struct or enum is parsed too", async () => {
  const wire = await Bun.file(WIRE).text();
  const stray = `${wire}\nstruct Stray<T> {\n    secret_count: u64,\n}\n`;
  expect(tool.unclassifiedNumbers(tool.parseWire(stray))).toEqual(["Stray.secret_count"]);
  const strayEnum = `${wire}\npub(crate) enum Wild<'a, T: Clone> {\n    Hidden { secret_count: u64 },\n}\n`;
  expect(tool.unclassifiedNumbers(tool.parseWire(strayEnum))).toEqual(["Wild.secret_count"]);
});

test("R3-1: a type that spans lines is tracked", async () => {
  const wire = await Bun.file(WIRE).text();
  const grown = summaryField(wire, "pub(crate) total_again: Option<Vec<\n        u64,\n    >>,");
  expect(tool.unclassifiedNumbers(tool.parseWire(grown))).toEqual(["Summary.total_again"]);
  const open = summaryField(wire, "pub(crate) total_again: Option<Vec<\n        u64,");
  expect(() => tool.parseWire(open)).toThrow("wire.rs:");
});

test("R3-1: a line no form recognizes fails the load and names the line", async () => {
  const wire = await Bun.file(WIRE).text();
  const grown = summaryField(wire, "macro_call!();");
  const at = grown.split("\n").findIndex((line) => line.includes("macro_call!();")) + 1;
  expect(() => tool.parseWire(grown)).toThrow(`wire.rs:${at}: unrecognized field in Summary: macro_call!();`);
  for (const declaration of [
    "pub(crate) total_again: u64, // trailing",
    "pub(crate) total_again: u64, other: u64,",
    "pub(crate) total_again: u64 = 3,",
    "/* block */ pub(crate) total_again: u64,",
    "#[serde(\n        default)]",
  ]) {
    expect(() => tool.parseWire(summaryField(wire, declaration))).toThrow("wire.rs:");
  }
  const variant = wire.replace("Skipped {", "Skipped {\n        macro_call!();");
  expect(() => tool.parseWire(variant)).toThrow("unrecognized field in Outcome: macro_call!();");
  const header = `${wire}\npub(crate) struct Broken<T> where T: Clone {\n}\n`;
  expect(() => tool.parseWire(header)).toThrow("unrecognized struct or enum header");
  const oneLine = `${wire}\nstruct Hidden { secret_count: u64 }\n`;
  expect(() => tool.parseWire(oneLine)).toThrow("unrecognized struct or enum header");
  const open = `${wire}\nstruct Open {\n    a: u8,\n`;
  expect(() => tool.parseWire(open)).toThrow("Open is not closed");
});

test("R3-1: model.rs is read the same way, headers included", async () => {
  const model = await modelSource();
  const wire = await Bun.file(WIRE).text();
  expect(() => tool.buildRules(wire, model)).not.toThrow();
  expect(() => tool.buildRules(wire, `${model}\npub struct Hidden { a: u8 }\n`)).toThrow(
    "model.rs:",
  );
  expect(() => tool.buildRules(wire, `${model}\npub struct Plain {\n    macro_call!();\n}\n`)).toThrow(
    "model.rs:",
  );
});

test("R3-2: a comment between an attribute and its field keeps the attribute", async () => {
  const wire = await Bun.file(WIRE).text();
  const grown = summaryField(
    wire,
    '#[serde(rename = "renamedKey")]\n    /// note\n    // another\n\n    pub(crate) total_again: u64,',
  );
  const summary = tool.parseWire(grown).records.get("Summary");
  expect([summary?.has("renamedKey"), summary?.has("total_again")]).toEqual([true, false]);
  const tagged = wire.replace(
    '#[serde(tag = "state", rename_all = "snake_case")]',
    '#[serde(tag = "state", rename_all = "snake_case")]\n/// docs',
  );
  expect(tool.parseWire(tagged).records.get("Outcome")?.has("state")).toBe(true);
});

test("R3-3: a Num field needs a domain entry, bare or wrapped", async () => {
  const wire = await Bun.file(WIRE).text();
  for (const wrapped of [
    "Num",
    "Option<Num>",
    "Vec<Num>",
    "Option<Vec<Num>>",
    "BTreeMap<String, Num>",
    "Option<BTreeMap<String, Num>>",
    "BTreeMap<String, BTreeMap<String, Num>>",
  ]) {
    const named = summaryField(wire, `pub(crate) account_number: ${wrapped},`);
    expect([wrapped, tool.unclassifiedNumbers(tool.parseWire(named))]).toEqual([
      wrapped,
      ["Summary.account_number"],
    ]);
    expect(() => tool.buildRules(named, "")).toThrow("Summary.account_number");
    const covered = summaryField(wire, `pub(crate) amount: ${wrapped},`);
    expect([wrapped, tool.unclassifiedNumbers(tool.parseWire(covered))]).toEqual([wrapped, []]);
  }
});

test("R3-4: two resource keys that differ only in uuid case are refused", async () => {
  const upper = "AAAAAAAA-BBBB-4CCC-8DDD-EEEEEEEEEEEE";
  const resources = {
    [`prepaidCredits/${upper}`]: { kind: "amount" },
    [`prepaidCredits/${upper.toLowerCase()}`]: { kind: "amount" },
  };
  const refused = await recordAllowing(labelled("default", { resources }));
  expect(refused.code).toBe(1);
  expect(refused.stderr).toBe(
    "two keys of one object map to the same output key; nothing written\n",
  );
  expect(await readdir(fixtures)).toEqual([]);
  const distinct = {
    [`prepaidCredits/${upper}`]: { kind: "amount" },
    [`prepaidCredits/${upper.replace("AAAAAAAA", "ABABABAB")}`]: { kind: "amount" },
  };
  expect((await recordAllowing(labelled("default", { resources: distinct }))).code).toBe(0);
});

test("R3-5: HELP says the rerun needs --allow-profile-change again if the profile changed", async () => {
  const { stdout } = await run(["--help"]);
  expect(stdout.replace(/\s+/g, " ")).toContain(
    "rerun the recording, which converges (pass --allow-profile-change again if the profile changed)",
  );
});

test("R2-3: a day key is a real calendar date between 2020 and 2100", async () => {
  const days = {
    "2026-01-01": { totals: { credits: 1 } },
    "4155-55-12": { totals: { credits: 2 } },
    "2026-02-30": { totals: { credits: 3 } },
    "2019-12-31": { totals: { credits: 4 } },
    "2101-01-01": { totals: { credits: 5 } },
  };
  const usage = { resources: {}, history: { credits: { days } } };
  const { code, snapshot } = await recordAllowing(labelled("credits", usage));
  expect(code).toBe(0);
  const kept = Object.keys(snapshot.accounts[0].usage.history.credits.days);
  expect(kept.filter((key: string) => /^\d{4}-/.test(key))).toEqual(["2026-01-01"]);
  expect(kept.length).toBe(5);
  const { stdout } = await run(["--help"]);
  expect(stdout).toContain("calendar date");
});

test("R2-4: HELP names the tool's own numeric fields, and the flag leaves a trace", async () => {
  const { stdout } = await run(["--help"]);
  for (const name of ["oldest_reset_at", "period_start", "nested", "shiny_new_field"]) {
    const numbers = stdout.slice(stdout.indexOf("Numbers:"), stdout.indexOf("Residual bound"));
    expect(numbers).toContain(name);
  }
  const allowed = await recordAllowing(documentWith(), [ALLOW]);
  expect(allowed.code).toBe(0);
  expect(allowed.stdout).toContain(
    "profile shape check skipped (--allow-profile-change)",
  );
});

test("R2-6: duplicate keys in raw jackin output are refused, and HELP states the rename caveat", async () => {
  const raw = '{"schema": 3, "schema": 4, "generated_at": 1, "accounts": []}';
  const refused = await recordAllowing(raw, [ALLOW]);
  expect(refused.code).toBe(1);
  expect(refused.stderr).toContain("duplicate key at line 1");
  expect(await readdir(fixtures)).not.toContain("snapshot.json");
  const { stdout } = await run(["--help"]);
  expect(stdout).toContain("interrupted");
});

test("R4-1: a numeric string over the cap is rounded, not replaced by a text placeholder", async () => {
  const resources = {
    session: { kind: "quota", used: "0.0045000000000000005", limit: "123456789012345678" },
  };
  const { code, snapshot } = await recordAllowing(labelled("default", { resources }));
  expect(code).toBe(0);
  const reading = Object.values(snapshot.accounts[0].usage.resources)[0] as Record<string, string>;
  expect(Number(reading.used)).toBe(0.0045);
  expect(reading.limit).toBe("0");
});

test("R4-2: a raw numeric literal with an unbounded exponent is a violation", async () => {
  const literal = '{"schema": 3, "generated_at": 1796871752, "summary": {"total": 0e-99999999999999}}\n';
  await writeFile(join(fixtures, "leaky.json"), literal);
  const refused = await run(["--check"]);
  expect(refused.code).toBe(1);
  expect(refused.stderr).toContain("leaky.json");
  await writeFile(join(fixtures, "leaky.json"), literal.replace("0e-99999999999999", "0e-9"));
  expect(await run(["--check"])).toMatchObject({ code: 0 });
});

test("R4-3: a placeholder uuid already in the input is never issued again", async () => {
  const issued = "00000000-0000-4000-8000-000000000004";
  const resources = {
    [`prepaidCredits/${issued}`]: { kind: "amount" },
    "prepaidCredits/aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee": { kind: "amount" },
  };
  const { code, stderr, snapshot } = await recordAllowing(labelled("default", { resources }));
  expect([code, stderr]).toEqual([0, ""]);
  const keys = Object.keys(snapshot.accounts[0].usage.resources);
  expect(keys).toHaveLength(2);
  expect(keys).toContain(`prepaidCredits/${issued}`);
});
