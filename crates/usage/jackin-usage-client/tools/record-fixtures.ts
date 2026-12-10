// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { lstat, mkdtemp, readdir, rename, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
type JsonObject = { [key: string]: Json };

const FIXTURES = fileURLToPath(new URL("../tests/fixtures/", import.meta.url));
const WIRE = new URL("../src/wire.rs", import.meta.url);
const MODEL = new URL("../src/model.rs", import.meta.url);
const SCHEMA = 3;
const ACCEPTED_EXIT_CODES: readonly number[] = [0, 4];
const STAGING = ".recording-";

export const HELP = `usage: bun tools/record-fixtures.ts [--check | --allow-profile-change]

Records the usage fixtures of jackin-usage-client from a live jackin and writes them
under tests/fixtures. Every string is default-deny: a value survives only when it is a
protocol or enum value known to src/wire.rs, src/model.rs or this tool, or a placeholder
this tool emitted; every other string becomes a placeholder (text-N, account-N,
userN@example.com, key-N, project-N, a zero-prefixed uuid), numbered in first-seen order.

  --check                 apply the same allowlist to every file under tests/fixtures and
                          fail on any string outside it; needs no reference data
  --allow-profile-change  accept a recording whose account count differs from the
                          committed snapshot.json

Regenerating the fixtures:
  1. Run on a machine whose jackin holds the pinned profile: 20 accounts across 13
     providers (4 claude, 3 codex, 3 openai-platform), 17 spend rows, 13 reset grants,
     3 accounts with history. tests/decode.rs, tests/values.rs and tests/drift.rs pin it.
  2. JACKIN_BIN=<path to jackin> bun tools/record-fixtures.ts
  3. The tool refuses to replace the profile when the account count changes. Change the
     profile only on purpose: update the pinned counts in tests/*.rs, then pass
     --allow-profile-change.
  4. Review the diff, run cargo nextest -p jackin-usage-client, commit.
JACKIN_BIN names the jackin binary and defaults to jackin on PATH.
`;

const FUTURE = {
  acquisition: "satellite_uplink",
  freshness: "quantum",
  failureKind: "cosmic_ray",
  recovery: "pray",
  skipReason: "solar_eclipse",
  route: "relay",
  urgency: "paused",
  spendKind: "teleport",
  stepKind: "wormhole",
  readingKind: "telemetry",
  readingStatus: "galactic",
  catalogStatus: "paused",
} as const;

const DERIVED_TEXT = {
  rateLimited: "the provider is rate limiting requests",
  unknownKind: "a kind this client has never seen",
  later: "later",
} as const;

const PROVIDER_IDS = [
  "antigravity",
  "claude",
  "codex",
  "google-cloud-billing",
  "grok",
  "kimi",
  "mimo",
  "minimax",
  "muse",
  "openai-platform",
  "opencode",
  "openrouter",
  "zai",
];

const PROVIDER_NAMES = [
  "Claude",
  "Google AI",
  "Google Cloud",
  "Grok",
  "Kimi",
  "MiMo",
  "MiniMax",
  "Muse",
  "OpenAI",
  "OpenAI API",
  "OpenCode",
  "OpenRouter",
  "Z.AI",
];

const CURRENCIES = ["USD", "SGD", "EUR", "GBP", "JPY", "CNY"];

const STATIC_VOCAB: Readonly<Record<string, readonly string[]>> = {
  provider: [...PROVIDER_IDS, ...PROVIDER_NAMES],
  id: PROVIDER_IDS,
  name: PROVIDER_NAMES,
  plan: [
    "GLM Coding Max",
    "Go Plus",
    "Google AI Ultra",
    "Muse Code Max",
    "Pay-as-you-go",
    "Pro 200",
    "SuperGrok Heavy",
    "Ultra",
    "max",
  ],
  unit: [
    ...CURRENCIES.map((c) => c.toLowerCase()),
    "count",
    "credits",
    "percent",
    "requests",
    "resets",
    "searches",
  ],
  currency: CURRENCIES,
  window: ["interval", "weekly"],
  state: ["eligible"],
  kind: ["full", "weekly", "fable"],
  clears: ["seven_day", "seven_day_overage_included"],
};

