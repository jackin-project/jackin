// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, resolve } from "node:path";

export type FixtureUuid = string & { readonly __brand: "FixtureUuid" };

export type JsonObject = { readonly [key: string]: JsonValue };

export type JsonValue =
  | null
  | boolean
  | number
  | string
  | readonly JsonValue[]
  | JsonObject;

export type FixtureViolation =
  | {
      readonly kind: "disallowed_email";
      readonly file: string;
      readonly pointer: string;
      readonly email: string;
      readonly domain: string;
    }
  | {
      readonly kind: "disallowed_uuid";
      readonly file: string;
      readonly pointer: string;
      readonly uuid: string;
    }
  | {
      readonly kind: "invalid_json";
      readonly file: string;
      readonly pointer: string;
      readonly detail: string;
    }
  | {
      readonly kind: "io_error";
      readonly file: string;
      readonly pointer: string;
      readonly detail: string;
    };

export type ValidationReport = {
  readonly filesChecked: number;
  readonly violations: readonly FixtureViolation[];
};

const FIXTURE_UUID_COUNT = 99;
const EMAIL_PATTERN = /[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/g;
const UUID_PATTERN = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi;
const SUBDOMAIN_PATTERN = /^[a-z0-9-]+(?:\.[a-z0-9-]+)*\.example\.invalid$/;

export const DEFAULT_SCENARIOS_DIR = join(import.meta.dir, "scenarios");

function buildAllowedFixtureUuids(): readonly string[] {
  const uuids: string[] = [];
  for (let index = 1; index <= FIXTURE_UUID_COUNT; index += 1) {
    const suffix = String(index).padStart(4, "0");
    uuids.push(`1000${suffix}-0000-4000-8000-00000000${suffix}`);
  }
  return uuids;
}

export const ALLOWED_FIXTURE_UUID_LIST: readonly string[] = buildAllowedFixtureUuids();
export const ALLOWED_FIXTURE_UUIDS: ReadonlySet<string> = new Set(ALLOWED_FIXTURE_UUID_LIST);

export function isAllowedFixtureUuid(candidate: string): candidate is FixtureUuid {
  return ALLOWED_FIXTURE_UUIDS.has(candidate.toLowerCase());
}

export function isAllowedFixtureEmailDomain(domain: string): boolean {
  const normalized = domain.toLowerCase();
  return normalized === "example.invalid" || SUBDOMAIN_PATTERN.test(normalized);
}

export function isJsonObject(value: JsonValue | undefined): value is JsonObject {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function toJsonValue(raw: unknown): JsonValue | undefined {
  if (
    raw === null ||
    typeof raw === "boolean" ||
    typeof raw === "number" ||
    typeof raw === "string"
  ) {
    return raw;
  }
  if (Array.isArray(raw)) {
    const items: JsonValue[] = [];
    for (const item of raw) {
      const normalized = toJsonValue(item);
      if (normalized === undefined) {
        return undefined;
      }
      items.push(normalized);
    }
    return items;
  }
  if (typeof raw === "object") {
    const record: { [key: string]: JsonValue } = {};
    for (const [key, entry] of Object.entries(raw)) {
      const normalized = toJsonValue(entry);
      if (normalized === undefined) {
        return undefined;
      }
      Object.defineProperty(record, key, {
        value: normalized,
        enumerable: true,
        configurable: true,
        writable: true,
      });
    }
    return record;
  }
  return undefined;
}

export function parseJsonStrict(
  text: string,
): { readonly ok: true; readonly value: JsonValue } | { readonly ok: false; readonly detail: string } {
  try {
    const parsed: unknown = JSON.parse(text);
    const value = toJsonValue(parsed);
    if (value === undefined) {
      return { ok: false, detail: "unsupported non-JSON value" };
    }
    return { ok: true, value };
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    return { ok: false, detail };
  }
}

function escapeJsonPointerToken(token: string): string {
  return token.replaceAll("~", "~0").replaceAll("/", "~1");
}

function scanEmails(params: {
  readonly text: string;
  readonly file: string;
  readonly pointer: string;
  readonly violations: FixtureViolation[];
}): void {
  const { text, file, pointer, violations } = params;
  const pattern = new RegExp(EMAIL_PATTERN.source, "g");
  let match: RegExpExecArray | null = pattern.exec(text);
  while (match !== null) {
    const email = match[0];
    const atIndex = email.indexOf("@");
    const domain = atIndex >= 0 ? email.slice(atIndex + 1) : "";
    if (!isAllowedFixtureEmailDomain(domain)) {
      violations.push({
        kind: "disallowed_email",
        file,
        pointer,
        email,
        domain,
      });
    }
    if (text[pattern.lastIndex] === "@" && atIndex >= 0) {
      pattern.lastIndex = match.index + atIndex + 1;
    }
    match = pattern.exec(text);
  }
}

function scanUuids(params: {
  readonly text: string;
  readonly file: string;
  readonly pointer: string;
  readonly violations: FixtureViolation[];
}): void {
  const { text, file, pointer, violations } = params;
  for (const match of text.matchAll(UUID_PATTERN)) {
    const uuid = match[0];
    if (!isAllowedFixtureUuid(uuid)) {
      violations.push({
        kind: "disallowed_uuid",
        file,
        pointer,
        uuid,
      });
    }
  }
}

function scanString(params: {
  readonly text: string;
  readonly file: string;
  readonly pointer: string;
  readonly violations: FixtureViolation[];
}): void {
  scanEmails(params);
  scanUuids(params);
}

function scanJsonValue(params: {
  readonly value: JsonValue;
  readonly file: string;
  readonly pointer: string;
  readonly violations: FixtureViolation[];
}): void {
  const { value, file, pointer, violations } = params;
  if (typeof value === "string") {
    scanString({ text: value, file, pointer, violations });
    return;
  }
  if (value === null || typeof value === "boolean" || typeof value === "number") {
    return;
  }
  if (Array.isArray(value)) {
    for (let index = 0; index < value.length; index += 1) {
      const item = value[index];
      if (item !== undefined) {
        scanJsonValue({
          value: item,
          file,
          pointer: `${pointer}/${index}`,
          violations,
        });
      }
    }
    return;
  }
  for (const [key, entry] of Object.entries(value)) {
    const childPointer = `${pointer}/${escapeJsonPointerToken(key)}`;
    scanString({
      text: key,
      file,
      pointer: `${childPointer} (key)`,
      violations,
    });
    scanJsonValue({
      value: entry,
      file,
      pointer: childPointer,
      violations,
    });
  }
}

export function checkJsonValue(value: JsonValue, file: string): FixtureViolation[] {
  const violations: FixtureViolation[] = [];
  scanJsonValue({ value, file, pointer: "", violations });
  return violations;
}

export function checkJsonText(text: string, file: string): FixtureViolation[] {
  const parsed = parseJsonStrict(text);
  if (!parsed.ok) {
    return [
      {
        kind: "invalid_json",
        file,
        pointer: "/",
        detail: parsed.detail,
      },
    ];
  }
  return checkJsonValue(parsed.value, file);
}

function collectFilesFromDir(dirPath: string, files: string[]): void {
  const entries = readdirSync(dirPath, { withFileTypes: true }).sort((a, b) =>
    a.name.localeCompare(b.name),
  );
  for (const entry of entries) {
    if (entry.name.startsWith(".")) {
      continue;
    }
    const fullPath = join(dirPath, entry.name);
    if (entry.isDirectory()) {
      collectFilesFromDir(fullPath, files);
    } else if (entry.isFile() && entry.name.endsWith(".json")) {
      files.push(fullPath);
    }
  }
}

export function checkPath(targetPath: string): ValidationReport {
  const resolved = resolve(targetPath);
  const violations: FixtureViolation[] = [];
  let stat;
  try {
    stat = statSync(resolved);
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    return {
      filesChecked: 0,
      violations: [
        {
          kind: "io_error",
          file: resolved,
          pointer: "/",
          detail,
        },
      ],
    };
  }

  const files: string[] = [];
  if (stat.isFile()) {
    files.push(resolved);
  } else if (stat.isDirectory()) {
    collectFilesFromDir(resolved, files);
  } else {
    return {
      filesChecked: 0,
      violations: [
        {
          kind: "io_error",
          file: resolved,
          pointer: "/",
          detail: "path is neither a file nor a directory",
        },
      ],
    };
  }

  for (const file of files) {
    try {
      const content = readFileSync(file, "utf8");
      violations.push(...checkJsonText(content, file));
    } catch (error) {
      const detail = error instanceof Error ? error.message : String(error);
      violations.push({
        kind: "io_error",
        file,
        pointer: "/",
        detail,
      });
    }
  }

  return {
    filesChecked: files.length,
    violations,
  };
}

export function validateScenarioTree(paths: readonly string[]): ValidationReport {
  const targets = paths.length > 0 ? paths : [DEFAULT_SCENARIOS_DIR];
  let filesChecked = 0;
  const violations: FixtureViolation[] = [];
  for (const target of targets) {
    const report = checkPath(target);
    filesChecked += report.filesChecked;
    violations.push(...report.violations);
  }
  if (filesChecked === 0 && violations.length === 0) {
    violations.push({
      kind: "io_error",
      file: targets.join(", "),
      pointer: "/",
      detail: "no .json fixture files found",
    });
  }
  return {
    filesChecked,
    violations,
  };
}

export function formatViolation(violation: FixtureViolation): string {
  switch (violation.kind) {
    case "disallowed_email":
      return `${violation.file} ${violation.pointer || "/"}: disallowed email "${violation.email}" (domain "${violation.domain}" must be example.invalid or *.example.invalid)`;
    case "disallowed_uuid":
      return `${violation.file} ${violation.pointer || "/"}: disallowed uuid "${violation.uuid}" (not in fixture allow-list)`;
    case "invalid_json":
      return `${violation.file} ${violation.pointer || "/"}: invalid JSON (${violation.detail})`;
    case "io_error":
      return `${violation.file} ${violation.pointer || "/"}: ${violation.detail}`;
    default: {
      const exhaustive: never = violation;
      return exhaustive;
    }
  }
}

export async function runCli(argv: readonly string[]): Promise<number> {
  const report = validateScenarioTree(argv);
  if (report.violations.length > 0) {
    const output = `${report.violations.map(formatViolation).join("\n")}\n`;
    await Bun.write(Bun.stderr, output);
    return 1;
  }
  await Bun.write(Bun.stdout, `Validated ${report.filesChecked} fixture file(s).\n`);
  return 0;
}

if (import.meta.main) {
  process.exit(await runCli(Bun.argv.slice(2)));
}
