// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { lstat, mkdtemp, readdir, rename, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
type JsonObject = { [key: string]: Json };

const FIXTURES = fileURLToPath(new URL("../tests/fixtures/", import.meta.url));
const WIRE_SCHEMA = new URL("./wire-schema.json", import.meta.url);
const SCHEMA = 4;
const ACCEPTED_EXIT_CODES: readonly number[] = [0, 4];
const STAGING = ".recording-";

export const HELP = `usage: bun tools/record-fixtures.ts [--check | --allow-profile-change]

Records the usage fixtures of jackin-usage-client from a live jackin and writes them
under tests/fixtures. Every scalar is default-deny.

Strings: when recording, a raw string survives only as a constant: a value of the enum that
tools/wire-schema.json gives that field, an entry of the vocabularies listed in this tool
(provider ids and names, plans, units, currencies, the label "default", metric, resource and
period names, day keys and as_of), or a decimal of at most 12 significant digits in a numeric text
field. Every other raw string, one that already looks like a placeholder included (account-42,
text-7), becomes a fresh placeholder, numbered in first-seen order: text-N, account-N,
userN@example.com, key-N, project-N, a zero-prefixed uuid, with N of at most 4 digits. The
placeholder shapes are accepted only when --check reads a rendered file, never in the raw
output of jackin. The detail line of a reset grant keeps its
"Reset N · kind · " prefix and the rest becomes text-N. Any numeric string of a numeric
text field that is not a decimal of at most 12 significant digits in the amount domain
(over the cap, negative, too large) becomes "0": it stays decodable and keeps no digits.

Numbers: a number survives only under a key that tools/wire-schema.json declares numeric (or one of
this tool's own extra numeric fields: oldest_reset_at and period_start, and in evolved.json
nested and shiny_new_field), inside the domain of that key and within the digit cap of that
domain. The caps follow what jackin emits (crates/usage/jackin-usage/src/export.rs):
  required_pct_per_hour               round2 there: at most 2 decimals, below 10^6
                                      (8 significant digits)
  timestamps                          integers from 2020-01-01 to 2100-01-01 (10 digits)
  rank, parallel_count, account_count, summary counts, the remaining of a reset grant,
  the schema number                   integers below 10^4 (4 digits)
  observedDays, expectedDays,
  observed_days, expected_days        integers up to 3660 (4 digits)
  exponent                            an integer from -18 to 18 (2 digits)
  utilization                         0..=100 (12 significant digits): used / limit, which
                                      jackin falls back to unclamped, so an account over its
                                      limit can exceed 1; the domain admits that
  percentages 0..=100, fractions 0..=1, amounts, usd, token counts, durations and every
  other count                         non-negative and below 10^12, 12 significant digits;
                                      jackin copies these from the provider or computes them
                                      unrounded
An out-of-domain number is rounded to its cap or replaced by the lowest value of its domain;
a number anywhere else is dropped. Booleans survive only under a bool key, null only under an
Option key. A recording logs how many numbers it rewrote or dropped, never their values.

Residual bound: a number inside its domain and its cap is kept as it is. A quantity in the
last group can therefore still carry up to 12 significant digits, a timestamp 10, and a
spend-pace figure 8. The tool cannot tell such a quantity from an identifier of that length,
so a reviewer reads the numeric diff of a regeneration.

Reading the schema: this tool parses no Rust. tools/wire-schema.json is the JSON Schema of the
wire types, written by the unit test wire::schema::committed_wire_schema_is_current of
this crate (UPDATE_WIRE_SCHEMA=1 rewrites it; a stale file fails that test). It supplies the
field names (serde renames applied), the enum values of string fields, and the numeric types
(integer or number, with the format and minimum). The loader is default-deny. It implements:
$ref to #/definitions, type (one type besides null), format (the schemars integer and float
formats; uuid and numeric on strings), minimum, maximum, enum (strings only), items,
properties, required (checked against properties, not enforced), additionalProperties (a
schema), anyOf, oneOf, allOf (objects only) and the annotations $schema, title, description
and default. Any other keyword, type or format, a recursive type, a $ref outside
#/definitions or a boolean schema fails the load, naming the JSON pointer. Every numeric
field, Num included, needs a domain entry in this tool, and the domain must fit the numeric
type of the wire; a Num value is read in the amount domain whatever its entry says, so the
entry records that the field holds a quantity, reviewed on purpose.

Extra fields: fields this tool knows that wire-schema.json does not declare keep their own kind:
oldest_reset_at and period_start are timestamps (the caps above), auto_renew and
claw_enabled are booleans, the rest are text.

Extra vocabulary of the derived fixtures: evolved.json and refresh.json hold constructed
values (a future enum value, an added field) that no real jackin emits. They are allowed
only in the file of that name; every other file, and every other value of those files,
follows the rule above. evolved.json alone also allows the constructed numbers nested and
shiny_new_field (counts, at most 12 digits, only in that file); a number of that name
anywhere else is outside the schema.

Keys: an object key survives only as a field of wire-schema.json, an extra field of this tool, a
metric, resource or period name of its vocabulary, a key-N placeholder, or a day. A day key
is a real calendar date (YYYY-MM-DD, so 2026-02-30 and 4155-55-12 are not) from 2020-01-01 to
2100-01-01, the range of the timestamps. Any other key becomes key-N. A duplicate key in
the output of jackin, or in a fixture, is refused.

  --check                 apply the same rules to every file under tests/fixtures, each
                          literal against its own position, and fail on any scalar outside
                          them and on any duplicate key; needs no reference data
  --allow-profile-change  accept a recording whose shape (account count, accounts per
                          provider and spend rows of snapshot.json, reset grants of
                          details.json) differs from the committed fixtures, or when
                          there is no committed snapshot.json with accounts to compare to

Writing: every file is first written under a staging directory, then renamed into place
one by one. An interrupted run (crash or signal) during the renames can leave fixtures of two generations;
rerun the recording, which converges (pass --allow-profile-change again if the profile
changed), before committing.

Regenerating the fixtures:
  1. Run on a machine whose jackin holds the pinned profile: 22 accounts across 15
     providers (4 claude, 3 codex, 3 openai-platform, 1 anthropic-platform, 1 boundless), 17 spend rows,
     13 reset grants, 3 accounts with history. tests/decode.rs, tests/values.rs and
     tests/drift.rs pin it.
  2. JACKIN_BIN=<path to jackin> bun tools/record-fixtures.ts
  3. The tool refuses to write when the shape of the recording differs from the committed
     fixtures, and when no committed snapshot.json with accounts exists. Change the profile
     only on purpose: update the pinned counts in tests/*.rs, then pass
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
  start: "paused",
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
  "anthropic-platform",
  "antigravity",
  "boundless",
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
  "Anthropic API",
  "Boundless",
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

const RESET_KINDS: readonly string[] = ["full", "weekly", "fable"];

const STATIC_VOCAB: Readonly<Record<string, readonly string[]>> = {
  provider: [...PROVIDER_IDS, ...PROVIDER_NAMES],
  id: PROVIDER_IDS,
  name: PROVIDER_NAMES,
  plan: [
    "Enterprise",
    "GLM Coding Max",
    "Go Plus",
    "Google AI Ultra",
    "Max Unlimited",
    "Mega Unlimited",
    "Muse Code Max",
    "Pay-as-you-go",
    "Pro 200",
    "SuperGrok Heavy",
    "Team",
    "Team 5x",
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
  kind: RESET_KINDS,
  credit_source: ["profile", "profile + admin API estimate"],
  clears: ["seven_day", "seven_day_overage_included"],
};

type DomainName =
  | "timestamp"
  | "percent"
  | "fraction"
  | "amount"
  | "count"
  | "small"
  | "days"
  | "exponent"
  | "round2";

type Domain = {
  readonly min: number;
  readonly max: number;
  readonly integer: boolean;
  readonly digits: number;
  readonly decimals?: number;
};

const DOMAINS: Readonly<Record<DomainName, Domain>> = {
  timestamp: { min: 1_577_836_800, max: 4_102_444_800, integer: true, digits: 10 },
  percent: { min: 0, max: 100, integer: false, digits: 12 },
  fraction: { min: 0, max: 1, integer: false, digits: 12 },
  amount: { min: 0, max: 999_999_999_999, integer: false, digits: 12 },
  count: { min: 0, max: 999_999_999_999, integer: true, digits: 12 },
  small: { min: 0, max: 9999, integer: true, digits: 4 },
  days: { min: 0, max: 3660, integer: true, digits: 4 },
  exponent: { min: -18, max: 18, integer: true, digits: 2 },
  round2: { min: 0, max: 999_999.99, integer: false, digits: 8, decimals: 2 },
};

const FIELD_DOMAINS: Readonly<Record<string, DomainName>> = {
  used: "amount",
  limit: "amount",
  available: "amount",
  amount: "amount",
  value: "amount",
  totals: "amount",
  by_model: "amount",
  today: "amount",
  thisWeek: "amount",
  thisMonth: "amount",
  prior30Days: "amount",
  schema: "small",
  generated_at: "timestamp",
  fetched_at: "timestamp",
  expires_at: "timestamp",
  next_expires_at: "timestamp",
  expiresAt: "timestamp",
  retry_at: "timestamp",
  starts_at: "timestamp",
  resets_at: "timestamp",
  deadline_at: "timestamp",
  start_by: "timestamp",
  available_at: "timestamp",
  at: "timestamp",
  from: "timestamp",
  until: "timestamp",
  created_at: "timestamp",
  provider_resets_at: "timestamp",
  used_percent_before: "percent",
  used_percent_after: "percent",
  returned_percent: "percent",
  remaining_percent: "percent",
  base_remaining_percent: "percent",
  utilization: "percent",
  remaining_fraction: "fraction",
  remaining_ms: "count",
  age_seconds: "count",
  boost_permille: "count",
  window_seconds: "count",
  remaining: "small",
  rank: "small",
  parallel_count: "small",
  account_count: "small",
  total: "small",
  refreshed: "small",
  skipped: "small",
  failed: "small",
  hubs_failed: "small",
  observedDays: "days",
  expectedDays: "days",
  observed_days: "days",
  expected_days: "days",
  exponent: "exponent",
  usd: "amount",
  monthly_usd: "small",
  remaining_usd: "amount",
  per_day: "amount",
  required_pct_per_hour: "round2",
};

type ExtraKind = "text" | "bool" | DomainName;

type Extras = Readonly<Record<string, ExtraKind>>;

type FileRules = {
  readonly vocab: Readonly<Record<string, readonly string[]>>;
  readonly extras: Extras;
  readonly resources: readonly string[];
};

const FILE_RULES: Readonly<Record<string, FileRules>> = {
  "evolved.json": {
    vocab: {
      acquisition: [FUTURE.acquisition],
      freshness: [FUTURE.freshness],
      kind: [FUTURE.failureKind, FUTURE.spendKind, FUTURE.stepKind, FUTURE.readingKind],
      recovery: [FUTURE.recovery],
      reason: [FUTURE.skipReason],
      route: [FUTURE.route],
      start: [FUTURE.start],
      status: [FUTURE.readingStatus, FUTURE.catalogStatus],
      message: [DERIVED_TEXT.unknownKind],
      new_measure: [DERIVED_TEXT.later],
      added: [DERIVED_TEXT.later],
    },
    extras: {
      future_top_level: "text",
      added: "text",
      nested: "count",
      shiny_new_field: "count",
      new_measure: "text",
    },
    resources: ["cap", "telemetry", "wallet"],
  },
  "refresh.json": {
    vocab: { message: [DERIVED_TEXT.rateLimited] },
    extras: {},
    resources: [],
  },
};

const EXTRA_FIELDS: Extras = {
  authMethod: "text",
  auto_renew: "bool",
  claw_enabled: "bool",
  credit_source: "text",
  currency: "text",
  model: "text",
  oldest_reset_at: "timestamp",
  overage: "bool",
  period_start: "timestamp",
  plan_status: "text",
  project: "text",
  region: "text",
  spare: "bool",
  team_credits: "amount",
  window: "text",
};

const METRICS: ReadonlySet<string> = new Set([
  "byokSpend",
  "cacheReadTokens",
  "credits",
  "inputTokens",
  "outputTokens",
  "reasoningTokens",
  "spend",
  "tokens",
  "turns",
  "usageValue",
]);

const RESOURCES: ReadonlySet<string> = new Set([
  "3p-5h",
  "3p-weekly",
  "balance",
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
  "tokenPlan",
  "unlimited",
  "webSearches",
  "weekly",
  "window",
]);

const EMAIL_PATH = "accounts.account.email";
const LABEL_PATHS: ReadonlySet<string> = new Set([
  "accounts.account.label",
  "spend_priority.account",
]);
const DEFAULT_LABEL = "default";
const NO_EMAIL_LABEL = "no email";

const MAX_PLACEHOLDER = 9999;
const TEXT_PLACEHOLDER = /^text-[1-9]\d{0,3}$/;
const EMAIL_PLACEHOLDER = /^user[1-9]\d{0,3}@example\.com$/;
const ACCOUNT_PLACEHOLDER = /^(?:account-[1-9]\d{0,3}|user[1-9]\d{0,3}@example\.com)$/;
const PROJECT_PLACEHOLDER = /^project-[1-9]\d{0,3}$/;
const KEY_PLACEHOLDER = /^key-[1-9]\d{0,3}$/;
const UUID_PLACEHOLDER = /^00000000-0000-4000-8000-0{8}\d{4}$/;
const UUID_SHAPE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const UUID_SUFFIX = /^(.+)\/([0-9a-f-]{36})$/i;
const NUMERIC = /^-?\d+(?:\.\d+)?(?:[eE][-+]?\d{1,3})?$/;
const RESET_LINE = /^Reset ([1-9]\d{0,3}) · ([a-z_]+) · ([\s\S]+)$/;
const RESET_LINE_PLACEHOLDER = /^Reset [1-9]\d{0,3} · ([a-z_]+) · text-[1-9]\d{0,3}$/;
const PERIOD = /^(?:today|yesterday|last\d{1,3})$/;
const DAY = /^(\d{4})-(\d{2})-(\d{2})$/;

function isDay(text: string): boolean {
  const m = DAY.exec(text);
  if (m === null) return false;
  const [year, month, day] = [Number(m[1]), Number(m[2]), Number(m[3])];
  const date = new Date(Date.UTC(year, month - 1, day));
  const seconds = date.getTime() / 1000;
  return (
    date.getUTCFullYear() === year &&
    date.getUTCMonth() === month - 1 &&
    date.getUTCDate() === day &&
    seconds >= DOMAINS.timestamp.min &&
    seconds <= DOMAINS.timestamp.max
  );
}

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

class SchemaError extends Error {}

type Span = { readonly integer: boolean; readonly min: number; readonly max: number };

type Text = {
  readonly values: ReadonlySet<string> | undefined;
  readonly format: "uuid" | "numeric" | undefined;
};

export type Type = {
  readonly nullable: boolean;
  readonly number: Span | undefined;
  readonly text: Text | undefined;
  readonly bool: boolean;
  readonly list: Type | undefined;
  readonly map: Type | undefined;
  readonly record: ReadonlyMap<string, Type> | undefined;
};

const NOTHING: Type = {
  nullable: false,
  number: undefined,
  text: undefined,
  bool: false,
  list: undefined,
  map: undefined,
  record: undefined,
};

const SCHEMA_FILE = "wire-schema.json";
const ANNOTATIONS = ["$schema", "title", "description", "default"];
const COMBINATORS = ["anyOf", "oneOf", "allOf"];
const NODE_KEYWORDS: ReadonlySet<string> = new Set([
  ...ANNOTATIONS,
  ...COMBINATORS,
  "$ref",
  "type",
  "format",
  "minimum",
  "maximum",
  "enum",
  "items",
  "properties",
  "required",
  "additionalProperties",
]);
const KEYWORDS_OF_TYPE: Readonly<Record<string, readonly string[]>> = {
  object: ["properties", "required", "additionalProperties"],
  array: ["items"],
  string: ["enum", "format"],
  integer: ["format", "minimum", "maximum"],
  number: ["format", "minimum", "maximum"],
  boolean: [],
};
const STRUCTURAL = [
  "format",
  "minimum",
  "maximum",
  "enum",
  "items",
  "properties",
  "required",
  "additionalProperties",
];
const TEXT_FORMATS: ReadonlySet<string> = new Set(["uuid", "numeric"]);

const WIDE: Span = { integer: false, min: -Number.MAX_VALUE, max: Number.MAX_VALUE };

function whole(bits: number, signed: boolean): Span {
  const limit = 2 ** (signed ? bits - 1 : bits);
  return { integer: true, min: signed ? -limit : 0, max: limit - 1 };
}

const NUMBER_FORMATS: Readonly<Record<string, Span>> = {
  int8: whole(8, true),
  int16: whole(16, true),
  int32: whole(32, true),
  int64: whole(64, true),
  int128: whole(128, true),
  int: whole(64, true),
  uint8: whole(8, false),
  uint16: whole(16, false),
  uint32: whole(32, false),
  uint64: whole(64, false),
  uint128: whole(128, false),
  uint: whole(64, false),
  float: { integer: false, min: -3.4028235e38, max: 3.4028235e38 },
  double: WIDE,
};

const DEFINITION = /^#\/definitions\/([A-Za-z0-9_]+)$/;

function refuse(pointer: string, why: string): never {
  throw new SchemaError(`${SCHEMA_FILE}${pointer}: ${why}`);
}

function schemaObject(node: unknown, pointer: string): { readonly [key: string]: unknown } {
  if (typeof node !== "object" || node === null || Array.isArray(node)) {
    return refuse(pointer, "a schema must be an object");
  }
  return node as { readonly [key: string]: unknown };
}

function schemaArray(value: unknown, pointer: string): readonly unknown[] {
  return Array.isArray(value) && value.length > 0
    ? (value as unknown[])
    : refuse(pointer, "expected a non-empty array");
}

function both<T>(a: T | undefined, b: T | undefined, join: (a: T, b: T) => T): T | undefined {
  return a === undefined ? b : b === undefined ? a : join(a, b);
}

function merge(a: Type, b: Type, pointer: string): Type {
  if (a.record !== undefined && b.map !== undefined) {
    return refuse(pointer, "an object with properties and an object with a map are merged");
  }
  if (a.map !== undefined && b.record !== undefined) {
    return refuse(pointer, "an object with properties and an object with a map are merged");
  }
  return {
    nullable: a.nullable || b.nullable,
    number: both(a.number, b.number, (x, y) =>
      x.integer === y.integer
        ? { integer: x.integer, min: Math.min(x.min, y.min), max: Math.max(x.max, y.max) }
        : refuse(pointer, "an integer and a float are merged"),
    ),
    text: both(a.text, b.text, (x, y) =>
      x.format === y.format
        ? {
            format: x.format,
            values:
              x.values === undefined || y.values === undefined
                ? undefined
                : new Set([...x.values, ...y.values]),
          }
        : refuse(pointer, "strings of two formats are merged"),
    ),
    bool: a.bool || b.bool,
    list: both(a.list, b.list, (x, y) => merge(x, y, pointer)),
    map: both(a.map, b.map, (x, y) => merge(x, y, pointer)),
    record: both(a.record, b.record, (x, y) => {
      const fields = new Map(x);
      for (const [key, type] of y) {
        const known = fields.get(key);
        fields.set(key, known === undefined ? type : merge(known, type, `${pointer}/${key}`));
      }
      return fields;
    }),
  };
}

function numberSpan(node: { readonly [key: string]: unknown }, kind: string, pointer: string): Span {
  const { format, minimum, maximum } = node;
  let span: Span = { ...WIDE, integer: kind === "integer" };
  if (format !== undefined) {
    const known =
      typeof format === "string" && Object.hasOwn(NUMBER_FORMATS, format)
        ? NUMBER_FORMATS[format]
        : undefined;
    if (known === undefined) {
      return refuse(`${pointer}/format`, "this numeric format is not implemented");
    }
    if (known.integer !== span.integer) {
      return refuse(`${pointer}/format`, `the format does not fit type ${kind}`);
    }
    span = known;
  }
  for (const [key, value] of [
    ["minimum", minimum],
    ["maximum", maximum],
  ] as const) {
    if (value !== undefined && typeof value !== "number") {
      return refuse(`${pointer}/${key}`, "expected a number");
    }
  }
  return {
    integer: span.integer,
    min: typeof minimum === "number" ? Math.max(span.min, minimum) : span.min,
    max: typeof maximum === "number" ? Math.min(span.max, maximum) : span.max,
  };
}

function textPart(node: { readonly [key: string]: unknown }, pointer: string): Text {
  const { format, enum: values } = node;
  if (format !== undefined && (typeof format !== "string" || !TEXT_FORMATS.has(format))) {
    return refuse(`${pointer}/format`, "this string format is not implemented");
  }
  if (values !== undefined) {
    const listed = schemaArray(values, `${pointer}/enum`);
    if (!listed.every((value) => typeof value === "string")) {
      return refuse(`${pointer}/enum`, "an enum of strings only is implemented");
    }
    return {
      format: format as Text["format"],
      values: new Set(listed as string[]),
    };
  }
  return { format: format as Text["format"], values: undefined };
}

type Reader = {
  readonly definitions: { readonly [key: string]: unknown };
  readonly done: Map<string, Type>;
  readonly open: Set<string>;
};

function readDefinition(name: string, pointer: string, reader: Reader): Type {
  const cached = reader.done.get(name);
  if (cached !== undefined) return cached;
  if (reader.open.has(name)) return refuse(pointer, "a recursive type is not implemented");
  reader.open.add(name);
  const type = readNode(reader.definitions[name], `#/definitions/${name}`, reader, false);
  reader.open.delete(name);
  reader.done.set(name, type);
  return type;
}