const FUTURE_VOCAB: Readonly<Record<string, readonly string[]>> = {
  acquisition: [FUTURE.acquisition],
  freshness: [FUTURE.freshness],
  kind: [FUTURE.failureKind, FUTURE.spendKind, FUTURE.stepKind, FUTURE.readingKind],
  recovery: [FUTURE.recovery],
  reason: [FUTURE.skipReason],
  route: [FUTURE.route],
  urgency: [FUTURE.urgency],
  status: [FUTURE.readingStatus, FUTURE.catalogStatus],
  message: [DERIVED_TEXT.rateLimited, DERIVED_TEXT.unknownKind],
  new_measure: [DERIVED_TEXT.later],
  added: [DERIVED_TEXT.later],
};

const FIELD_ENUMS: Readonly<Record<string, readonly string[]>> = {
  acquisition: ["Acquisition"],
  freshness: ["Freshness"],
  kind: ["FailureKind", "SpendKind", "Kind"],
  reason: ["SkipReason"],
  recovery: ["Recovery"],
  status: ["Status", "CatalogStatus"],
  route: ["SpendRoute"],
  urgency: ["UrgencyTier"],
  state: ["Outcome"],
};

const UUID_FIELDS: ReadonlySet<string> = new Set(["id", "account_id"]);

const EXTRA_FIELDS: ReadonlySet<string> = new Set([
  "authMethod",
  "auto_renew",
  "claw_enabled",
  "key_type",
  "model",
  "new_measure",
  "oldest_reset_at",
  "period_start",
  "project",
  "region",
  "shiny_new_field",
  "window",
  "future_top_level",
  "added",
  "nested",
]);

const METRICS: ReadonlySet<string> = new Set([
  "byokSpend",
  "cacheReadTokens",
  "credits",
  "inputTokens",
  "outputTokens",
  "spend",
  "tokens",
  "turns",
]);

const RESOURCES: ReadonlySet<string> = new Set([
  "3p-5h",
  "3p-weekly",
  "cap",
  "cloudCredits",
  "credits",
  "extraUsage",
  "fable",
  "freeRequests",
  "freeTrial",
  "gemini-5h",
  "gemini-weekly",
  "general/interval",
  "general/weekly",
  "monthly",
  "platformCredits",
  "prepaidCredits",
  "rateLimitResets",
  "session",
  "telemetry",
  "tokenPlan",
  "wallet",
  "webSearches",
  "weekly",
]);

const LABEL_PATHS: ReadonlySet<string> = new Set([
  "accounts.account.label",
  "spend_priority.account",
]);
const DEFAULT_LABEL = "default";

const TEXT_PLACEHOLDER = /^text-\d+$/;
const ACCOUNT_PLACEHOLDER = /^(?:account-\d+|user\d+@example\.com)$/;
const PROJECT_PLACEHOLDER = /^project-\d+$/;
const KEY_PLACEHOLDER = /^key-\d+$/;
const UUID_PLACEHOLDER = /^00000000-0000-4000-8000-\d{12}$/;
const UUID_SHAPE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const UUID_SUFFIX = /^(.+)\/([0-9a-f-]{36})$/i;
const NUMERIC = /^-?\d{1,15}(?:\.\d{1,15})?(?:[eE][-+]?\d{1,3})?$/;
const PERIOD = /^(?:today|yesterday|last\d{1,3})$/;
const DAY = /^\d{4}-\d{2}-\d{2}$/;

