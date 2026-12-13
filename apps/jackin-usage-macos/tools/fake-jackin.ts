// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import {
  DEFAULT_SCENARIOS_DIR,
  isJsonObject,
  parseJsonStrict,
  type JsonObject,
  type JsonValue,
} from "./check-fixtures";

export type FakeCommand =
  | { readonly kind: "version" }
  | {
      readonly kind: "overview";
      readonly refresh: boolean;
      readonly scheduled: boolean;
      readonly accountId: string | null;
      readonly providerSlug: string | null;
    }
  | { readonly kind: "details"; readonly accountId: string | null };

export type ScenarioAccountEntry = {
  readonly id: string;
  readonly raw: JsonObject;
};

export type ScenarioDetails =
  | { readonly kind: "absent" }
  | { readonly kind: "other_schema"; readonly schema: number; readonly raw: JsonObject }
  | {
      readonly kind: "schema_3";
      readonly raw: JsonObject;
      readonly accounts: readonly ScenarioAccountEntry[];
    };

export type ScenarioEnvelope = {
  readonly exitCode: number;
  readonly stderr: string;
  readonly delayMs: number;
  readonly version: string | null;
  readonly overview: JsonObject | null;
  readonly details: ScenarioDetails;
};

type ParseResult<T> =
  | { readonly ok: true; readonly value: T }
  | { readonly ok: false; readonly message: string };

const SCENARIO_NAME_PATTERN = /^[a-z0-9][a-z0-9-]*$/;
const NON_NEGATIVE_INT_PATTERN = /^\d+$/;
const USAGE_HELP =
  "usage: jackin [--version | usage [refresh [--scheduled] [--account <uuid> | --provider <slug>]] --json | usage details --json [--account <uuid>]]";

export function parseFakeArgs(argv: readonly string[]): ParseResult<FakeCommand> {
  if (argv.length === 1 && argv[0] === "--version") {
    return { ok: true, value: { kind: "version" } };
  }
  if (argv.length === 0 || argv[0] !== "usage") {
    return { ok: false, message: USAGE_HELP };
  }

  let hasDetails = false;
  let hasRefresh = false;
  let hasScheduled = false;
  let hasJson = false;
  let accountId: string | null = null;
  let providerSlug: string | null = null;

  const rest = argv.slice(1);
  for (let index = 0; index < rest.length; index += 1) {
    const arg = rest[index];
    if (arg === undefined) {
      continue;
    }
    if (arg === "details") {
      if (hasDetails || hasRefresh) {
        return { ok: false, message: USAGE_HELP };
      }
      hasDetails = true;
    } else if (arg === "refresh") {
      if (hasDetails || hasRefresh) {
        return { ok: false, message: USAGE_HELP };
      }
      hasRefresh = true;
    } else if (arg === "--json") {
      hasJson = true;
    } else if (arg === "--refresh") {
      hasRefresh = true;
    } else if (arg === "--scheduled") {
      hasScheduled = true;
    } else if (arg === "--account") {
      if (accountId !== null) {
        return { ok: false, message: "error: duplicate --account flag" };
      }
      const next = rest[index + 1];
      if (next === undefined || next.length === 0 || next.startsWith("-")) {
        return { ok: false, message: "error: --account requires a value" };
      }
      accountId = next;
      index += 1;
    } else if (arg.startsWith("--account=")) {
      if (accountId !== null) {
        return { ok: false, message: "error: duplicate --account flag" };
      }
      const value = arg.slice("--account=".length);
      if (value.length === 0) {
        return { ok: false, message: "error: --account requires a value" };
      }
      accountId = value;
    } else if (arg === "--provider") {
      if (providerSlug !== null) {
        return { ok: false, message: "error: duplicate --provider flag" };
      }
      const next = rest[index + 1];
      if (next === undefined || next.length === 0 || next.startsWith("-")) {
        return { ok: false, message: "error: --provider requires a value" };
      }
      providerSlug = next;
      index += 1;
    } else if (arg.startsWith("--provider=")) {
      if (providerSlug !== null) {
        return { ok: false, message: "error: duplicate --provider flag" };
      }
      const value = arg.slice("--provider=".length);
      if (value.length === 0) {
        return { ok: false, message: "error: --provider requires a value" };
      }
      providerSlug = value;
    } else {
      return { ok: false, message: `error: unsupported argument "${arg}"\n${USAGE_HELP}` };
    }
  }

  if (!hasJson) {
    return { ok: false, message: `error: --json is required\n${USAGE_HELP}` };
  }
  if (hasDetails) {
    if (hasRefresh || hasScheduled || providerSlug !== null) {
      return { ok: false, message: USAGE_HELP };
    }
    return { ok: true, value: { kind: "details", accountId } };
  }
  if (!hasRefresh && (hasScheduled || accountId !== null || providerSlug !== null)) {
    return { ok: false, message: USAGE_HELP };
  }
  if (accountId !== null && providerSlug !== null) {
    return { ok: false, message: USAGE_HELP };
  }
  return {
    ok: true,
    value: {
      kind: "overview",
      refresh: hasRefresh,
      scheduled: hasScheduled,
      accountId,
      providerSlug,
    },
  };
}