function readRef(reference: string, pointer: string, reader: Reader): Type {
  const name = DEFINITION.exec(reference)?.[1];
  if (name === undefined || !Object.hasOwn(reader.definitions, name)) {
    return refuse(`${pointer}/$ref`, "only a reference to a definition of this file is implemented");
  }
  return readDefinition(name, `${pointer}/$ref`, reader);
}

function readBody(
  node: { readonly [key: string]: unknown },
  kind: string,
  pointer: string,
  reader: Reader,
): Type {
  switch (kind) {
    case "object": {
      const { properties, additionalProperties, required } = node;
      if ((properties === undefined) === (additionalProperties === undefined)) {
        return refuse(pointer, "an object needs properties or additionalProperties, not both");
      }
      if (additionalProperties !== undefined) {
        const of = readNode(additionalProperties, `${pointer}/additionalProperties`, reader, false);
        return { ...NOTHING, map: of };
      }
      const declared = schemaObject(properties, `${pointer}/properties`);
      const fields = new Map<string, Type>();
      for (const [key, child] of Object.entries(declared)) {
        fields.set(key, readNode(child, `${pointer}/properties/${key}`, reader, false));
      }
      if (required !== undefined) {
        const names = schemaArray(required, `${pointer}/required`);
        if (!names.every((name) => typeof name === "string" && fields.has(name))) {
          return refuse(`${pointer}/required`, "a required name is not a declared property");
        }
      }
      return { ...NOTHING, record: fields };
    }
    case "array": {
      if (node.items === undefined) return refuse(pointer, "an array needs items");
      return { ...NOTHING, list: readNode(node.items, `${pointer}/items`, reader, false) };
    }
    case "string":
      return { ...NOTHING, text: textPart(node, pointer) };
    case "integer":
    case "number":
      return { ...NOTHING, number: numberSpan(node, kind, pointer) };
    case "boolean":
      return { ...NOTHING, bool: true };
    default:
      return refuse(`${pointer}/type`, `type "${kind}" is not implemented`);
  }
}