function isObject(v: Json | undefined): v is JsonObject {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function clone<T extends Json>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

function field(value: Json | undefined, key: string): Json | undefined {
  return isObject(value) ? value[key] : undefined;
}

function list(value: Json | undefined): Json[] {
  return Array.isArray(value) ? value : [];
}

function snakeCase(pascal: string): string {
  return pascal.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase();
}

function enumBlocks(source: string): Map<string, string> {
  const blocks = new Map<string, string>();
  for (const m of source.matchAll(/(?:pub(?:\(crate\))?\s+)?enum\s+(\w+)\s*\{([\s\S]*?)\n\}/g)) {
    if (m[1] !== undefined && m[2] !== undefined) blocks.set(m[1], m[2]);
  }
  return blocks;
}

export function parseEnums(wire: string, model: string): Map<string, Set<string>> {
  const enums = new Map<string, Set<string>>();
  for (const m of model.matchAll(/string_enum!\(\s*(\w+)\s*\{([\s\S]*?)\}\s*\)/g)) {
    if (m[1] === undefined || m[2] === undefined) continue;
    enums.set(m[1], new Set([...m[2].matchAll(/=>\s*"([^"]+)"/g)].map((v) => v[1] ?? "")));
  }
  for (const [name, body] of enumBlocks(wire)) {
    const variants = [...body.matchAll(/^ {4}([A-Z]\w*)/gm)].map((v) => snakeCase(v[1] ?? ""));
    enums.set(name, new Set(variants));
  }
  return enums;
}

export type Vocab = ReadonlyMap<string, ReadonlySet<string>>;

export function buildVocab(wire: string, model: string): Vocab {
  const enums = parseEnums(wire, model);
  const vocab = new Map<string, Set<string>>();
  const add = (key: string, values: Iterable<string>): void => {
    const into = vocab.get(key) ?? new Set<string>();
    for (const value of values) into.add(value);
    vocab.set(key, into);
  };
  for (const [key, names] of Object.entries(FIELD_ENUMS)) {
    for (const name of names) {
      const values = enums.get(name);
      if (values === undefined || values.size === 0)
        throw new Error(`no enum ${name} in the Rust sources`);
      add(key, values);
    }
  }
  for (const source of [STATIC_VOCAB, FUTURE_VOCAB]) {
    for (const [key, values] of Object.entries(source)) add(key, values);
  }
  return vocab;
}

type TypeExpr =
  | { readonly tag: "name"; readonly name: string }
  | { readonly tag: "list"; readonly of: TypeExpr }
  | { readonly tag: "map"; readonly of: TypeExpr };

type Fields = Map<string, TypeExpr>;

export type Schema = {
  readonly records: ReadonlyMap<string, Fields>;
  readonly root: TypeExpr;
};

type Shape =
  | { readonly tag: "record"; readonly fields: Fields }
  | { readonly tag: "map"; readonly of: TypeExpr }
  | { readonly tag: "list"; readonly of: TypeExpr }
  | { readonly tag: "scalar" };

const ROOT_RECORDS = ["SchemaProbe", "Document"] as const;
const ROOT = "$root";

function unwrap(text: string, wrapper: string): string | undefined {
  const open = `${wrapper}<`;
  return text.startsWith(open) && text.endsWith(">")
    ? text.slice(open.length, -1).trim()
    : undefined;
}

function parseType(raw: string): TypeExpr {
  const text = raw.trim();
  for (const transparent of ["Option", "Box"]) {
    const inner = unwrap(text, transparent);
    if (inner !== undefined) return parseType(inner);
  }
  const item = unwrap(text, "Vec");
  if (item !== undefined) return { tag: "list", of: parseType(item) };
  const entry = unwrap(text, "BTreeMap");
  if (entry !== undefined)
    return { tag: "map", of: parseType(entry.replace(/^String\s*,\s*/, "")) };
  return { tag: "name", name: text };
}

function camelCase(snake: string): string {
  return snake.replace(/_([a-z])/g, (_, c: string) => c.toUpperCase());
}

function attributeValue(attrs: readonly string[], key: string): string | undefined {
  for (const attr of attrs) {
    const m = new RegExp(`\\b${key}\\s*=\\s*"([^"]*)"`).exec(attr);
    if (m?.[1] !== undefined) return m[1];
  }
  return undefined;
}

const FIELD = /^\s*(?:pub\(crate\)\s+)?([a-z_][a-z0-9_]*)\s*:\s*(.+?),?\s*$/;
const ITEM = /^pub\(crate\)\s+(struct|enum)\s+(\w+)\s*\{\s*$/;
const TUPLE_VARIANT = /^\s+[A-Z]\w*\((.+)\),?\s*$/;
const INLINE_VARIANT = /^\s+[A-Z]\w*\s*\{\s*(.+?)\s*\},?\s*$/;

export function parseWire(source: string): Schema {
  const records = new Map<string, Fields>();
  const includes = new Map<string, TypeExpr[]>();
  let attrs: string[] = [];
  let current:
    { name: string; fields: Fields; rename: string | undefined; wrapped: TypeExpr[] } | undefined;
  for (const line of source.split("\n")) {
    const trimmed = line.trim();
    if (current === undefined) {
      if (trimmed.startsWith("#[")) {
        attrs.push(trimmed);
        continue;
      }
      const item = ITEM.exec(line);
      if (item?.[1] !== undefined && item[2] !== undefined) {
        const fields: Fields = new Map();
        const tag = attributeValue(attrs, "tag");
        if (item[1] === "enum" && tag !== undefined)
          fields.set(tag, { tag: "name", name: "String" });
        current = {
          name: item[2],
          fields,
          rename: item[1] === "struct" ? attributeValue(attrs, "rename_all") : undefined,
          wrapped: [],
        };
      }
      attrs = [];
      continue;
    }
    if (line === "}") {
      records.set(current.name, current.fields);
      includes.set(current.name, current.wrapped);
      current = undefined;
      continue;
    }
    if (trimmed.startsWith("#[")) {
      attrs.push(trimmed);
      continue;
    }
    const tuple = TUPLE_VARIANT.exec(line);
    const inline = INLINE_VARIANT.exec(line);
    const declarations = inline?.[1] !== undefined ? inline[1].split(",") : [line];
    if (tuple?.[1] !== undefined) {
      current.wrapped.push(parseType(tuple[1]));
    } else {
      for (const declaration of declarations) {
        const field = FIELD.exec(declaration);
        if (field?.[1] !== undefined && field[2] !== undefined) {
          const wire =
            attributeValue(attrs, "rename") ??
            (current.rename === "camelCase" ? camelCase(field[1]) : field[1]);
          current.fields.set(wire, parseType(field[2]));
        }
      }
    }
    attrs = [];
  }
  for (const [name, wrapped] of includes) {
    for (const expr of wrapped) {
      if (expr.tag !== "name") continue;
      for (const [key, type] of records.get(expr.name) ?? []) records.get(name)?.set(key, type);
    }
  }
  const root: Fields = new Map();
  for (const name of ROOT_RECORDS) {
    const fields = records.get(name);
    if (fields === undefined) throw new Error(`wire.rs has no ${name}`);
    for (const [key, type] of fields) root.set(key, type);
  }
  records.set(ROOT, root);
  return { records, root: { tag: "name", name: ROOT } };
}

function shapeOf(schema: Schema, expr: TypeExpr | undefined): Shape | undefined {
  if (expr === undefined) return undefined;
  if (expr.tag !== "name") return expr;
  const fields = schema.records.get(expr.name);
  return fields === undefined || fields.size === 0 ? { tag: "scalar" } : { tag: "record", fields };
}

type KeyKind = "field" | "metric" | "resource" | "period" | "day" | "data";

type Role =
  | { readonly tag: "value"; readonly field: string }
  | { readonly tag: "num" }
  | { readonly tag: "label" }
  | { readonly tag: "project" }
  | { readonly tag: "key"; readonly kind: KeyKind };

function mapKeyKind(shape: Shape & { readonly tag: "map" }, schema: Schema, leaf: string): KeyKind {
  if (shapeOf(schema, shape.of)?.tag === "scalar") return "metric";
  if (leaf === "resources") return "resource";
  if (leaf === "ranges") return "period";
  return leaf === "days" ? "day" : "data";
}

function rewrite(doc: Json, schema: Schema, visit: (text: string, role: Role) => string): Json {
  const walk = (v: Json, expr: TypeExpr | undefined, trail: readonly string[]): Json => {
    const leaf = trail[trail.length - 1] ?? "";
    const shape = shapeOf(schema, expr);
    if (typeof v === "string") return visit(v, valueRole(expr, trail, leaf));
    if (Array.isArray(v)) {
      const item = shape?.tag === "list" ? shape.of : undefined;
      return v.map((entry) => walk(entry, item, trail));
    }
    if (!isObject(v)) return v;
    const out: JsonObject = {};
    for (const [key, child] of Object.entries(v)) {
      const known = shape?.tag === "record" ? shape.fields.get(key) : undefined;
      const mapped = shape?.tag === "map";
      const name =
        shape?.tag === "record" && known !== undefined
          ? key
          : visit(key, { tag: "key", kind: mapped ? mapKeyKind(shape, schema, leaf) : "field" });
      out[name] = walk(child, mapped ? shape.of : known, mapped ? trail : [...trail, key]);
    }
    return out;
  };
  return walk(doc, schema.root, []);
}

function valueRole(expr: TypeExpr | undefined, trail: readonly string[], leaf: string): Role {
  if (LABEL_PATHS.has(trail.join("."))) return { tag: "label" };
  if (leaf === "project") return { tag: "project" };
  if (expr?.tag === "name" && expr.name === "Num") return { tag: "num" };
  return { tag: "value", field: leaf };
}

function normalize(text: string): string {
  return text.normalize("NFKC").replace(/\p{Cf}/gu, "");
}

function resourceBase(text: string): { base: string; uuid: string | undefined } {
  const m = UUID_SUFFIX.exec(text);
  return m?.[1] !== undefined && m[2] !== undefined && UUID_SHAPE.test(m[2])
    ? { base: m[1], uuid: m[2] }
    : { base: text, uuid: undefined };
}

function keeps(vocab: Vocab, role: Role, text: string): boolean {
  switch (role.tag) {
    case "label":
      return text === DEFAULT_LABEL || ACCOUNT_PLACEHOLDER.test(text);
    case "project":
      return PROJECT_PLACEHOLDER.test(text);
    case "num":
      return NUMERIC.test(text) || TEXT_PLACEHOLDER.test(text);
    case "value":
      return (
        TEXT_PLACEHOLDER.test(text) ||
        (UUID_FIELDS.has(role.field) && UUID_PLACEHOLDER.test(text)) ||
        vocab.get(role.field)?.has(text) === true
      );
    case "key": {
      if (KEY_PLACEHOLDER.test(text)) return true;
      switch (role.kind) {
        case "field":
          return EXTRA_FIELDS.has(text);
        case "metric":
          return METRICS.has(text);
        case "resource": {
          const { base, uuid } = resourceBase(text);
          return RESOURCES.has(base) && (uuid === undefined || UUID_PLACEHOLDER.test(uuid));
        }
        case "period":
          return PERIOD.test(text);
        case "day":
          return DAY.test(text);
        case "data":
          return false;
      }
    }
  }
}

function everyRole(vocab: Vocab): Role[] {
  const kinds: KeyKind[] = ["field", "metric", "resource", "period", "day", "data"];
  return [
    { tag: "label" },
    { tag: "project" },
    { tag: "num" },
    { tag: "value", field: "" },
    ...[...vocab.keys(), ...UUID_FIELDS].map((f): Role => ({ tag: "value", field: f })),
    ...kinds.map((kind): Role => ({ tag: "key", kind })),
  ];
}

function violationKind(text: string): string {
  const normal = normalize(text);
  if (/\S@\S/u.test(normal)) return "real email";
  if (/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/iu.test(normal)) {
    return "real-looking uuid";
  }
  if (/https?:\/\//iu.test(normal)) return "non-placeholder url";
  if (/[\p{L}\p{N}_-]{24,}/u.test(normal)) return "token-like string";
  return "string outside the allowlist";
}

export class Sanitizer {
  private readonly counts = new Map<string, number>();
  private readonly issued = new Map<string, string>();
  private readonly taken = new Set<string>();

  constructor(
    documents: Iterable<Json>,
    private readonly schema: Schema,
    private readonly vocab: Vocab,
  ) {
    for (const doc of documents) {
      rewrite(doc, schema, (text) => {
        this.taken.add(text);
        return text;
      });
    }
  }

  private placeholder(kind: string, raw: string, make: (n: number) => string): string {
    const memo = `${kind}\0${raw}`;
    const existing = this.issued.get(memo);
    if (existing !== undefined) return existing;
    let n = this.counts.get(kind) ?? 0;
    let candidate: string;
    do {
      n += 1;
      candidate = make(n);
    } while (this.taken.has(candidate));
    this.counts.set(kind, n);
    this.issued.set(memo, candidate);
    return candidate;
  }

  private uuid(raw: string): string {
    return this.placeholder(
      "uuid",
      raw.toLowerCase(),
      (n) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`,
    );
  }

  private text(raw: string): string {
    return this.placeholder("text", raw, (n) => `text-${n}`);
  }

  private replace(role: Role, raw: string): string {
    const normal = normalize(raw);
    switch (role.tag) {
      case "label":
        return normal.includes("@")
          ? this.placeholder("email", raw, (n) => `user${n}@example.com`)
          : this.placeholder("account", raw, (n) => `account-${n}`);
      case "project":
        return this.placeholder("project", raw, (n) => `project-${n}`);
      case "value":
        return UUID_FIELDS.has(role.field) && UUID_SHAPE.test(normal)
          ? this.uuid(normal)
          : this.text(raw);
      case "num":
        return this.text(raw);
      case "key": {
        const { base, uuid } = resourceBase(normal);
        return role.kind === "resource" && uuid !== undefined && RESOURCES.has(base)
          ? `${base}/${this.uuid(uuid)}`
          : this.placeholder("key", raw, (n) => `key-${n}`);
      }
    }
  }

  clean(doc: Json): Json {
    return rewrite(doc, this.schema, (text, role) =>
      keeps(this.vocab, role, text) ? text : this.replace(role, text),
    );
  }
}

function parseJson(text: string): Json | undefined {
  try {
    return JSON.parse(text) as Json;
  } catch {
    return undefined;
  }
}

function render(doc: Json): string {
  return `${JSON.stringify(doc, null, 2)}\n`;
}

function lineLocator(text: string): (token: string) => string {
  let cursor = 0;
  return (token) => {
    const encoded = JSON.stringify(token);
    const start = text.indexOf(encoded, cursor);
    if (start < 0) return "line unknown";
    cursor = start + encoded.length;
    return `line ${text.slice(0, start).split("\n").length}`;
  };
}

export function violations(
  name: string,
  doc: Json,
  text: string,
  schema: Schema,
  vocab: Vocab,
): string[] {
  const found = new Set<string>();
  const locate = lineLocator(text);
  if (field(doc, "schema") !== SCHEMA) found.add(`${name}: schema is not ${SCHEMA}`);
  rewrite(doc, schema, (value, role) => {
    const line = locate(value);
    if (!keeps(vocab, role, value)) found.add(`${name}: ${violationKind(value)} at ${line}`);
    return value;
  });
  const roles = everyRole(vocab);
  const known = new Set([...schema.records.values()].flatMap((fields) => [...fields.keys()]));
  text.split("\n").forEach((rawLine, index) => {
    for (const literal of rawLine.matchAll(/"(?:[^"\\]|\\.)*"/g)) {
      const value = parseJson(literal[0]);
      if (
        typeof value === "string" &&
        !known.has(value) &&
        !roles.some((role) => keeps(vocab, role, value))
      ) {
        found.add(`${name}: ${violationKind(value)} at line ${index + 1}`);
      }
    }
  });
  return [...found];
}

type Tree = { readonly files: string[]; readonly problems: string[] };

async function fixtureTree(dir: string, prefix = ""): Promise<Tree> {
  const tree: Tree = { files: [], problems: [] };
  const entries = (await readdir(dir, { withFileTypes: true })).sort((a, b) =>
    a.name.localeCompare(b.name),
  );
  for (const entry of entries) {
    const relative = `${prefix}${entry.name}`;
    if (entry.isSymbolicLink()) {
      tree.problems.push(`${relative}: symlink`);
    } else if (entry.isDirectory()) {
      const inner = await fixtureTree(join(dir, entry.name), `${relative}/`);
      tree.files.push(...inner.files);
      tree.problems.push(...inner.problems);
    } else if (!entry.isFile()) {
      tree.problems.push(`${relative}: not a regular file`);
    } else if (entry.name.endsWith(".json")) {
      tree.files.push(relative);
    } else {
      tree.problems.push(`${relative}: not a .json file`);
    }
  }
  return tree;
}

async function loadRules(): Promise<{ schema: Schema; vocab: Vocab }> {
  const wire = await Bun.file(WIRE).text();
  const model = await Bun.file(MODEL).text();
  return { schema: parseWire(wire), vocab: buildVocab(wire, model) };
}

async function check(): Promise<number> {
  const { schema, vocab } = await loadRules();
  const tree = await fixtureTree(FIXTURES);
  if (tree.files.length === 0) {
    console.error("no fixtures found");
    return 1;
  }
  const found = [...tree.problems];
  for (const name of tree.files) {
    const text = await Bun.file(join(FIXTURES, name)).text();
    const doc = parseJson(text);
    if (doc === undefined) {
      found.push(`${name}: not valid JSON`);
    } else {
      found.push(...violations(name, doc, text, schema, vocab));
    }
  }
  for (const line of found) console.error(line);
  console.log(`checked ${tree.files.length} fixtures, ${found.length} violations`);
  return found.length === 0 ? 0 : 1;
}

class CaptureError extends Error {}

async function capture(args: readonly string[], env: Record<string, string>): Promise<Json> {
  const bin = Bun.env.JACKIN_BIN ?? "jackin";
  const proc = Bun.spawn([bin, ...args], {
    env: { ...process.env, ...env },
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, code] = await Promise.all([new Response(proc.stdout).text(), proc.exited]);
  if (!ACCEPTED_EXIT_CODES.includes(code)) {
    throw new CaptureError(`${bin} ${args.join(" ")} exited with ${code}`);
  }
  const doc = parseJson(stdout);
  if (doc === undefined) throw new CaptureError(`${bin}: output is not a JSON document`);
  return doc;
}

function accountsOf(doc: Json): JsonObject[] {
  return list(field(doc, "accounts")).filter(isObject);
}

function deriveRefresh(snapshot: Json): Json {
  const doc = clone(snapshot);
  if (!isObject(doc)) throw new Error("snapshot is not an object");
  const accounts = accountsOf(doc);
  const generatedAt = Number(doc.generated_at);
  const [first, second, third] = accounts;
  if (first === undefined || second === undefined || third === undefined) {
    throw new Error("snapshot needs three accounts to derive the refresh fixture");
  }
  first.outcome = { state: "skipped", reason: "push_feed_only" };
  second.outcome = { state: "skipped", reason: "rate_limit_hold", retry_at: generatedAt + 600 };
  third.outcome = {
    state: "failed",
    kind: "rate_limited",
    message: DERIVED_TEXT.rateLimited,
    retry_at: generatedAt + 300,
    recovery: "retry_or_wait",
  };
  const states = accounts.map((a) => field(a.outcome, "state"));
  const skipped = states.filter((s) => s === "skipped").length;
  const failed = states.filter((s) => s === "failed").length;
  doc.summary = {
    total: accounts.length,
    refreshed: accounts.length - skipped - failed,
    skipped,
    failed,
    hubs_failed: 0,
  };
  return doc;
}

function deriveEvolved(source: Json): Json {
  const doc = clone(source);
  if (!isObject(doc)) throw new Error("usage is not an object");
  const accounts = accountsOf(doc).slice(0, 4);
  const [first, second, third] = accounts;
  if (first === undefined || second === undefined || third === undefined) {
    throw new Error("snapshot needs three accounts to derive the evolved fixture");
  }
  doc.accounts = accounts;
  doc.future_top_level = { added: DERIVED_TEXT.later, nested: [1, 2, 3] };
  first.shiny_new_field = 1;
  first.acquisition = FUTURE.acquisition;
  first.freshness = FUTURE.freshness;
  first.outcome = {
    state: "failed",
    kind: FUTURE.failureKind,
    message: DERIVED_TEXT.unknownKind,
    retry_at: Number(doc.generated_at) + 60,
    recovery: FUTURE.recovery,
  };
  second.outcome = { state: "skipped", reason: FUTURE.skipReason };
  const usage = isObject(third.usage) ? third.usage : { resources: {} };
  third.usage = usage;
  const resources = isObject(usage.resources) ? usage.resources : {};
  usage.resources = resources;
  resources.telemetry = { kind: FUTURE.readingKind, unit: "count", used: 3 };
  resources.wallet = { kind: "amount", unit: "usd", amount: "12.50", currency: "USD" };
  resources.cap = {
    kind: "quota",
    unit: "count",
    used: "1234.5",
    limit: "2000",
    expires_at: 1796900000,
    status: FUTURE.readingStatus,
    rolled_over: true,
    new_measure: DERIVED_TEXT.later,
  };
  const rows = list(doc.spend_priority).filter(isObject);
  const row = rows[0];
  if (row !== undefined) {
    row.route = FUTURE.route;
    row.urgency = FUTURE.urgency;
    row.kind = FUTURE.spendKind;
    const steps = list(row.steps).filter(isObject);
    if (steps[0] !== undefined) steps[0].kind = FUTURE.stepKind;
  }
  const catalog = list(doc.providers).filter(isObject);
  if (catalog[0] !== undefined) catalog[0].status = FUTURE.catalogStatus;
  return doc;
}

async function lstatOrUndefined(
  path: string,
): Promise<Awaited<ReturnType<typeof lstat>> | undefined> {
  try {
    return await lstat(path);
  } catch (error) {
    if (error instanceof Error && "code" in error && error.code === "ENOENT") return undefined;
    throw error;
  }
}

async function committedAccountCount(): Promise<number> {
  const path = join(FIXTURES, "snapshot.json");
  const stat = await lstatOrUndefined(path);
  if (stat === undefined || !stat.isFile()) return 0;
  return accountsOf(parseJson(await Bun.file(path).text()) ?? null).length;
}

async function publish(rendered: ReadonlyMap<string, string>): Promise<void> {
  const root = await lstatOrUndefined(FIXTURES);
  if (root === undefined || !root.isDirectory()) {
    throw new CaptureError("the fixtures path is not a directory");
  }
  for (const entry of await readdir(FIXTURES, { withFileTypes: true })) {
    if (entry.isDirectory() && entry.name.startsWith(STAGING)) {
      await rm(join(FIXTURES, entry.name), { recursive: true, force: true });
    }
  }
  const stage = await mkdtemp(join(FIXTURES, STAGING));
  try {
    for (const [name, text] of rendered) {
      await writeFile(join(stage, name), text, { flag: "wx" });
      const target = await lstatOrUndefined(join(FIXTURES, name));
      if (target !== undefined && !target.isFile()) {
        throw new CaptureError(`${name}: the fixture path is not a regular file`);
      }
    }
    for (const name of rendered.keys()) {
      await rename(join(stage, name), join(FIXTURES, name));
      console.log(`wrote ${name}`);
    }
  } finally {
    await rm(stage, { recursive: true, force: true });
  }
}

async function record(allowProfileChange: boolean): Promise<number> {
  const { schema, vocab } = await loadRules();
  const scratch = await mkdtemp(join(tmpdir(), "jackin-empty-"));
  const empty = {
    HOME: scratch,
    XDG_CONFIG_HOME: join(scratch, "config"),
    XDG_DATA_HOME: join(scratch, "data"),
    XDG_STATE_HOME: join(scratch, "state"),
    XDG_CACHE_HOME: join(scratch, "cache"),
  };
  try {
    const raw = new Map<string, Json>([
      ["snapshot.json", await capture(["usage", "snapshot", "--json"], {})],
      ["details.json", await capture(["usage", "details", "--json"], {})],
      ["usage.json", await capture(["usage", "--json"], {})],
      ["empty.json", await capture(["usage", "--json"], empty)],
      ["refresh-empty.json", await capture(["usage", "refresh", "--json"], empty)],
    ]);
    const sanitizer = new Sanitizer(raw.values(), schema, vocab);
    const clean = new Map<string, Json>(
      [...raw].map(([name, doc]) => [name, sanitizer.clean(doc)]),
    );
    const snapshot = clean.get("snapshot.json");
    if (snapshot === undefined) throw new Error("snapshot was not captured");
    clean.set("refresh.json", deriveRefresh(snapshot));
    const usage = clean.get("usage.json");
    if (usage === undefined) throw new Error("usage was not captured");
    clean.set("evolved.json", deriveEvolved(usage));
    const rendered = new Map<string, string>([...clean].map(([name, doc]) => [name, render(doc)]));
    const found = [...clean].flatMap(([name, doc]) =>
      violations(name, doc, rendered.get(name) ?? "", schema, vocab),
    );
    if (found.length > 0) {
      for (const line of found) console.error(line);
      console.error(`${found.length} violations in sanitised fixtures, nothing written`);
      return 1;
    }
    const before = await committedAccountCount();
    const after = accountsOf(snapshot).length;
    if (before > 0 && before !== after && !allowProfileChange) {
      console.error(
        `the recording has ${after} accounts but the pinned profile has ${before}; nothing written (see --help, --allow-profile-change)`,
      );
      return 1;
    }
    await publish(rendered);
    return 0;
  } catch (error) {
    if (error instanceof CaptureError) {
      console.error(error.message);
      return 1;
    }
    throw error;
  } finally {
    await rm(scratch, { recursive: true, force: true });
  }
}

type Command =
  | { readonly tag: "check" }
  | { readonly tag: "record"; readonly allowProfileChange: boolean }
  | { readonly tag: "help" };

function parseCommand(args: readonly string[]): Command | undefined {
  if (args.includes("--help")) return { tag: "help" };
  const flags = new Set(args);
  if (flags.size !== args.length) return undefined;
  if (flags.delete("--check")) return flags.size === 0 ? { tag: "check" } : undefined;
  const allowProfileChange = flags.delete("--allow-profile-change");
  return flags.size === 0 ? { tag: "record", allowProfileChange } : undefined;
}

if (import.meta.main) {
  const command = parseCommand(process.argv.slice(2));
  if (command === undefined) {
    console.error(HELP);
    process.exit(2);
  }
  if (command.tag === "help") {
    console.log(HELP);
    process.exit(0);
  }
  if (command.tag === "check") process.exit(await check());
  const recorded = await record(command.allowProfileChange);
  process.exit(recorded === 0 ? await check() : recorded);
}
