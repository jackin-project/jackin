// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { afterEach, beforeEach, expect, test } from "bun:test";
import { chmod, copyFile, mkdir, mkdtemp, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

const SCRIPT = join(import.meta.dir, "record-fixtures.ts");
const TOKEN = "sk-abcdefghijklmnop12345678";
const REAL_EMAIL = "jane.doe@corp-secret.test";
const REAL_LABEL = "Jane Doe Personal";

let root = "";
let fixtures = "";

beforeEach(async () => {
  root = await mkdtemp(join(tmpdir(), "record-fixtures-test-"));
  fixtures = join(root, "tests", "fixtures");
  await mkdir(join(root, "tools"), { recursive: true });
  await mkdir(fixtures, { recursive: true });
  await copyFile(SCRIPT, join(root, "tools", "record-fixtures.ts"));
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
        account: { id: "00000000-0000-4000-8000-000000000001", provider: "claude", label: REAL_LABEL },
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
    account: { id: `00000000-0000-4000-8000-00000000000${n}`, provider: "claude", label: "default" },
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
