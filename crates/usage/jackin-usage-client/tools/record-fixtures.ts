// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { mkdtemp, readdir, rename, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
type JsonObject = { [key: string]: Json };
type Counter = (typeof COUNTERS)[number];

const COUNTERS = ["label", "email", "uuid", "url", "token", "identity", "project"] as const;
const FIXTURES = new URL("../tests/fixtures/", import.meta.url);
const WIRE = new URL("../src/wire.rs", import.meta.url);
const SCHEMA = 3;
const ACCEPTED_EXIT_CODES: readonly number[] = [0, 4];

const SHAPE_SOURCE =
  "(?<uuid>[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})" +
  "|(?<email>[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\\.[A-Za-z]{2,})" +
  "|(?<url>https?:\\/\\/[^\\s\"'<>]+)" +
  "|(?<token>\\b(?:sk|pk|rk|ghp|gho|xox[abprs]|AIza)[-_A-Za-z0-9]{8,}|[A-Za-z0-9_-]{32,})";

// String fields whose values are protocol vocabulary, not user data. Account labels and identity
// tokens never rewrite them, so an account labelled "ok" cannot corrupt an outcome state.
export const PROTOCOL_VALUE_FIELDS: ReadonlySet<string> = new Set([
  "state",
  "kind",
  "reason",
  "recovery",
  "acquisition",
  "freshness",
  "provider",
  "id",
  "name",
  "unit",
  "status",
  "currency",
  "route",
  "urgency",
  "clears",
]);

const EMITTED_PLACEHOLDER = new RegExp(
  "(00000000-0000-4000-8000-\\d{12}|user\\d+@example\\.com|https://example\\.com/redacted-\\d+|" +
    "(?:account|person|project|token)-\\d+)",
);
const PLACEHOLDER_UUID = /^00000000-0000-4000-8000-\d{12}$/;
const PLACEHOLDER_LABEL = /^(?:user\d+@example\.com|account-\d+|person-\d+|default)$/;