export function resolveScenarioPath(params: {
  readonly scenarioEnv: string | undefined;
  readonly scenariosDir: string;
}): ParseResult<string> {
  const scenarioName = params.scenarioEnv === undefined ? "owner-shape" : params.scenarioEnv;
  if (!SCENARIO_NAME_PATTERN.test(scenarioName)) {
    return { ok: false, message: `error: unknown scenario "${scenarioName}"` };
  }
  const path = join(params.scenariosDir, `${scenarioName}.json`);
  if (!existsSync(path)) {
    return { ok: false, message: `error: unknown scenario "${scenarioName}"` };
  }
  return { ok: true, value: path };
}

export function resolveDelayOverride(raw: string | undefined): ParseResult<number | null> {
  if (raw === undefined) {
    return { ok: true, value: null };
  }
  if (!NON_NEGATIVE_INT_PATTERN.test(raw)) {
    return { ok: false, message: `error: invalid FAKE_JACKIN_DELAY_MS "${raw}"` };
  }
  const parsed = Number(raw);
  if (!Number.isSafeInteger(parsed) || parsed < 0) {
    return { ok: false, message: `error: invalid FAKE_JACKIN_DELAY_MS "${raw}"` };
  }
  return { ok: true, value: parsed };
}

function parseDetails(rawDetails: JsonValue | undefined): ParseResult<ScenarioDetails> {
  if (rawDetails === null) {
    return { ok: true, value: { kind: "absent" } };
  }
  if (!isJsonObject(rawDetails)) {
    return { ok: false, message: "error: scenario.details must be an object or null" };
  }
  const schema = rawDetails.schema;
  if (typeof schema !== "number" || !Number.isInteger(schema)) {
    return { ok: false, message: "error: scenario.details.schema must be an integer" };
  }
  if (schema !== 3) {
    return { ok: true, value: { kind: "other_schema", schema, raw: rawDetails } };
  }
  const rawAccounts = rawDetails.accounts;
  if (!Array.isArray(rawAccounts)) {
    return { ok: false, message: "error: scenario.details.accounts must be an array for schema 3" };
  }
  const accounts: ScenarioAccountEntry[] = [];
  for (const entry of rawAccounts) {
    if (!isJsonObject(entry) || !isJsonObject(entry.account) || typeof entry.account.id !== "string") {
      return { ok: false, message: "error: invalid account entry in scenario.details.accounts" };
    }
    accounts.push({ id: entry.account.id, raw: entry });
  }
  return { ok: true, value: { kind: "schema_3", raw: rawDetails, accounts } };
}

export function parseScenarioEnvelope(raw: JsonValue): ParseResult<ScenarioEnvelope> {
  if (!isJsonObject(raw)) {
    return { ok: false, message: "error: scenario root must be an object" };
  }
  const exitCode = raw.exit_code;
  if (typeof exitCode !== "number" || !Number.isInteger(exitCode)) {
    return { ok: false, message: "error: scenario.exit_code must be an integer" };
  }
  const stderr = raw.stderr;
  if (typeof stderr !== "string") {
    return { ok: false, message: "error: scenario.stderr must be a string" };
  }
  const delayMs = raw.delay_ms;
  if (typeof delayMs !== "number" || !Number.isInteger(delayMs) || delayMs < 0) {
    return { ok: false, message: "error: scenario.delay_ms must be a non-negative integer" };
  }
  const version = raw.version;
  if (version !== null && typeof version !== "string") {
    return { ok: false, message: "error: scenario.version must be a string or null" };
  }
  const overview = raw.overview;
  if (overview !== null && !isJsonObject(overview)) {
    return { ok: false, message: "error: scenario.overview must be an object or null" };
  }
  const parsedDetails = parseDetails(raw.details);
  if (!parsedDetails.ok) {
    return parsedDetails;
  }
  return {
    ok: true,
    value: {
      exitCode,
      stderr,
      delayMs,
      version,
      overview,
      details: parsedDetails.value,
    },
  };
}

function loadScenarioEnvelope(path: string): ParseResult<ScenarioEnvelope> {
  let content: string;
  try {
    content = readFileSync(path, "utf8");
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    return { ok: false, message: `error: failed to read scenario "${path}": ${detail}` };
  }
  const json = parseJsonStrict(content);
  if (!json.ok) {
    return { ok: false, message: `error: invalid scenario JSON "${path}": ${json.detail}` };
  }
  return parseScenarioEnvelope(json.value);
}

async function writeChunk(stream: typeof Bun.stdout | typeof Bun.stderr, text: string): Promise<void> {
  if (text.length > 0) {
    await Bun.write(stream, text);
  }
}