function readNode(raw: unknown, pointer: string, reader: Reader, root: boolean): Type {
  const node = schemaObject(raw, pointer);
  for (const key of Object.keys(node)) {
    if (!NODE_KEYWORDS.has(key) && !(root && key === "definitions")) {
      return refuse(`${pointer}/${key}`, "this schema keyword is not implemented");
    }
  }
  if (node.$ref !== undefined) {
    const extra = Object.keys(node).find((key) => key !== "$ref" && !ANNOTATIONS.includes(key));
    if (extra !== undefined) return refuse(`${pointer}/${extra}`, "a $ref stands alone");
    if (typeof node.$ref !== "string") return refuse(`${pointer}/$ref`, "expected a string");
    return readRef(node.$ref, pointer, reader);
  }
  const declared = node.type === undefined ? [] : [node.type].flat();
  if (!declared.every((kind) => typeof kind === "string")) {
    return refuse(`${pointer}/type`, "expected a type name or a list of them");
  }
  const kinds = (declared as string[]).filter((kind) => kind !== "null");
  const [kind, ...more] = kinds;
  if (more.length > 0) return refuse(`${pointer}/type`, "only one type besides null is implemented");
  const applicable = kind === undefined ? [] : (KEYWORDS_OF_TYPE[kind] ?? []);
  const stray = STRUCTURAL.find((key) => node[key] !== undefined && !applicable.includes(key));
  if (stray !== undefined) return refuse(`${pointer}/${stray}`, "this keyword does not fit the type");
  let type: Type =
    kind === undefined ? NOTHING : readBody(node, kind, pointer, reader);
  type = { ...type, nullable: declared.includes("null") };
  let combined = false;
  for (const keyword of COMBINATORS) {
    const alternatives = node[keyword];
    if (alternatives === undefined) continue;
    combined = true;
    schemaArray(alternatives, `${pointer}/${keyword}`).forEach((alternative, index) => {
      const at = `${pointer}/${keyword}/${index}`;
      const read = readNode(alternative, at, reader, false);
      if (keyword === "allOf" && read.record === undefined) {
        refuse(at, "allOf is implemented for objects with properties only");
      }
      type = merge(type, read, at);
    });
  }
  if (kind === undefined && !combined && !declared.includes("null")) {
    return refuse(pointer, "a schema without type, $ref or combinator is not implemented");
  }
  return type;
}