function isObject(v: Json | undefined): v is JsonObject {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function escapeRe(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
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

// Reads the serde-visible field names of every wire struct and enum straight from wire.rs. A
// tagged enum contributes its tag and the fields of all its variants; a tuple variant contributes
// the fields of the type it wraps.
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

type Path = readonly (string | number)[];

function walk(
  value: Json,
  visit: (text: string, path: Path, isKey: boolean) => void,
  path: Path = [],
): void {
  if (typeof value === "string") {
    visit(value, path, false);
  } else if (Array.isArray(value)) {
    value.forEach((item, index) => walk(item, visit, [...path, index]));
  } else if (isObject(value)) {
    for (const [key, child] of Object.entries(value)) {
      visit(key, path, true);
      walk(child, visit, [...path, key]);
    }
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

function labelKind(path: Path): string | undefined {
  if (path.length === 4 && path[0] === "accounts" && path[2] === "account" && path[3] === "label") {
    return "account";
  }
  return path.length === 3 && path[0] === "spend_priority" && path[2] === "account"
    ? "spend_priority"
    : undefined;
}

function shapeViolation(m: RegExpMatchArray): string | undefined {
  const groups = m.groups ?? {};
  if (groups.uuid !== undefined && !PLACEHOLDER_UUID.test(m[0])) return "real-looking uuid";
  if (groups.email !== undefined && !m[0].endsWith("@example.com")) return "real email";
  if (groups.url !== undefined && !m[0].startsWith("https://example.com/"))
    return "non-placeholder url";
  return groups.token !== undefined ? "token-like string" : undefined;
}

export function violations(name: string, doc: Json, text: string): string[] {
  const found: string[] = [];
  const locate = lineLocator(text);
  if (field(doc, "schema") !== SCHEMA) found.push(`${name}: schema is not ${SCHEMA}`);
  walk(doc, (value, path, isKey) => {
    const line = locate(value);
    const report = (kind: string): void => {
      found.push(`${name}: ${kind} at ${line}`);
    };
    const label = isKey ? undefined : labelKind(path);
    if (label !== undefined && !PLACEHOLDER_LABEL.test(value)) {
      report(`${label} label is not a placeholder`);
    }
    for (const m of value.matchAll(new RegExp(SHAPE_SOURCE, "g"))) {
      const kind = shapeViolation(m);
      if (kind !== undefined && !text.includes(m[0])) report(kind);
    }
  });
  text.split("\n").forEach((rawLine, index) => {
    for (const m of rawLine.matchAll(new RegExp(SHAPE_SOURCE, "g"))) {
      const kind = shapeViolation(m);
      if (kind !== undefined) found.push(`${name}: ${kind} at line ${index + 1}`);
    }
  });
  return found;
}

async function check(): Promise<number> {
  const names = (await readdir(FIXTURES)).filter((n) => n.endsWith(".json")).sort();
  if (names.length === 0) {
    console.error("no fixtures found");
    return 1;
  }
  const found: string[] = [];
  for (const name of names) {
    const text = await Bun.file(new URL(name, FIXTURES)).text();
    const doc = parseJson(text);
    if (doc === undefined) {
      found.push(`${name}: not valid JSON`);
    } else {
      found.push(...violations(name, doc, text));
    }
  }
  for (const line of found) console.error(line);
  console.log(`checked ${names.length} fixtures, ${found.length} violations`);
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

export class Sanitizer {
  private readonly counts: Record<Counter, number> = {
    label: 0,
    email: 0,
    uuid: 0,
    url: 0,
    token: 0,
    identity: 0,
    project: 0,
  };
  private readonly placeholders = new Map<Counter, Map<string, string>>(
    COUNTERS.map((c) => [c, new Map()]),
  );
  private readonly labelToPlaceholder = new Map<string, string>();
  private readonly identityTokens = new Set<string>();
  private readonly accountLabels = new Set<string>();
  private readonly resourceLabels = new Set<string>();
  private labelAlt = "";
  private identityAlt = "";

  constructor(
    documents: Iterable<Json>,
    private readonly schema: Schema,
  ) {
    for (const doc of documents) this.collectLabels(doc);
    this.deriveIdentityTokens([...this.accountLabels, ...this.resourceLabels]);
    const sensitive = [
      ...this.accountLabels,
      ...[...this.resourceLabels].filter((l) => this.isSensitiveResourceLabel(l)),
    ];
    for (const label of new Set(sensitive)) {
      this.labelToPlaceholder.set(
        label,
        label.includes("@")
          ? this.placeholderFor("email", label, (n) => `user${n}@example.com`)
          : this.placeholderFor("label", label, (n) => `account-${n}`),
      );
    }
    this.labelAlt = [...this.labelToPlaceholder.keys()]
      .sort((a, b) => b.length - a.length)
      .map(escapeRe)
      .join("|");
    this.identityAlt = [...this.identityTokens]
      .sort((a, b) => b.length - a.length)
      .map(escapeRe)
      .join("|");
  }

  private placeholderFor(kind: Counter, key: string, make: (n: number) => string): string {
    const map = this.placeholders.get(kind);
    if (map === undefined) throw new Error(`no map for ${kind}`);
    const existing = map.get(key);
    if (existing !== undefined) return existing;
    this.counts[kind] += 1;
    const placeholder = make(this.counts[kind]);
    map.set(key, placeholder);
    return placeholder;
  }

  private collectLabels(v: Json): void {
    if (Array.isArray(v)) {
      for (const item of v) this.collectLabels(item);
    } else if (isObject(v)) {
      const isAccount = "id" in v && "provider" in v;
      for (const [key, child] of Object.entries(v)) {
        if (key === "label" && typeof child === "string") {
          (isAccount ? this.accountLabels : this.resourceLabels).add(child);
        }
        this.collectLabels(child);
      }
    }
  }

  private deriveIdentityTokens(labels: Iterable<string>): void {
    for (const label of labels) {
      if (label.includes("@")) {
        const [local = "", domain = ""] = label.split("@");
        const parts = domain.split(".");
        this.identityTokens.add(local.toLowerCase());
        const sld = parts[parts.length - 2];
        if (sld !== undefined) this.identityTokens.add(sld.toLowerCase());
      }
      for (const m of label.matchAll(/([^\s·]+)'s\b/g)) {
        if (m[1] !== undefined) this.identityTokens.add(m[1].toLowerCase());
      }
    }
    this.identityTokens.delete("");
  }

  private isSensitiveResourceLabel(label: string): boolean {
    if (label.includes("@") || /'s\b/.test(label)) return true;
    return label
      .toLowerCase()
      .split(/[^a-z0-9]+/)
      .some((w) => this.identityTokens.has(w));
  }

  private shapes(input: string, labels: boolean): string {
    const alt = labels ? this.labelAlt || "(?!)" : "(?!)";
    const re = new RegExp(`(?<label>${alt})|${SHAPE_SOURCE}`, "g");
    return input.replace(re, (...args: unknown[]) => {
      const match = args[0] as string;
      const groups = args[args.length - 1] as Record<string, string | undefined>;
      if (groups.label !== undefined) {
        const placeholder = this.labelToPlaceholder.get(match);
        if (placeholder === undefined) throw new Error("label without placeholder");
        return placeholder;
      }
      if (groups.uuid !== undefined) {
        return this.placeholderFor(
          "uuid",
          match,
          (n) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`,
        );
      }
      if (groups.email !== undefined) {
        return this.placeholderFor("email", match, (n) => `user${n}@example.com`);
      }
      if (groups.url !== undefined) {
        return this.placeholderFor("url", match, (n) => `https://example.com/redacted-${n}`);
      }
      return this.placeholderFor("token", match, (n) => `token-${n}`);
    });
  }

  private identity(input: string): string {
    if (this.identityAlt === "") return input;
    const token = new RegExp(`\\b(?:${this.identityAlt})\\b`, "gi");
    return input
      .split(EMITTED_PLACEHOLDER)
      .map((part, index) =>
        index % 2 === 1
          ? part
          : part.replace(token, (match: string) =>
              this.placeholderFor("identity", match.toLowerCase(), (n) => `person-${n}`),
            ),
      )
      .join("");
  }

  private text(input: string, protocol: boolean): string {
    const shaped = this.shapes(input, !protocol);
    return protocol ? shaped : this.identity(shaped);
  }

  clean(doc: Json): Json {
    return this.walk(doc, this.schema.root, undefined);
  }

  private walk(v: Json, expr: TypeExpr | undefined, field: string | undefined): Json {
    const shape = shapeOf(this.schema, expr);
    if (typeof v === "string") {
      return this.text(v, field !== undefined && PROTOCOL_VALUE_FIELDS.has(field));
    }
    if (Array.isArray(v)) {
      const item = shape?.tag === "list" ? shape.of : undefined;
      return v.map((entry) => this.walk(entry, item, field));
    }
    if (!isObject(v)) return v;
    const out: JsonObject = {};
    for (const [key, child] of Object.entries(v)) {
      const known = shape?.tag === "record" ? shape.fields.get(key) : undefined;
      const entry = shape?.tag === "map" ? shape.of : known;
      const value =
        key === "project" && typeof child === "string"
          ? this.placeholderFor("project", child, (n) => `project-${n}`)
          : this.walk(child, entry, shape?.tag === "map" ? field : key);
      out[this.key(key, shape)] = value;
    }
    return out;
  }

  private key(key: string, shape: Shape | undefined): string {
    if (shape?.tag === "record" && shape.fields.has(key)) return key;
    if (shape?.tag === "map" && shapeOf(this.schema, shape.of)?.tag === "scalar") {
      return this.text(key, true);
    }
    return this.text(key, false);
  }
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
    message: "the provider is rate limiting requests",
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
  doc.future_top_level = { added: "later", nested: [1, 2, 3] };
  first.shiny_new_field = 1;
  first.acquisition = "satellite_uplink";
  first.freshness = "quantum";
  first.outcome = {
    state: "failed",
    kind: "cosmic_ray",
    message: "a kind this client has never seen",
    retry_at: Number(doc.generated_at) + 60,
    recovery: "pray",
  };
  second.outcome = { state: "skipped", reason: "solar_eclipse" };
  const usage = isObject(third.usage) ? third.usage : { resources: {} };
  third.usage = usage;
  const resources = isObject(usage.resources) ? usage.resources : {};
  usage.resources = resources;
  resources.telemetry = { kind: "telemetry", unit: "count", used: 3 };
  resources.wallet = { kind: "amount", unit: "usd", amount: "12.50", currency: "USD" };
  resources.cap = {
    kind: "quota",
    unit: "count",
    used: "1234.5",
    limit: "2000",
    expires_at: 1796900000,
    status: "galactic",
    rolled_over: true,
    new_measure: "later",
  };
  const rows = list(doc.spend_priority).filter(isObject);
  const row = rows[0];
  if (row !== undefined) {
    row.route = "relay";
    row.urgency = "paused";
    row.kind = "teleport";
    const steps = list(row.steps).filter(isObject);
    if (steps[0] !== undefined) steps[0].kind = "wormhole";
  }
  const catalog = list(doc.providers).filter(isObject);
  if (catalog[0] !== undefined) catalog[0].status = "paused";
  return doc;
}

async function record(): Promise<number> {
  const schema = parseWire(await Bun.file(WIRE).text());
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
    const sanitizer = new Sanitizer(raw.values(), schema);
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
      violations(name, doc, rendered.get(name) ?? ""),
    );
    if (found.length > 0) {
      for (const line of found) console.error(line);
      console.error(`${found.length} violations in sanitised fixtures, nothing written`);
      return 1;
    }
    const staged = [...rendered].map(([name, text]) => ({ name, text, temp: `${name}.tmp` }));
    try {
      for (const { text, temp } of staged) await Bun.write(new URL(temp, FIXTURES), text);
      for (const { name, temp } of staged) {
        await rename(new URL(temp, FIXTURES), new URL(name, FIXTURES));
        console.log(`wrote ${name}`);
      }
    } finally {
      for (const { temp } of staged) await rm(new URL(temp, FIXTURES), { force: true });
    }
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

if (import.meta.main) {
  if (process.argv.includes("--check")) {
    process.exit(await check());
  }
  const recorded = await record();
  process.exit(recorded === 0 ? await check() : recorded);
}
