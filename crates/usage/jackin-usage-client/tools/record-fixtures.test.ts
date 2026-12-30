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
  await copyFile(SCRIPT, join(root, "tools", "record-fixtures.ts"));
  await copyFile(join(import.meta.dir, "wire-schema.json"), join(root, "tools", "wire-schema.json"));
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
  return { schema: 4, generated_at: GENERATED, accounts: accountsLabelled(label, { usage }) };
}

function failed(message: string): Doc {
  return { outcome: { state: "failed", kind: "limitation", message, recovery: "retry_or_wait" } };
}

function documentWith(extra: Doc = {}, first: Doc = {}): Doc {
  return {
    schema: 4,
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

const SCHEMA_PATH = join(import.meta.dir, "wire-schema.json");

type SchemaDoc = Record<string, any>;

async function schemaText(): Promise<string> {
  return readFile(SCHEMA_PATH, "utf8");
}

async function schemaDoc(): Promise<SchemaDoc> {
  return JSON.parse(await schemaText()) as SchemaDoc;
}

async function writeSchema(doc: unknown) {
  await writeFile(join(root, "tools", "wire-schema.json"), JSON.stringify(doc));
}

function withSummaryField(doc: SchemaDoc, name: string, node: unknown): SchemaDoc {
  doc.definitions.Summary.properties[name] = node;
  return doc;
}

function loadError(doc: unknown): string {
  try {
    tool.buildRules(JSON.stringify(doc));
  } catch (error) {
    return error instanceof Error ? error.message : String(error);
  }
  return "";
}

function expectLoadError(what: string, doc: unknown, fragment: string) {
  const error = loadError(doc);
  expect({ what, error }).toEqual({
    what,
    error: fragment === "" ? "" : expect.stringContaining(fragment),
  });
}

async function fakeBinary(document: unknown): Promise<string> {
  const fake = join(root, "fake-jackin");
  const data = join(root, "fake-output.json");
  await writeFile(data, typeof document === "string" ? document : JSON.stringify(document));
  await writeFile(fake, `#!/bin/sh\ncase "$*" in\n  "usage snapshot --json"|"usage details --json"|"usage --json"|"usage refresh --json") cat '${data}' ;;\n  *) echo "unexpected arguments: $*" >&2; exit 64 ;;\nesac\n`);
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
    `${JSON.stringify({ schema: 4, summary: { a: REAL_EMAIL, filler: 1, b: REAL_EMAIL } }, null, 2)}\n`,
  );
  const { stderr, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("leaky.json: real email at line 4");
  expect(stderr).toContain("leaky.json: real email at line 6");
});

test("check rejects a duplicate key and prints neither value", async () => {
  await writeFile(
    join(fixtures, "dup.json"),
    `{"schema": 4, "note": "${REAL_EMAIL}", "note": "harmless"}\n`,
  );
  const { stderr, stdout, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("dup.json: duplicate key at line 1");
  expect(stderr + stdout).not.toContain(REAL_EMAIL);
});

test("check on an invalid fixture with an unquoted identifier token prints a fixed message and no parser text", async () => {
  const leaked = "leakedIdentifierToken";
  await writeFile(join(fixtures, "broken.json"), `{"schema": 4, "note": ${leaked}}\n`);
  const { stdout, stderr, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("broken.json: not valid JSON");
  expect(stderr + stdout).not.toContain(leaked);
});

test("recording from a binary whose output holds an unquoted identifier token prints a fixed message and no parser text", async () => {
  const leaked = "leakedIdentifierToken";
  const fake = join(root, "fake-jackin");
  await writeFile(fake, `#!/bin/sh\necho '{"schema": 4, "note": ${leaked}}'\n`);
  await chmod(fake, 0o755);
  const { stdout, stderr, code } = await run([], { JACKIN_BIN: fake });
  expect(code).toBe(1);
  expect(stderr).toContain(`${fake}: output is not a JSON document`);
  expect(stderr + stdout).not.toContain(leaked);
  expect(await readdir(fixtures)).toEqual([]);
});

test("a failed check on sanitised output leaves no fixture files behind", async () => {
  const { stdout, stderr, code } = await recordAllowing({ ...documentWith(), schema: 5 });
  expect(code).toBe(1);
  expect(stderr).toContain("schema is not 4");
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
    start: "by",
    start_by: 1_797_000_000,
    available_at: 1_796_900_000,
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
  expect(commands).toContain("bun --no-env-file --config=/dev/null test ");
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
  const { code, snapshot } = await recordAllowing({ schema: 4, generated_at: GENERATED, accounts });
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
    const { code, snapshot } = await recordAllowing({ schema: 4, generated_at: GENERATED, accounts });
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
    schema: 4,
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
  expect(before[0]).toContain("\"text-1\"");
  const again = await run([], { JACKIN_BIN: await fakeBinary(JSON.parse(before[0] ?? "{}")) });
  expect(again.code).toBe(0);
  const after = await Promise.all(names.map((n) => readFile(join(fixtures, n), "utf8")));
  expect(after).toEqual(before);
});

test("the evolved fixture marks the first spend row with a route and start this client lacks", async () => {
  const row = {
    ...spendRow("text-1"),
    required_pct_per_hour: 1.5,
    steps: [{ kind: "quota_window" }],
  };
  const { code, read } = await recordAllowing(documentWith({ spend_priority: [row] }));
  expect(code).toBe(0);
  const snapshot = await read("snapshot.json");
  const evolved = await read("evolved.json");
  expect(snapshot.spend_priority[0]).toMatchObject({
    route: "running_client",
    start: "by",
  });
  expect(snapshot.spend_priority[0].required_pct_per_hour).toBe(1.5);
  expect(evolved.spend_priority[0]).toMatchObject({
    route: "relay",
    start: "paused",
    kind: "teleport",
  });
  expect(evolved.spend_priority[0].required_pct_per_hour).toBe(1.5);
});

test("every failure kind of the schema passes the check and an unlisted kind does not", async () => {
  const kinds = (await schemaDoc()).definitions.FailureKind.enum as string[];
  expect(kinds.length).toBeGreaterThan(3);
  for (const kind of kinds) {
    const doc = documentWith({}, { outcome: { state: "failed", kind, message: "text-1" } });
    expect((await checkDoc(doc)).code).toBe(0);
  }
  const unlisted = documentWith({}, { outcome: { state: "failed", kind: "unlisted_kind" } });
  expect((await checkDoc(unlisted)).code).toBe(1);
});

test("the schema keys come from wire-schema.json, serde renames applied", async () => {
  const root = tool.loadSchema(await schemaText()).record;
  const names = (fields: ReadonlyMap<string, tool.Type> | undefined): string[] => [...(fields?.keys() ?? [])];
  const accounts = root?.get("accounts")?.list?.record;
  const usage = accounts?.get("usage")?.record;
  expect(names(root)).toEqual(expect.arrayContaining(["schema", "generated_at", "accounts"]));
  const range = usage?.get("history")?.record?.get("counts")?.record?.get("days")?.map?.record;
  expect(names(range).sort()).toEqual(["by_model", "expectedDays", "observedDays", "totals"]);
  expect(names(usage?.get("resets")?.list?.record)).toEqual(
    expect.arrayContaining(["expiresAt", "givesBackWeekly"]),
  );
  expect(names(usage?.get("period_spend")?.record).sort()).toEqual(["thisMonth", "thisWeek", "today"]);
  expect(names(root?.get("spend_priority")?.list?.record)).toEqual(
    expect.arrayContaining(["route", "start", "start_by", "available_at", "required_pct_per_hour"]),
  );
  expect(names(accounts?.get("outcome")?.record)).toEqual(
    expect.arrayContaining(["state", "kind", "reason", "retry_at"]),
  );
  expect(names(usage?.get("resources")?.map?.record)).toEqual(
    expect.arrayContaining(["kind", "used", "expires_at", "rolled_over"]),
  );
});

test("the keys the recorder keeps come from wire-schema.json alone", async () => {
  const parsed = { schema: 4, generated_at: GENERATED, summary: { total: 1, nickname: "text-1" } };
  expect((await checkDoc(parsed)).code).toBe(1);
  await writeSchema(withSummaryField(await schemaDoc(), "nickname", { type: "string" }));
  expect(await run(["--check"])).toMatchObject({ code: 0, stderr: "" });
});

const UNIMPLEMENTED: [string, (doc: SchemaDoc) => void, string][] = [
  ["a pattern", (d) => (d.definitions.Summary.properties.total.pattern = "^1$"), "#/definitions/Summary/properties/total/pattern: this schema keyword is not implemented"],
  ["a not", (d) => (d.definitions.Summary.properties.total.not = {}), "#/definitions/Summary/properties/total/not: this schema keyword is not implemented"],
  ["a const", (d) => (d.definitions.Summary.properties.total.const = 1), "#/definitions/Summary/properties/total/const: this schema keyword is not implemented"],
  ["a $defs", (d) => (d.$defs = {}), "wire-schema.json#/$defs: this schema keyword is not implemented"],
  ["definitions below the root", (d) => (d.definitions.Summary.definitions = {}), "#/definitions/Summary/definitions: this schema keyword is not implemented"],
  ["a boolean schema", (d) => (d.definitions.Summary.properties.total = true), "#/definitions/Summary/properties/total: a schema must be an object"],
  ["a closed object", (d) => (d.definitions.Summary.additionalProperties = false), "#/definitions/Summary: an object needs properties or additionalProperties, not both"],
  ["a tuple of items", (d) => (d.definitions.Document.properties.accounts.items = [{}]), "#/definitions/Document/properties/accounts/items: a schema must be an object"],
  ["an external $ref", (d) => (d.definitions.Summary.properties.total = { $ref: "https://example.invalid/x.json" }), "#/definitions/Summary/properties/total/$ref: only a reference to a definition of this file is implemented"],
  ["a missing definition", (d) => (d.definitions.Summary.properties.total = { $ref: "#/definitions/Nothing" }), "#/definitions/Summary/properties/total/$ref: only a reference to a definition of this file is implemented"],
  ["a $ref with a sibling", (d) => (d.definitions.Summary.properties.total = { $ref: "#/definitions/Num", type: "string" }), "#/definitions/Summary/properties/total/type: a $ref stands alone"],
  ["a recursive type", (d) => (d.definitions.Summary.properties.again = { $ref: "#/definitions/Summary" }), "#/definitions/Summary/properties/again/$ref: a recursive type is not implemented"],
  ["an untyped schema", (d) => (d.definitions.Summary.properties.total = {}), "#/definitions/Summary/properties/total: a schema without type, $ref or combinator is not implemented"],
  ["a type that is not implemented", (d) => (d.definitions.Summary.properties.total = { type: "tuple" }), "#/definitions/Summary/properties/total/type: type \"tuple\" is not implemented"],
  ["two types besides null", (d) => (d.definitions.Summary.properties.total = { type: ["string", "integer"] }), "#/definitions/Summary/properties/total/type: only one type besides null is implemented"],
  ["a keyword the type does not take", (d) => (d.definitions.Summary.properties.total = { type: "string", minimum: 0 }), "#/definitions/Summary/properties/total/minimum: this keyword does not fit the type"],
  ["a string format that is not implemented", (d) => (d.definitions.AccountRef.properties.label = { type: "string", format: "email" }), "#/definitions/AccountRef/properties/label/format: this string format is not implemented"],
  ["an enum of numbers", (d) => (d.definitions.Kind.enum = [1, 2]), "#/definitions/Kind/enum: an enum of strings only is implemented"],
  ["a required name that is not declared", (d) => (d.definitions.Summary.required = ["nothing"]), "#/definitions/Summary/required: a required name is not a declared property"],
  ["an allOf of non-objects", (d) => (d.definitions.Summary.properties.total = { allOf: [{ type: "string" }] }), "#/definitions/Summary/properties/total/allOf/0: allOf is implemented for objects with properties only"],
  ["an integer merged with a float", (d) => (d.definitions.Summary.properties.total = { anyOf: [{ type: "integer" }, { type: "number" }] }), "#/definitions/Summary/properties/total/anyOf/1: an integer and a float are merged"],
];

test("an unknown schema construct fails the load and names its JSON pointer", async () => {
  for (const [what, mutate, message] of UNIMPLEMENTED) {
    const doc = await schemaDoc();
    mutate(doc);
    expectLoadError(what, doc, message);
  }
});

test("an unknown schema construct fails the command line load with a fixed message and no stack", async () => {
  const doc = await schemaDoc();
  doc.definitions.Summary.properties.total.pattern = "^1$";
  await writeSchema(doc);
  for (const args of [["--check"], [ALLOW]]) {
    const refused = await run(args, { JACKIN_BIN: await fakeBinary(documentWith()) });
    expect([args, refused.code]).toEqual([args, 1]);
    expect(refused.stderr).toBe(
      "wire-schema.json#/definitions/Summary/properties/total/pattern: this schema keyword is not implemented\n",
    );
  }
  await Bun.write(join(root, "tools", "wire-schema.json"), "not json");
  expect(await run(["--check"])).toMatchObject({ code: 1, stderr: "wire-schema.json is not valid JSON\n" });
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
  ["fraction above 1", credits({ remaining_fraction: 2 })],
  ["utilization above 100", credits({ utilization: 101 })],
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

test("wire credit fields record next expiry, parts and expired credits", async () => {
  const doc = documentWith(
    {},
    {
      usage: {
        resources: {},
        credit_balances: [
          {
            kind: "balance",
            unit: "usd",
            available: 12.5,
            expires_at: 1_797_113_965,
            next_expires_at: 1_798_264_252,
            parts: [
              { available: 12.5, expires_at: 1_797_113_965 },
              { available: null, expires_at: 1_798_264_252 },
            ],
          },
        ],
        expired_credits: [
          {
            kind: "balance",
            unit: "usd",
            available: 5,
            expires_at: 1_797_113_965,
            lost: true,
          },
        ],
      },
    },
  );
  const { stderr, code } = await checkDoc(doc);
  expect(stderr).toBe("");
  expect(code).toBe(0);
});

const PACE = { required_pct_per_hour: 3.37 };

function paced(fields: Doc): Doc {
  return documentWith({ spend_priority: [{ ...spendRow("text-1"), ...fields }] });
}

test("F-3: every field keeps the digits jackin emits for it and no more", async () => {
  expect(await checkDoc(paced(PACE))).toMatchObject({ code: 0, stderr: "" });
  const bad: [string, Doc, string][] = [
    ["a third decimal of a round2 field", paced({ ...PACE, required_pct_per_hour: 3.371 }), "too many digits"],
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
  const { snapshot } = await recordAllowing(paced({ required_pct_per_hour: 3.14159 }));
  expect(snapshot.spend_priority[0]).toMatchObject({ required_pct_per_hour: 3.14 });
  const { reading } = await recordedCredits({ utilization: 1 / 3, remaining_percent: 100 / 3 });
  expect(reading).toMatchObject({ utilization: 0.333333333333, remaining_percent: 33.3333333333 });
});

test("F-4: check rejects any duplicate key, with the line of the second one", async () => {
  const text = [
    "{",
    '  "schema": 4,',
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
    '  "schema": 4,',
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
    '  "schema": 4,',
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
    `{"schema": 4, "generated_at": 1796871752, "region": ${CARD_TEXT}, "region": 1}\n`,
  );
  const { stderr, stdout, code } = await run(["--check"]);
  expect(code).toBe(1);
  expect(stderr).toContain("dup.json: duplicate key at line 1");
  expect(stderr + stdout).not.toContain(CARD_TEXT);
});

test("F-A: a number beyond the range of a double is found in the raw text", async () => {
  await writeFile(join(fixtures, "huge.json"), `{"schema": 4, "generated_at": 1e999}\n`);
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

test("F-A: a numeric field without a domain entry fails the load, in the tool and on the command line", async () => {
  expectLoadError("committed", await schemaDoc(), "");
  const grown = withSummaryField(await schemaDoc(), "weight", { type: ["integer", "null"], format: "int64" });
  expectLoadError("weight", grown, "no number domain for summary.weight");
  await writeSchema(grown);
  for (const args of [["--check"], [ALLOW]]) {
    const refused = await run(args, { JACKIN_BIN: await fakeBinary(documentWith()) });
    expect([args, refused.code, refused.stderr]).toEqual([
      args,
      1,
      "no number domain for summary.weight\n",
    ]);
  }
  expect(await readdir(fixtures)).toEqual([]);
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
  return { schema: 4, generated_at: GENERATED, accounts, ...extra };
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
  const { code, snapshot } = await recordAllowing({ schema: 4, generated_at: GENERATED, accounts });
  expect(code).toBe(0);
  const [a, b, c] = [0, 1, 2].map((index) => messageOf(snapshot, index));
  for (const message of [a, b, c]) expect(message).toMatch(SHAPE.text);
  expect(a).toBe(b);
  expect(a).not.toBe(c);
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
  const base = tool.buildRules(await schemaText());
  const later = tool.rulesFor(base, "evolved.json");
  expect(base.vocab.get("acquisition")?.has(FUTURE_TOKEN) ?? false).toBe(false);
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
    "wire-schema.json declares numeric",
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

const NUMBER_FORMATS: readonly (readonly [string, string])[] = [
  ["integer", "int8"],
  ["integer", "int16"],
  ["integer", "int32"],
  ["integer", "int64"],
  ["integer", "int128"],
  ["integer", "int"],
  ["integer", "uint8"],
  ["integer", "uint16"],
  ["integer", "uint32"],
  ["integer", "uint64"],
  ["integer", "uint128"],
  ["integer", "uint"],
  ["number", "float"],
  ["number", "double"],
];

const WIDE_ENOUGH = new Set(["int64", "int128", "int", "uint64", "uint128", "uint", "float", "double"]);

function wrappings(type: string, format: string): [string, unknown][] {
  const bare = { type, format };
  return [
    ["bare", bare],
    ["nullable", { type: [type, "null"], format }],
    ["list", { type: "array", items: bare }],
    ["nullable list", { type: ["array", "null"], items: bare }],
    ["map", { type: "object", additionalProperties: bare }],
  ];
}

test("F-5: every numeric type of the schema is classified, bare or wrapped", async () => {
  for (const [type, format] of NUMBER_FORMATS) {
    for (const [how, node] of wrappings(type, format)) {
      const what = `${format} ${how}`;
      expectLoadError(
        what,
        withSummaryField(await schemaDoc(), "total_again", node),
        "no number domain for summary.total_again",
      );
      expectLoadError(
        what,
        withSummaryField(await schemaDoc(), "amount", node),
        WIDE_ENOUGH.has(format) ? "" : "the domain of summary.amount is wider than its wire type",
      );
    }
  }
});

test("F-5: a numeric format the loader does not know fails the load and names it", async () => {
  for (const format of ["uint256", "decimal", "date-time"]) {
    expectLoadError(
      format,
      withSummaryField(await schemaDoc(), "total_again", { type: "integer", format }),
      "wire-schema.json#/definitions/Summary/properties/total_again/format: this numeric format is not implemented",
    );
  }
});

test("F-5: a wire type narrower than its domain fails the load, one that fits checks like any number", async () => {
  const doc = await schemaDoc();
  const narrow = structuredClone(doc);
  narrow.definitions.Summary.properties.total = { type: "integer", format: "uint8" };
  expectLoadError("uint8", narrow, "the domain of summary.total is wider than its wire type");
  const wide = structuredClone(doc);
  wide.definitions.Summary.properties.total = { type: "integer", format: "uint16" };
  await writeSchema(wide);
  const parsed = { schema: 4, generated_at: GENERATED, summary: { total: 3 } };
  expect(await checkDoc(parsed)).toMatchObject({ code: 0, stderr: "" });
  await writeSchema(narrow);
  const refused = await run(["--check"]);
  expect(refused.code).toBe(1);
  expect(refused.stderr).toContain("the domain of summary.total is wider than its wire type");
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
    'case "$*" in',
    '  "usage snapshot --json") cat "$d/snapshot.json" ;;',
    '  "usage details --json") cat "$d/details.json" ;;',
    '  "usage refresh --json") cat "$d/refresh-empty.json" ;;',
    '  "usage --json") if [ "$home" = empty ]; then cat "$d/empty.json"; else cat "$d/usage.json"; fi ;;',
    '  *) echo "unexpected arguments: $*" >&2; exit 64 ;;',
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
      `${JSON.stringify({ schema: 4, generated_at: GENERATED, accounts: [] })}\n`,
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

test("R3-3: a Num field needs a domain entry, bare or wrapped", async () => {
  const num = { $ref: "#/definitions/Num" };
  const wrapped: [string, unknown][] = [
    ["Num", num],
    ["Option<Num>", { anyOf: [num, { type: "null" }] }],
    ["Vec<Num>", { type: "array", items: num }],
    ["BTreeMap<String, Num>", { type: "object", additionalProperties: num }],
    [
      "BTreeMap<String, BTreeMap<String, Num>>",
      { type: "object", additionalProperties: { type: "object", additionalProperties: num } },
    ],
  ];
  for (const [what, node] of wrapped) {
    expectLoadError(what, withSummaryField(await schemaDoc(), "account_number", node), "no number domain for summary.account_number");
    expectLoadError(what, withSummaryField(await schemaDoc(), "amount", node), "");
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

test("R2-3: a day key is a real calendar date from 2020-01-01 to 2100-01-01", async () => {
  const days = {
    "2026-01-01": { totals: { credits: 1 } },
    "4155-55-12": { totals: { credits: 2 } },
    "2026-02-30": { totals: { credits: 3 } },
    "2019-12-31": { totals: { credits: 4 } },
    "2101-01-01": { totals: { credits: 5 } },
    "2020-01-01": { totals: { credits: 6 } },
    "2100-01-01": { totals: { credits: 7 } },
    "2100-01-02": { totals: { credits: 8 } },
    "2100-12-31": { totals: { credits: 9 } },
  };
  const usage = { resources: {}, history: { credits: { days } } };
  const { code, snapshot } = await recordAllowing(labelled("credits", usage));
  expect(code).toBe(0);
  const kept = Object.keys(snapshot.accounts[0].usage.history.credits.days);
  expect(kept.filter((key: string) => /^\d{4}-/.test(key)).sort()).toEqual([
    "2020-01-01",
    "2026-01-01",
    "2100-01-01",
  ]);
  expect(kept.length).toBe(9);
  const { stdout } = await run(["--help"]);
  expect(stdout.replace(/\s+/g, " ")).toContain("from 2020-01-01 to 2100-01-01");
});

test("F3: an over-limit utilization is kept, and one above 100 is not", async () => {
  const over = await recordedCredits({ utilization: 1.3 });
  expect(over.reading.utilization).toBe(1.3);
  expect(await run(["--check"])).toMatchObject({ code: 0 });
  expect((await checkDoc(credits({ utilization: 100.5 }))).code).toBe(1);
  const { stdout } = await run(["--help"]);
  expect(stdout.replace(/\s+/g, " ")).toContain("utilization 0..=100");
});

test("F1: a raw string that already has a placeholder shape is replaced, not kept", async () => {
  const accounts = accountsLabelled("account-42").map((account, index) => ({
    ...account,
    ...failed(["text-2", "text-1", "text-2"][index] ?? ""),
  }));
  accounts[1] = { ...accounts[1], account: { ...(accounts[1]?.account as Doc), label: "user7@example.com" } };
  const raw = {
    schema: 4,
    generated_at: GENERATED,
    accounts,
    spend_priority: [{ ...spendRow("text-9"), account: "account-43" }],
  };
  const { code, stderr, snapshot } = await recordAllowing(raw);
  expect([code, stderr]).toEqual([0, ""]);
  const labels = snapshot.accounts.map((a: { account: { label: string } }) => a.account.label);
  expect(labels).toEqual(["account-1", "user1@example.com", "default"]);
  expect([0, 1, 2].map((i) => messageOf(snapshot, i))).toEqual(["text-1", "text-2", "text-1"]);
  expect(snapshot.spend_priority[0].account).toBe("account-2");
  expect(snapshot.spend_priority[0].recommendation).toBe("text-3");
  expect(JSON.stringify(snapshot)).not.toMatch(/account-4[23]|user7@/);
  expect(await run(["--check"])).toMatchObject({ code: 0, stderr: "" });
});

test("F1: a raw key, project and uuid with a placeholder shape are replaced too", async () => {
  const id = "00000000-0000-4000-8000-000000000042";
  const raw = {
    ...documentWith({}, { usage: { resources: { "key-9": { kind: "amount", project: "project-7" } } } }),
  };
  (raw.accounts as Doc[])[0] = {
    ...(raw.accounts as Doc[])[0],
    account: { id, provider: "claude", label: "default" },
    details: ["Reset 1 · full · text-9"],
  };
  const { code, stderr, snapshot } = await recordAllowing(raw);
  expect([code, stderr]).toEqual([0, ""]);
  const first = snapshot.accounts[0];
  expect(first.account.id).toBe("00000000-0000-4000-8000-000000000001");
  expect(Object.keys(first.usage.resources)).toEqual(["key-1"]);
  expect(first.usage.resources["key-1"].project).toBe("project-1");
  expect(first.details).toEqual(["Reset 1 · full · text-1"]);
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
  const raw = '{"schema": 4, "schema": 4, "generated_at": 1, "accounts": []}';
  const refused = await recordAllowing(raw, [ALLOW]);
  expect(refused.code).toBe(1);
  expect(refused.stderr).toContain("duplicate key at line 1");
  expect(await readdir(fixtures)).not.toContain("snapshot.json");
  const { stdout } = await run(["--help"]);
  expect(stdout).toContain("interrupted");
});

test("R4-1: a numeric string over the cap or out of domain becomes \"0\", one inside the cap stays", async () => {
  const resources = {
    session: {
      kind: "quota",
      used: "0.0045000000000000005",
      limit: "123456789012345678",
      remaining: "-5",
      available: "1e999",
      amount: "12.50",
    },
  };
  const { code, stdout, snapshot } = await recordAllowing(labelled("default", { resources }));
  expect(code).toBe(0);
  const reading = Object.values(snapshot.accounts[0].usage.resources)[0] as Record<string, string>;
  expect(reading.used).toBe("0");
  expect(reading.limit).toBe("0");
  expect(reading.remaining).toBe("0");
  expect(reading.available).toBe("0");
  expect(reading.amount).toBe("12.50");
  expect(stdout).toContain("rewrote 20 out-of-domain numbers");
  expect(stdout + JSON.stringify(snapshot)).not.toContain("0.0045");
});

test("R4-2: a raw numeric literal with an unbounded exponent is a violation", async () => {
  const literal = '{"schema": 4, "generated_at": 1796871752, "summary": {"total": 0e-99999999999999}}\n';
  await writeFile(join(fixtures, "leaky.json"), literal);
  const refused = await run(["--check"]);
  expect(refused.code).toBe(1);
  expect(refused.stderr).toContain("leaky.json");
  await writeFile(join(fixtures, "leaky.json"), literal.replace("0e-99999999999999", "0e-9"));
  expect(await run(["--check"])).toMatchObject({ code: 0 });
});

test("R4-3: a placeholder uuid in the raw input is replaced like any other uuid", async () => {
  const issued = "00000000-0000-4000-8000-000000000004";
  const resources = {
    [`prepaidCredits/${issued}`]: { kind: "amount" },
    "prepaidCredits/aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee": { kind: "amount" },
  };
  const { code, stderr, snapshot } = await recordAllowing(labelled("default", { resources }));
  expect([code, stderr]).toEqual([0, ""]);
  const keys = Object.keys(snapshot.accounts[0].usage.resources);
  expect(keys).toEqual([
    "prepaidCredits/00000000-0000-4000-8000-000000000002",
    "prepaidCredits/00000000-0000-4000-8000-000000000003",
  ]);
  expect(keys).not.toContain(`prepaidCredits/${issued}`);
});

const PLACEHOLDER_UUIDS = [
  "00000000-0000-4000-8000-000000000001",
  "00000000-0000-4000-8000-000000000002",
];

test("check rejects a resource key outside the vocabulary even with a placeholder uuid suffix", async () => {
  for (const [index, base] of ["sk_live_QQQQ9z", REAL_EMAIL, "unknownResource"].entries()) {
    const key = `${base}/${PLACEHOLDER_UUIDS[index % 2]}`;
    const { stderr, stdout, code } = await checkDoc(
      documentWith({}, { usage: { resources: { [key]: { kind: "quota" } } } }),
    );
    expect({ key: base, code }).toEqual({ key: base, code: 1 });
    expect(stderr).toContain("leaky.json:");
    expect(stderr + stdout).not.toContain(base);
  }
}, SLOW);

test("check accepts a vocabulary resource key with a placeholder uuid suffix", async () => {
  const key = `credits/${PLACEHOLDER_UUIDS[0]}`;
  const { stderr, code } = await checkDoc(
    documentWith({}, { usage: { resources: { [key]: { kind: "quota" } } } }),
  );
  expect({ stderr, code }).toEqual({ stderr: "", code: 0 });
}, SLOW);

test("details activity, extraUsageCap, key_type and notice pass check and reject leaks", async () => {
  const validUsage = {
    resources: {},
    notice: "text-1",
    key_type: "management",
    extraUsageCap: { limit: 75.5, unit: "usd" },
    activity: {
      expected_days: 30,
      observed_days: 15,
      as_of: "2026-12-10",
      days: {
        "2026-12-10": {
          observedDays: 1,
          expectedDays: 1,
          totals: { tokens: 100, reasoningTokens: 25, usageValue: 4, spend: "1.25" },
          by_model: { "key-1": { tokens: 100, reasoningTokens: 25, usageValue: 4, spend: "1.25" } },
        },
      },
      yesterday: {
        observedDays: 1,
        expectedDays: 1,
        totals: { tokens: 50, reasoningTokens: 10, spend: "0.50" },
        by_model: { "key-2": { tokens: 50, reasoningTokens: 10 } },
      },
      prior30Days: { tokens: 900, reasoningTokens: 120, usageValue: 18, spend: "12.50" },
    },
  };
  expect(await checkDoc(documentWith({}, { usage: validUsage }))).toMatchObject({
    code: 0,
    stderr: "",
  });

  for (const goodDate of ["2020-01-01", "2100-01-01"]) {
    const doc = documentWith({}, { usage: { resources: {}, activity: { as_of: goodDate } } });
    expect(await checkDoc(doc)).toMatchObject({ code: 0, stderr: "" });
  }
  expect(
    await checkDoc(documentWith({}, { usage: { resources: {}, key_type: "standard" } })),
  ).toMatchObject({ code: 0, stderr: "" });

  const invalidCases: readonly [string, unknown][] = [
    [
      "expected_days over max",
      { resources: {}, activity: { expected_days: 3661 } },
    ],
    [
      "observed_days negative",
      { resources: {}, activity: { observed_days: -1 } },
    ],
    [
      "expected_days fractional",
      { resources: {}, activity: { expected_days: 1.5 } },
    ],
    [
      "expected_days 16-digit",
      { resources: {}, activity: { expected_days: 1234567890123456 } },
    ],
    [
      "extraUsageCap.limit negative",
      { resources: {}, extraUsageCap: { limit: -1, unit: "usd" } },
    ],
    [
      "extraUsageCap.limit 16-digit",
      { resources: {}, extraUsageCap: { limit: 1234567890123456, unit: "usd" } },
    ],
    [
      "extraUsageCap.unit secret",
      { resources: {}, extraUsageCap: { limit: 50, unit: REAL_EMAIL } },
    ],
    [
      "prior30Days over cap",
      { resources: {}, activity: { prior30Days: { spend: "1234567890123" } } },
    ],
    [
      "prior30Days negative",
      { resources: {}, activity: { prior30Days: { spend: "-5" } } },
    ],
    [
      "prior30Days huge exponent",
      { resources: {}, activity: { prior30Days: { spend: "1e999" } } },
    ],
    [
      "prior30Days unknown key",
      { resources: {}, activity: { prior30Days: { secretMetric: 10 } } },
    ],
    [
      "as_of before 2020",
      { resources: {}, activity: { as_of: "2019-12-31" } },
    ],
    [
      "as_of invalid feb 30",
      { resources: {}, activity: { as_of: "2026-02-30" } },
    ],
    [
      "as_of after 2100",
      { resources: {}, activity: { as_of: "2100-01-02" } },
    ],
    [
      "as_of email",
      { resources: {}, activity: { as_of: REAL_EMAIL } },
    ],
    [
      "days invalid key",
      { resources: {}, activity: { days: { "2026-02-30": { totals: { tokens: 1 } } } } },
    ],
    [
      "key_type unlisted",
      { resources: {}, key_type: "enterprise" },
    ],
    [
      "key_type email",
      { resources: {}, key_type: REAL_EMAIL },
    ],
    [
      "notice raw text",
      { resources: {}, notice: "Team accounts have no personal quota" },
    ],
    [
      "notice email",
      { resources: {}, notice: REAL_EMAIL },
    ],
  ];
  for (const [name, usage] of invalidCases) {
    const { code, stdout, stderr } = await checkDoc(documentWith({}, { usage }));
    expect({ name, code }).toEqual({ name, code: 1 });
    expect(stderr).toContain("leaky.json:");
    for (const secret of [REAL_EMAIL, TOKEN, "enterprise", "secretMetric", "Team accounts"]) {
      expect(stderr + stdout).not.toContain(secret);
    }
  }
}, SLOW);

test("recording sanitizes details activity, extraUsageCap, key_type and notice and passes check", async () => {
  const raw = documentWith(
    {},
    {
      usage: {
        resources: {},
        notice: "text-9",
        key_type: "enterprise",
        extraUsageCap: { limit: 1234567890123456, unit: REAL_EMAIL },
        activity: {
          expected_days: 3661,
          observed_days: 15,
          as_of: "2026-02-30",
          days: {
            "2026-12-10": {
              observedDays: 1,
              expectedDays: 1,
              totals: { tokens: 100, reasoningTokens: 12, usageValue: 3, spend: "1.25" },
              by_model: { [REAL_EMAIL]: { tokens: 100, reasoningTokens: 12 } },
            },
            "not-a-day": { totals: { tokens: 1 } },
          },
          yesterday: {
            totals: { tokens: 50, reasoningTokens: 5 },
            by_model: { [TOKEN]: { tokens: 50 } },
          },
          prior30Days: {
            tokens: 900,
            reasoningTokens: 70,
            usageValue: 11,
            spend: "-5",
            secretMetric: 1234567890123456,
          },
        },
      },
    },
  );
  (raw.accounts as Doc[])[1].usage = {
    resources: {},
    notice: REAL_EMAIL,
    key_type: "management",
    extraUsageCap: { limit: 75.5, unit: "usd" },
    activity: {
      expected_days: 30,
      observed_days: 20,
      as_of: "2026-12-10",
      prior30Days: { tokens: 10, spend: "1.50" },
    },
  };
  const { code, stderr, read } = await recordAllowing(raw);
  expect([code, stderr]).toEqual([0, ""]);
  const details = await read("details.json");
  const written = JSON.stringify(details);
  for (const secret of [REAL_EMAIL, TOKEN, "enterprise", "secretMetric"]) {
    expect(written).not.toContain(secret);
  }
  const firstUsage = details.accounts[0].usage;
  expect(firstUsage.notice).toMatch(SHAPE.text);
  expect(firstUsage.notice).not.toBe("text-9");
  expect(firstUsage.key_type).toMatch(SHAPE.text);
  expect(firstUsage.extraUsageCap.limit).toBe(0);
  expect(firstUsage.extraUsageCap.unit).toMatch(SHAPE.text);
  expect(firstUsage.activity.expected_days).toBe(0);
  expect(firstUsage.activity.observed_days).toBe(15);
  expect(firstUsage.activity.as_of).toMatch(SHAPE.text);
  expect(Object.keys(firstUsage.activity.days)).toContain("2026-12-10");
  expect(Object.keys(firstUsage.activity.days).some((k) => SHAPE.key.test(k))).toBe(true);
  expect(onlyKey(firstUsage.activity.days["2026-12-10"].by_model)).toMatch(SHAPE.key);
  expect(firstUsage.activity.days["2026-12-10"].totals.reasoningTokens).toBe(12);
  expect(firstUsage.activity.days["2026-12-10"].totals.usageValue).toBe(3);
  expect(onlyKey(firstUsage.activity.yesterday.by_model)).toMatch(SHAPE.key);
  expect(firstUsage.activity.yesterday.totals.reasoningTokens).toBe(5);
  expect(firstUsage.activity.prior30Days.tokens).toBe(900);
  expect(firstUsage.activity.prior30Days.reasoningTokens).toBe(70);
  expect(firstUsage.activity.prior30Days.usageValue).toBe(11);
  expect(firstUsage.activity.prior30Days.spend).toBe("0");

  const secondUsage = details.accounts[1].usage;
  expect(secondUsage.notice).toMatch(SHAPE.text);
  expect(secondUsage.key_type).toBe("management");
  expect(secondUsage.extraUsageCap).toEqual({ limit: 75.5, unit: "usd" });
  expect(secondUsage.activity.as_of).toBe("2026-12-10");
  expect(secondUsage.activity.prior30Days).toEqual({ tokens: 10, spend: "1.50" });
}, SLOW);

test("accounts.account.email is scrubbed while empty nickname labels and email_source are kept", async () => {
  const accounts: Doc[] = [
    {
      ...documentWith().accounts[0],
      account: {
        id: "00000000-0000-4000-8000-000000000042",
        provider: "codex",
        email: REAL_EMAIL,
        email_source: "provider",
        label: "",
      },
    },
    {
      ...documentWith().accounts[1],
      account: {
        id: "00000000-0000-4000-8000-000000000043",
        provider: "grok",
        email: "default",
        email_source: "user",
        label: "Personal",
      },
    },
    {
      ...documentWith().accounts[2],
      account: {
        id: "00000000-0000-4000-8000-000000000044",
        provider: "zai",
        email: null,
        label: "",
      },
    },
  ];
  const { code, stderr, snapshot } = await recordAllowing({
    schema: 4,
    generated_at: GENERATED,
    accounts,
    spend_priority: [{ ...spendRow("text-1"), account: "no email" }],
  });
  expect([code, stderr]).toEqual([0, ""]);
  expect(snapshot.accounts[0].account.email).toMatch(SHAPE.email);
  expect(snapshot.accounts[0].account.email_source).toBe("provider");
  expect(snapshot.accounts[0].account.label).toBe("");
  expect(snapshot.accounts[1].account.email).toMatch(SHAPE.email);
  expect(snapshot.accounts[1].account.email_source).toBe("user");
  expect(snapshot.accounts[1].account.label).toMatch(SHAPE.account);
  expect(snapshot.accounts[2].account.email).toBeNull();
  expect(snapshot.accounts[2].account.label).toBe("");
  expect(snapshot.spend_priority[0].account).toBe("no email");
  expect(JSON.stringify(snapshot)).not.toContain(REAL_EMAIL);
  expect(await run(["--check"])).toMatchObject({ code: 0, stderr: "" });
}, SLOW);