function reachableFields(
  type: Type,
  path: string,
  seen: Set<Type>,
  each: (path: string, key: string, field: Type) => void,
): void {
  if (seen.has(type)) return;
  seen.add(type);
  for (const [key, field] of type.record ?? []) {
    const at = path === "" ? key : `${path}.${key}`;
    each(path, key, field);
    reachableFields(field, at, seen, each);
  }
  if (type.list !== undefined) reachableFields(type.list, `${path}[]`, seen, each);
  if (type.map !== undefined) reachableFields(type.map, `${path}{}`, seen, each);
}

function numeric(type: Type): Span | undefined {
  if (type.text?.format === "numeric") return { ...WIDE };
  if (type.number !== undefined) return type.number;
  const inner = type.list ?? type.map;
  return inner === undefined ? undefined : numeric(inner);
}

function classifyNumbers(root: Type): void {
  const missing = new Set<string>();
  reachableFields(root, "", new Set(), (path, key, field) => {
    const span = numeric(field);
    if (span === undefined) return;
    const name = Object.hasOwn(FIELD_DOMAINS, key) ? FIELD_DOMAINS[key] : undefined;
    const domain = name === undefined ? undefined : DOMAINS[name];
    const at = path === "" ? key : `${path}.${key}`;
    if (domain === undefined) missing.add(`no number domain for ${at}`);
    else if (domain.min < span.min || domain.max > span.max) {
      missing.add(`the domain of ${at} is wider than its wire type`);
    }
  });
  if (missing.size > 0) throw new SchemaError([...missing].join("; "));
}

