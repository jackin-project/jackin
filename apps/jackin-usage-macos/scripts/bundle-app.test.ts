// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { afterEach, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  formatDisplayVersion,
  infoPlistContent,
  readCrateVersion,
  resolveBuildVersion,
} from "../tools/bundle-lib";

const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

function runGit(dir: string, args: readonly string[]): string {
  const result = Bun.spawnSync({
    cmd: ["git", "-C", dir, ...args],
    stdout: "pipe",
    stderr: "pipe",
  });
  if (result.exitCode !== 0) {
    const stderr = new TextDecoder().decode(result.stderr).trim();
    throw new Error(`git ${args.join(" ")} failed: ${stderr}`);
  }
  return new TextDecoder().decode(result.stdout).trim();
}

function writeWorkspaceFixture(root: string, version: string): void {
  mkdirSync(join(root, "crates", "jackin"), { recursive: true });
  writeFileSync(
    join(root, "Cargo.toml"),
    `[workspace.package]\nversion = "${version}"\n`,
    "utf8",
  );
  writeFileSync(
    join(root, "crates", "jackin", "Cargo.toml"),
    `[package]\nname = "jackin"\nversion.workspace = true\n`,
    "utf8",
  );
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) {
      rmSync(dir, { recursive: true, force: true });
    }
  }
});

describe("formatDisplayVersion", () => {
  test("uses plain version without git", () => {
    expect(formatDisplayVersion("1.2.3", null)).toBe("1.2.3");
  });

  test("uses -dev and 8-char sha when not on exact release tag", () => {
    expect(
      formatDisplayVersion("1.2.3", { shortSha: "50a6115a", isExactReleaseTag: false }),
    ).toBe("1.2.3-dev (50a6115a)");
  });

  test("omits -dev when HEAD is on exact release tag", () => {
    expect(
      formatDisplayVersion("1.2.3", { shortSha: "50a6115a", isExactReleaseTag: true }),
    ).toBe("1.2.3 (50a6115a)");
  });
});

describe("readCrateVersion", () => {
  test("reads workspace version from repo root", () => {
    const repoRoot = resolve(import.meta.dir, "..", "..", "..");
    expect(readCrateVersion(repoRoot)).toMatch(/^\d+\.\d+\.\d+/);
  });

  test("prefers explicit crate version over workspace", () => {
    const root = createTempDir("jackin-crate-version-");
    mkdirSync(join(root, "crates", "jackin"), { recursive: true });
    writeFileSync(join(root, "Cargo.toml"), `[workspace.package]\nversion = "0.1.0"\n`, "utf8");
    writeFileSync(
      join(root, "crates", "jackin", "Cargo.toml"),
      `[package]\nname = "jackin"\nversion = "2.4.0"\n`,
      "utf8",
    );
    expect(readCrateVersion(root)).toBe("2.4.0");
  });
});

describe("resolveBuildVersion", () => {
  test("falls back to plain version outside git", () => {
    const root = createTempDir("jackin-no-git-");
    writeWorkspaceFixture(root, "0.9.1");
    expect(resolveBuildVersion(root)).toEqual({
      semver: "0.9.1",
      display: "0.9.1",
    });
  });

  test("formats -dev and release tags against real git commits", () => {
    const root = createTempDir("jackin-git-version-");
    writeWorkspaceFixture(root, "0.9.1");
    runGit(root, ["init"]);
    runGit(root, ["config", "user.name", "Test User"]);
    runGit(root, ["config", "user.email", "test@example.com"]);
    runGit(root, ["add", "."]);
    runGit(root, ["commit", "-m", "initial"]);

    const headShort = runGit(root, ["rev-parse", "HEAD"]).slice(0, 8);
    expect(resolveBuildVersion(root)).toEqual({
      semver: "0.9.1",
      display: `0.9.1-dev (${headShort})`,
    });

    runGit(root, ["tag", "v0.9.1"]);
    expect(resolveBuildVersion(root)).toEqual({
      semver: "0.9.1",
      display: `0.9.1 (${headShort})`,
    });

    runGit(root, ["tag", "-d", "v0.9.1"]);
    runGit(root, ["tag", "-a", "v0.9.1", "-m", "release"]);
    expect(resolveBuildVersion(root)).toEqual({
      semver: "0.9.1",
      display: `0.9.1 (${headShort})`,
    });
  });
});

describe("infoPlistContent", () => {
  test("writes semver and display version keys", () => {
    const plist = infoPlistContent({
      semver: "0.1.0",
      display: "0.1.0-dev (50a6115a)",
      buildNumber: "1",
      commit: "50a6115a".repeat(5),
      schema: 3,
    });
    expect(plist).toContain("<key>CFBundleShortVersionString</key>\n  <string>0.1.0</string>");
    expect(plist).toContain("<key>JackinUsageDisplayVersion</key>\n  <string>0.1.0-dev (50a6115a)</string>");
  });
});