export async function runFakeJackin(params: {
  readonly argv: readonly string[];
  readonly env: Readonly<Record<string, string | undefined>>;
  readonly scenariosDir?: string;
}): Promise<number> {
  const commandResult = parseFakeArgs(params.argv);
  if (!commandResult.ok) {
    await writeChunk(Bun.stderr, `${commandResult.message}\n`);
    return 2;
  }

  const scenarioPathResult = resolveScenarioPath({
    scenarioEnv: params.env.FAKE_JACKIN_SCENARIO,
    scenariosDir: params.scenariosDir ?? DEFAULT_SCENARIOS_DIR,
  });
  if (!scenarioPathResult.ok) {
    await writeChunk(Bun.stderr, `${scenarioPathResult.message}\n`);
    return 2;
  }

  const delayOverrideResult = resolveDelayOverride(params.env.FAKE_JACKIN_DELAY_MS);
  if (!delayOverrideResult.ok) {
    await writeChunk(Bun.stderr, `${delayOverrideResult.message}\n`);
    return 2;
  }

  const scenarioResult = loadScenarioEnvelope(scenarioPathResult.value);
  if (!scenarioResult.ok) {
    await writeChunk(Bun.stderr, `${scenarioResult.message}\n`);
    return 2;
  }

  const scenario = scenarioResult.value;
  const command = commandResult.value;
  const effectiveDelayMs =
    delayOverrideResult.value !== null ? delayOverrideResult.value : scenario.delayMs;

  switch (command.kind) {
    case "version": {
      if (scenario.version === null) {
        await writeChunk(Bun.stderr, scenario.stderr);
        return scenario.exitCode;
      }
      await writeChunk(Bun.stdout, `${scenario.version}\n`);
      return 0;
    }
    case "overview": {
      if (effectiveDelayMs > 0) {
        await Bun.sleep(effectiveDelayMs);
      }
      await writeChunk(Bun.stderr, scenario.stderr);
      if (scenario.overview !== null) {
        let payload: JsonObject = scenario.overview;
        if ((command.accountId !== null || command.providerSlug !== null) && Array.isArray(scenario.overview.accounts)) {
          const targetAccount = command.accountId?.toLowerCase() ?? null;
          const targetProvider = command.providerSlug;
          const filteredAccounts = scenario.overview.accounts.filter((entry) => {
            if (!isJsonObject(entry) || !isJsonObject(entry.account)) {
              return false;
            }
            if (targetAccount !== null) {
              return typeof entry.account.id === "string" && entry.account.id.toLowerCase() === targetAccount;
            }
            return targetProvider !== null && entry.account.provider === targetProvider;
          });
          const filteredSpend = Array.isArray(scenario.overview.spend_priority)
            ? scenario.overview.spend_priority.filter((row) => {
                if (!isJsonObject(row)) {
                  return false;
                }
                if (targetAccount !== null) {
                  return typeof row.account_id === "string" && row.account_id.toLowerCase() === targetAccount;
                }
                return targetProvider !== null && row.provider === targetProvider;
              })
            : scenario.overview.spend_priority;
          payload = {
            ...scenario.overview,
            accounts: filteredAccounts,
            spend_priority: filteredSpend,
          };
        }
        await writeChunk(Bun.stdout, `${JSON.stringify(payload)}\n`);
      }
      return scenario.exitCode;
    }
    case "details": {
      if (effectiveDelayMs > 0) {
        await Bun.sleep(effectiveDelayMs);
      }
      const details = scenario.details;
      switch (details.kind) {
        case "absent": {
          await writeChunk(Bun.stderr, scenario.stderr);
          return scenario.exitCode;
        }
        case "other_schema": {
          await writeChunk(Bun.stderr, scenario.stderr);
          await writeChunk(Bun.stdout, `${JSON.stringify(details.raw)}\n`);
          return scenario.exitCode;
        }
        case "schema_3": {
          if (command.accountId !== null) {
            const target = command.accountId.toLowerCase();
            const matched = details.accounts.filter(
              (entry) => entry.id.toLowerCase() === target,
            );
            if (matched.length === 0) {
              await writeChunk(Bun.stderr, "error: no matching usage account\n");
              return 2;
            }
            await writeChunk(Bun.stderr, scenario.stderr);
            const filteredPayload = {
              ...details.raw,
              accounts: matched.map((entry) => entry.raw),
            };
            await writeChunk(Bun.stdout, `${JSON.stringify(filteredPayload)}\n`);
            return scenario.exitCode;
          }
          await writeChunk(Bun.stderr, scenario.stderr);
          await writeChunk(Bun.stdout, `${JSON.stringify(details.raw)}\n`);
          return scenario.exitCode;
        }
        default: {
          const exhaustiveDetails: never = details;
          return exhaustiveDetails;
        }
      }
    }
    default: {
      const exhaustiveCommand: never = command;
      return exhaustiveCommand;
    }
  }
}

if (import.meta.main) {
  process.exit(
    await runFakeJackin({
      argv: Bun.argv.slice(2),
      env: process.env,
    }),
  );
}