export function loadSchema(text: string): Type {
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    throw new SchemaError(`${SCHEMA_FILE} is not valid JSON`);
  }
  const root = schemaObject(parsed, "#");
  const definitions = schemaObject(root.definitions ?? {}, "#/definitions");
  const reader: Reader = { definitions, done: new Map(), open: new Set() };
  for (const name of Object.keys(definitions)) {
    readDefinition(name, `#/definitions/${name}`, reader);
  }
  const type = readNode(root, "#", reader, true);
  if (type.record === undefined) throw new SchemaError(`${SCHEMA_FILE}#: the root is not an object`);
  classifyNumbers(type);
  return type;
}

type KeyKind = "field" | "metric" | "resource" | "period" | "day" | "data";

type Role =
  | {
      readonly tag: "value";
      readonly field: string;
      readonly values: ReadonlySet<string> | undefined;
      readonly uuid: boolean;
    }
  | { readonly tag: "num" }
  | { readonly tag: "email" }
  | { readonly tag: "label" }
  | { readonly tag: "project" }
  | { readonly tag: "key"; readonly kind: KeyKind };

export type Vocab = ReadonlyMap<string, ReadonlySet<string>>;

export type Rules = {
  readonly schema: Type;
  readonly vocab: Vocab;
  readonly extras: Extras;
  readonly resources: ReadonlySet<string>;
};

export function buildRules(schemaText: string): Rules {
  return {
    schema: loadSchema(schemaText),
    vocab: new Map(Object.entries(STATIC_VOCAB).map(([key, values]) => [key, new Set(values)])),
    extras: EXTRA_FIELDS,
    resources: new Set(RESOURCES),
  };
}

export function rulesFor(base: Rules, file: string): Rules {
  const extra = Object.hasOwn(FILE_RULES, file) ? FILE_RULES[file] : undefined;
  if (extra === undefined) return base;
  const vocab = new Map([...base.vocab].map(([key, values]) => [key, new Set(values)]));
  for (const [key, values] of Object.entries(extra.vocab)) {
    const into = vocab.get(key) ?? new Set<string>();
    for (const value of values) into.add(value);
    vocab.set(key, into);
  }
  return {
    schema: base.schema,
    vocab,
    extras: { ...base.extras, ...extra.extras },
    resources: new Set([...base.resources, ...extra.resources]),
  };
}

function mapKeyKind(of: Type, leaf: string): KeyKind {
  if (of.record === undefined && of.map === undefined && of.list === undefined) return "metric";
  if (leaf === "resources") return "resource";
  if (leaf === "ranges") return "period";
  return leaf === "days" ? "day" : "data";
}

type Slot = {
  readonly domain: Domain | undefined;
  readonly bool: boolean;
  readonly nullable: boolean;
};

function own<T>(table: Readonly<Record<string, T>>, key: string): T | undefined {
  return Object.hasOwn(table, key) ? table[key] : undefined;
}

function slotOf(rules: Rules, type: Type | undefined, leaf: string): Slot {
  if (type === undefined) {
    const extra = own(rules.extras, leaf);
    const domain =
      extra === undefined || extra === "text" || extra === "bool" ? undefined : DOMAINS[extra];
    return { domain, bool: extra === "bool", nullable: false };
  }
  const { nullable, number } = type;
  if (type.text?.format === "numeric") return { domain: DOMAINS.amount, bool: false, nullable };
  const named = number === undefined ? undefined : own(FIELD_DOMAINS, leaf);
  return {
    domain:
      number === undefined || named === undefined
        ? undefined
        : { ...DOMAINS[named], integer: DOMAINS[named].integer || number.integer },
    bool: type.bool,
    nullable,
  };
}

function significantDigits(text: string): number {
  const mantissa = text.replace(/^[-+]/, "").split(/[eE]/)[0] ?? "";
  return mantissa.replace(".", "").replace(/^0+/, "").length;
}

function decimalPlaces(text: string): number {
  const [mantissa = "", exponent = "0"] = text.replace(/^[-+]/, "").split(/[eE]/);
  const fraction = mantissa.split(".")[1] ?? "";
  return Math.max(0, fraction.length - Number(exponent));
}

function withinCap(text: string, domain: Domain): boolean {
  const exponent = /[eE][-+]?(\d+)$/.exec(text)?.[1];
  if (exponent !== undefined && exponent.length > 3) return false;
  return (
    significantDigits(text) <= domain.digits &&
    (domain.decimals === undefined || decimalPlaces(text) <= domain.decimals)
  );
}

function inDomain(value: number, domain: Domain, raw?: string): boolean {
  return (
    Number.isFinite(value) &&
    value >= domain.min &&
    value <= domain.max &&
    (!domain.integer || Number.isInteger(value)) &&
    withinCap(String(value), domain) &&
    (raw === undefined || withinCap(raw, domain))
  );
}

function roundToCap(value: number, domain: Domain): number {
  if (!Number.isFinite(value)) return value;
  const digits = Number(value.toPrecision(domain.digits));
  return domain.decimals === undefined ? digits : Number(digits.toFixed(domain.decimals));
}

const DROP = Symbol("drop");

type Scalar = number | boolean | null;

type Site = {
  readonly line: number;
  readonly keyLine: number;
  readonly raw: string | undefined;
};

type Sites = WeakMap<object, Map<string | number, Site>>;

type Where = { readonly line: number | undefined; readonly raw: string | undefined };

const NOWHERE: Where = { line: undefined, raw: undefined };

type Visitor = {
  readonly text: (text: string, role: Role, line: number | undefined) => string;
  readonly scalar: (value: Scalar, slot: Slot, where: Where) => Json | typeof DROP;
};

function rewrite(doc: Json, rules: Rules, visit: Visitor, sites?: Sites): Json {
  const walk = (
    v: Json,
    type: Type | undefined,
    trail: readonly string[],
    where: Where,
  ): Json | typeof DROP => {
    const leaf = trail[trail.length - 1] ?? "";
    if (typeof v === "string") return visit.text(v, valueRole(type, trail, leaf), where.line);
    if (Array.isArray(v)) {
      const at = sites?.get(v);
      return v
        .map((entry, index) => walk(entry, type?.list, trail, whereOf(at?.get(index))))
        .filter((entry): entry is Json => entry !== DROP);
    }
    if (!isObject(v)) return visit.scalar(v, slotOf(rules, type, leaf), where);
    const out: JsonObject = {};
    const at = sites?.get(v);
    const of = type?.map;
    for (const [key, child] of Object.entries(v)) {
      const known = type?.record?.get(key);
      const site = at?.get(key);
      const name =
        known !== undefined
          ? key
          : visit.text(
              key,
              { tag: "key", kind: of === undefined ? "field" : mapKeyKind(of, leaf) },
              site?.keyLine,
            );
      const value = walk(
        child,
        of ?? known,
        of === undefined ? [...trail, key] : trail,
        whereOf(site),
      );
      if (value === DROP) continue;
      if (Object.hasOwn(out, name)) {
        throw new CaptureError("two keys of one object map to the same output key; nothing written");
      }
      out[name] = value;
    }
    return out;
  };
  const result = walk(doc, rules.schema, [], NOWHERE);
  return result === DROP ? null : result;
}

function whereOf(site: Site | undefined): Where {
  return site === undefined ? NOWHERE : { line: site.line, raw: site.raw };
}

type Located = {
  readonly doc: Json;
  readonly sites: Sites;
  readonly duplicates: readonly number[];
};

function parseLocated(text: string): Located {
  const sites: Sites = new WeakMap();
  const duplicates: number[] = [];
  let at = 0;
  let line = 1;
  let raw: string | undefined;
  const skip = (): void => {
    while (at < text.length) {
      const c = text[at];
      if (c === "\n") line += 1;
      else if (c !== " " && c !== "\t" && c !== "\r") return;
      at += 1;
    }
  };
  const token = (): string => {
    const start = at;
    if (text[at] === '"') {
      at += 1;
      while (at < text.length && text[at] !== '"') at += text[at] === "\\" ? 2 : 1;
      at += 1;
    } else {
      while (at < text.length && !",]} \t\r\n".includes(text[at] ?? "")) at += 1;
    }
    return text.slice(start, at);
  };
  const entries = (close: string, each: (index: number) => void): void => {
    skip();
    if (text[at] === close) {
      at += 1;
      return;
    }
    for (let index = 0; ; index += 1) {
      skip();
      each(index);
      skip();
      at += 1;
      if (text[at - 1] === close) return;
    }
  };
  const value = (): Json => {
    skip();
    const open = text[at];
    if (open === "{") {
      at += 1;
      const out: JsonObject = {};
      const map = new Map<string | number, Site>();
      sites.set(out, map);
      entries("}", () => {
        const keyLine = line;
        const key = JSON.parse(token()) as string;
        skip();
        at += 1;
        skip();
        const valueLine = line;
        const child = value();
        if (map.has(key)) duplicates.push(keyLine);
        map.set(key, { line: valueLine, keyLine, raw });
        Object.defineProperty(out, key, {
          value: child,
          enumerable: true,
          writable: true,
          configurable: true,
        });
      });
      raw = undefined;
      return out;
    }
    if (open === "[") {
      at += 1;
      const out: Json[] = [];
      const map = new Map<string | number, Site>();
      sites.set(out, map);
      entries("]", (index) => {
        const valueLine = line;
        out.push(value());
        map.set(index, { line: valueLine, keyLine: valueLine, raw });
      });
      raw = undefined;
      return out;
    }
    const literal = token();
    const parsed = JSON.parse(literal) as Json;
    raw = typeof parsed === "number" ? literal : undefined;
    return parsed;
  };
  const doc = value();
  return { doc, sites, duplicates };
}

function valueRole(type: Type | undefined, trail: readonly string[], leaf: string): Role {
  const path = trail.join(".");
  if (path === EMAIL_PATH) return { tag: "email" };
  if (LABEL_PATHS.has(path)) return { tag: "label" };
  if (leaf === "project") return { tag: "project" };
  if (type?.text?.format === "numeric") return { tag: "num" };
  return {
    tag: "value",
    field: leaf,
    values: type?.text?.values,
    uuid: type?.text?.format === "uuid",
  };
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

type ResourceKey = { readonly base: string; readonly uuid: string | undefined };

function resourceKey(
  rules: Rules,
  text: string,
  suffixOk: (uuid: string) => boolean,
): ResourceKey | undefined {
  const parts = resourceBase(text);
  return rules.resources.has(parts.base) && (parts.uuid === undefined || suffixOk(parts.uuid))
    ? parts
    : undefined;
}

function numericText(text: string): boolean {
  return NUMERIC.test(text) && inDomain(Number(text), DOMAINS.amount, text);
}

function resetLine(text: string): { n: string; kind: string; rest: string } | undefined {
  const m = RESET_LINE.exec(text);
  const [, n, kind, rest] = m ?? [];
  return n !== undefined && kind !== undefined && rest !== undefined && RESET_KINDS.includes(kind)
    ? { n, kind, rest }
    : undefined;
}

function keepsConstant(rules: Rules, role: Role, text: string): boolean {
  switch (role.tag) {
    case "email":
      return false;
    case "label":
      return text === "" || text === DEFAULT_LABEL || text === NO_EMAIL_LABEL;
    case "project":
      return false;
    case "num":
      return numericText(text);
    case "value":
      return (
        (role.field === "as_of" && isDay(text)) ||
        role.values?.has(text) === true ||
        rules.vocab.get(role.field)?.has(text) === true
      );
    case "key":
      switch (role.kind) {
        case "field":
          return Object.hasOwn(rules.extras, text);
        case "metric":
          return METRICS.has(text);
        case "resource":
          return resourceKey(rules, text, () => false) !== undefined;
        case "period":
          return PERIOD.test(text);
        case "day":
          return isDay(text);
        case "data":
          return false;
      }
  }
}

function placeholderShaped(rules: Rules, role: Role, text: string): boolean {
  switch (role.tag) {
    case "email":
      return EMAIL_PLACEHOLDER.test(text);
    case "label":
      return ACCOUNT_PLACEHOLDER.test(text);
    case "project":
      return PROJECT_PLACEHOLDER.test(text);
    case "num":
      return TEXT_PLACEHOLDER.test(text);
    case "value": {
      const reset = role.field === "details" ? RESET_LINE_PLACEHOLDER.exec(text) : null;
      return (
        TEXT_PLACEHOLDER.test(text) ||
        (reset?.[1] !== undefined && RESET_KINDS.includes(reset[1])) ||
        (role.uuid && UUID_PLACEHOLDER.test(text))
      );
    }
    case "key":
      return (
        KEY_PLACEHOLDER.test(text) ||
        (role.kind === "resource" &&
          resourceKey(rules, text, (uuid) => UUID_PLACEHOLDER.test(uuid)) !== undefined)
      );
  }
}

function rendered(rules: Rules, role: Role, text: string): boolean {
  return keepsConstant(rules, role, text) || placeholderShaped(rules, role, text);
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
  rewritten = 0;
  dropped = 0;
  private readonly counts = new Map<string, number>();
  private readonly issued = new Map<string, string>();
  private readonly taken = new Set<string>();

  constructor(
    documents: Iterable<Json>,
    private readonly rules: Rules,
  ) {
    for (const doc of documents) {
      rewrite(doc, rules, {
        text: (text, role) => {
          if (keepsConstant(rules, role, text)) this.taken.add(text);
          return text;
        },
        scalar: (value) => value,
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
      if (n > MAX_PLACEHOLDER) {
        throw new CaptureError(
          `more than ${MAX_PLACEHOLDER} distinct ${kind} values; nothing written`,
        );
      }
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

  private numericString(raw: string): string | undefined {
    if (!NUMERIC.test(raw.trim())) return undefined;
    this.rewritten += 1;
    return String(DOMAINS.amount.min);
  }

  private replace(role: Role, raw: string): string {
    const normal = normalize(raw);
    switch (role.tag) {
      case "email":
        return this.placeholder("email", raw, (n) => `user${n}@example.com`);
      case "label":
        return normal.includes("@")
          ? this.placeholder("email", raw, (n) => `user${n}@example.com`)
          : this.placeholder("account", raw, (n) => `account-${n}`);
      case "project":
        return this.placeholder("project", raw, (n) => `project-${n}`);
      case "value": {
        if (role.uuid && UUID_SHAPE.test(normal)) return this.uuid(normal);
        const reset = role.field === "details" ? resetLine(raw) : undefined;
        return reset === undefined
          ? this.text(raw)
          : `Reset ${reset.n} · ${reset.kind} · ${this.text(reset.rest)}`;
      }
      case "num":
        return this.numericString(raw) ?? this.text(raw);
      case "key": {
        const key = role.kind === "resource" ? resourceKey(this.rules, normal, () => true) : undefined;
        return key?.uuid !== undefined
          ? `${key.base}/${this.uuid(key.uuid)}`
          : this.placeholder("key", raw, (n) => `key-${n}`);
      }
    }
  }

  private scalar(value: Scalar, slot: Slot): Json | typeof DROP {
    if (typeof value === "number") {
      if (slot.domain === undefined) {
        this.dropped += 1;
        return DROP;
      }
      const rounded = roundToCap(value, slot.domain);
      const kept = inDomain(rounded, slot.domain) ? rounded : slot.domain.min;
      if (!Object.is(kept, value)) this.rewritten += 1;
      return kept;
    }
    if (typeof value === "boolean") return slot.bool ? value : DROP;
    return slot.nullable ? value : DROP;
  }

  clean(doc: Json): Json {
    return rewrite(doc, this.rules, {
      text: (text, role) =>
        keepsConstant(this.rules, role, text) ? text : this.replace(role, text),
      scalar: (value, slot) => this.scalar(value, slot),
    });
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

function scalarKind(value: Scalar, slot: Slot, raw: string | undefined): string | undefined {
  if (typeof value === "number") {
    const { domain } = slot;
    if (domain === undefined) return "number outside the schema";
    if (inDomain(value, domain, raw)) return undefined;
    const text = raw ?? String(value);
    return Number.isFinite(value) && !withinCap(text, domain)
      ? "number with too many digits"
      : "number outside its domain";
  }
  if (typeof value === "boolean") return slot.bool ? undefined : "boolean outside the schema";
  return slot.nullable ? undefined : "null outside the schema";
}

export function violations(name: string, text: string, rules: Rules): string[] {
  if (parseJson(text) === undefined) return [`${name}: not valid JSON`];
  const { doc, sites, duplicates } = parseLocated(text);
  const found = new Set<string>();
  for (const line of duplicates) found.add(`${name}: duplicate key at line ${line}`);
  if (field(doc, "schema") !== SCHEMA) found.add(`${name}: schema is not ${SCHEMA}`);
  const at = (line: number | undefined): string =>
    line === undefined ? "line unknown" : `line ${line}`;
  rewrite(
    doc,
    rules,
    {
      text: (value, role, line) => {
        if (!rendered(rules, role, value)) {
          found.add(`${name}: ${violationKind(value)} at ${at(line)}`);
        }
        return value;
      },
      scalar: (value, slot, where) => {
        const kind = scalarKind(value, slot, where.raw);
        if (kind !== undefined) found.add(`${name}: ${kind} at ${at(where.line)}`);
        return value;
      },
    },
    sites,
  );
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

async function loadRules(): Promise<Rules> {
  return buildRules(await Bun.file(WIRE_SCHEMA).text());
}

async function check(): Promise<number> {
  const rules = await loadRules();
  const tree = await fixtureTree(FIXTURES);
  if (tree.files.length === 0) {
    console.error("no fixtures found");
    return 1;
  }
  const found = [...tree.problems];
  for (const name of tree.files) {
    const text = await Bun.file(join(FIXTURES, name)).text();
    found.push(...violations(name, text, rulesFor(rules, name)));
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
  const [duplicate] = parseLocated(stdout).duplicates;
  if (duplicate !== undefined) {
    throw new CaptureError(`${bin}: output has a duplicate key at line ${duplicate}`);
  }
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
    row.start = FUTURE.start;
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

type ProfileShape = {
  readonly accounts: number;
  readonly providers: readonly (readonly [string, number])[];
  readonly spendRows: number;
  readonly resetGrants: number;
};

function resetGrants(details: Json): number {
  return accountsOf(details).reduce(
    (sum, account) => sum + list(field(account.usage, "resets")).length,
    0,
  );
}

function profileShape(snapshot: Json, details: Json): ProfileShape {
  const accounts = accountsOf(snapshot);
  const perProvider = new Map<string, number>();
  for (const account of accounts) {
    const provider = field(account.account, "provider");
    const name = typeof provider === "string" ? provider : "";
    perProvider.set(name, (perProvider.get(name) ?? 0) + 1);
  }
  return {
    accounts: accounts.length,
    providers: [...perProvider].sort(([a], [b]) => a.localeCompare(b)),
    spendRows: list(field(snapshot, "spend_priority")).length,
    resetGrants: resetGrants(details),
  };
}

async function committedJson(name: string): Promise<Json> {
  const path = join(FIXTURES, name);
  const stat = await lstatOrUndefined(path);
  if (stat === undefined || !stat.isFile()) return null;
  return parseJson(await Bun.file(path).text()) ?? null;
}

async function committedShape(): Promise<ProfileShape | undefined> {
  const shape = profileShape(
    await committedJson("snapshot.json"),
    await committedJson("details.json"),
  );
  return shape.accounts > 0 ? shape : undefined;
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
  const rules = await loadRules();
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
    const sanitizer = new Sanitizer(raw.values(), rules);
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
    const found = [...rendered].flatMap(([name, text]) =>
      violations(name, text, rulesFor(rules, name)),
    );
    if (found.length > 0) {
      for (const line of found) console.error(line);
      console.error(`${found.length} violations in sanitised fixtures, nothing written`);
      return 1;
    }
    if (allowProfileChange) {
      console.log("profile shape check skipped (--allow-profile-change)");
    } else {
      const before = await committedShape();
      const after = profileShape(snapshot, clean.get("details.json") ?? null);
      if (before === undefined) {
        console.error(
          "there is no committed snapshot.json with accounts to compare the recording to; nothing written (see --help, --allow-profile-change)",
        );
        return 1;
      }
      if (JSON.stringify(before) !== JSON.stringify(after)) {
        console.error(
          `the recording has the shape ${JSON.stringify(after)} but the pinned profile has ${JSON.stringify(before)}; nothing written (see --help, --allow-profile-change)`,
        );
        return 1;
      }
    }
    await publish(rendered);
    console.log(
      `rewrote ${sanitizer.rewritten} out-of-domain numbers, dropped ${sanitizer.dropped} numbers outside the schema`,
    );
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
  try {
    if (command.tag === "check") process.exit(await check());
    const recorded = await record(command.allowProfileChange);
    process.exit(recorded === 0 ? await check() : recorded);
  } catch (error) {
    if (!(error instanceof SchemaError)) throw error;
    console.error(error.message);
    process.exit(1);
  }
}
