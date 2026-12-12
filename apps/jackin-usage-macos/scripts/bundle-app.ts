// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { cpSync, existsSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync, chmodSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";

export interface GitVersionInfo {
  shortSha: string;
  isExactReleaseTag: boolean;
}

export interface BuildVersion {
  semver: string;
  display: string;
}

interface CargoPackageSection {
  package?: {
    version?: string | { workspace?: boolean };
  };
  workspace?: {
    package?: {
      version?: string;
    };
  };
}

interface Options {
  configuration: "debug" | "release";
  installDir: string | null;
  smoke: boolean;
}

function parseArgs(argv: readonly string[]): Options {
  let configuration: "debug" | "release" = "release";
  let installDir: string | null = null;
  let smoke = false;

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--debug") {
      configuration = "debug";
    } else if (arg === "--release") {
      configuration = "release";
    } else if (arg === "--smoke") {
      smoke = true;
    } else if (arg === "--install") {
      installDir = join(homedir(), "Applications");
    } else if (arg === "--dir") {
      const next = argv[i + 1];
      if (!next) {
        throw new Error("--dir requires a path");
      }
      installDir = resolve(next);
      i += 1;
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }

  return { configuration, installDir, smoke };
}

function runCommand(cmd: readonly string[], cwd?: string): string {
  const result = Bun.spawnSync({
    cmd: [...cmd],
    cwd,
    stdout: "pipe",
    stderr: "pipe",
  });
  if (result.exitCode !== 0) {
    const stderr = new TextDecoder().decode(result.stderr).trim();
    const stdout = new TextDecoder().decode(result.stdout).trim();
    throw new Error(`${cmd.join(" ")} failed (exit ${result.exitCode}): ${stderr || stdout}`);
  }
  return new TextDecoder().decode(result.stdout).trim();
}

function escapeXml(value: string): string {
  return value
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&apos;");
}

export function readCrateVersion(repoRoot: string): string {
  const crateTomlPath = join(repoRoot, "crates", "jackin", "Cargo.toml");
  const crateToml = Bun.TOML.parse(readFileSync(crateTomlPath, "utf8")) as CargoPackageSection;
  const rawVersion = crateToml.package?.version;
  if (typeof rawVersion === "string" && rawVersion.trim().length > 0) {
    return rawVersion.trim();
  }
  if (rawVersion && typeof rawVersion === "object" && rawVersion.workspace === true) {
    const rootTomlPath = join(repoRoot, "Cargo.toml");
    const rootToml = Bun.TOML.parse(readFileSync(rootTomlPath, "utf8")) as CargoPackageSection;
    const workspaceVersion = rootToml.workspace?.package?.version;
    if (typeof workspaceVersion === "string" && workspaceVersion.trim().length > 0) {
      return workspaceVersion.trim();
    }
  }
  throw new Error(`Unable to determine crate version from ${crateTomlPath}`);
}

function tryGit(repoRoot: string, args: readonly string[]): string | null {
  const result = Bun.spawnSync({
    cmd: ["git", "-C", repoRoot, ...args],
    stdout: "pipe",
    stderr: "pipe",
  });
  if (result.exitCode !== 0) {
    return null;
  }
  const output = new TextDecoder().decode(result.stdout).trim();
  return output.length > 0 ? output : null;
}

export function readGitVersionInfo(repoRoot: string, pkgVersion: string): GitVersionInfo | null {
  const fullSha = tryGit(repoRoot, ["rev-parse", "--verify", "-q", "HEAD"]);
  if (!fullSha) {
    return null;
  }
  const shortSha = fullSha.slice(0, 8);
  if (shortSha.length < 7 || !/^[0-9a-f]+$/i.test(shortSha)) {
    return null;
  }
  const tagTarget = tryGit(repoRoot, ["rev-parse", "--verify", "-q", `refs/tags/v${pkgVersion}^{commit}`]);
  return {
    shortSha,
    isExactReleaseTag: tagTarget === fullSha,
  };
}

export function formatDisplayVersion(pkgVersion: string, git: GitVersionInfo | null): string {
  if (!git) {
    return pkgVersion;
  }
  if (git.isExactReleaseTag) {
    return `${pkgVersion} (${git.shortSha})`;
  }
  return `${pkgVersion}-dev (${git.shortSha})`;
}

export function resolveBuildVersion(repoRoot: string): BuildVersion {
  const semver = readCrateVersion(repoRoot);
  const git = readGitVersionInfo(repoRoot, semver);
  return {
    semver,
    display: formatDisplayVersion(semver, git),
  };
}

export function infoPlistContent(version: BuildVersion): string {
  const safeSemver = escapeXml(version.semver);
  const safeDisplay = escapeXml(version.display);
  return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>Jackin Usage</string>
  <key>CFBundleExecutable</key>
  <string>JackinUsage</string>
  <key>CFBundleIdentifier</key>
  <string>com.jackin-project.usage</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Jackin Usage</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${safeSemver}</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>JackinUsageDisplayVersion</key>
  <string>${safeDisplay}</string>
  <key>LSMinimumSystemVersion</key>
  <string>15.0</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>JackinUsageSchema</key>
  <integer>3</integer>
</dict>
</plist>
`;
}

function copyAppBundle(sourceApp: string, destinationApp: string): void {
  const parent = resolve(destinationApp, "..");
  mkdirSync(parent, { recursive: true });
  const staging = join(parent, `.Jackin Usage.staging-${process.pid}`);
  const backup = join(parent, `.Jackin Usage.old-${process.pid}`);
  rmSync(staging, { recursive: true, force: true });
  rmSync(backup, { recursive: true, force: true });

  runCommand(["/usr/bin/ditto", sourceApp, staging]);
  const movedBackup = existsSync(destinationApp);
  if (movedBackup) {
    renameSync(destinationApp, backup);
  }
  try {
    renameSync(staging, destinationApp);
  } catch (error) {
    rmSync(staging, { recursive: true, force: true });
    if (movedBackup && !existsSync(destinationApp) && existsSync(backup)) {
      renameSync(backup, destinationApp);
    }
    throw error;
  }
  rmSync(backup, { recursive: true, force: true });
}

async function smokeTestBundle(appPath: string): Promise<void> {
  const executable = join(appPath, "Contents", "MacOS", "JackinUsage");
  const child = Bun.spawn({
    cmd: [executable],
    stdout: "pipe",
    stderr: "pipe",
  });
  await Bun.sleep(2000);
  if (child.exitCode !== null) {
    const stderr = await new Response(child.stderr).text();
    throw new Error(`Bundled app exited early (${child.exitCode}): ${stderr}`);
  }
  child.kill("SIGTERM");
  await child.exited;
}

async function main(): Promise<void> {
  const options = parseArgs(Bun.argv.slice(2));
  const repoRoot = resolve(import.meta.dir, "..", "..", "..");
  const packageDir = join(repoRoot, "apps", "jackin-usage-macos");
  const outputApp = join(repoRoot, "target", "macos", "Jackin Usage.app");

  runCommand(["swift", "build", "-c", options.configuration], packageDir);
  const binDir = runCommand(["swift", "build", "-c", options.configuration, "--show-bin-path"], packageDir);

  const builtBinary = join(binDir, "JackinUsageApp");
  if (!existsSync(builtBinary)) {
    throw new Error(`Missing built binary at ${builtBinary}`);
  }

  const stagingApp = join(repoRoot, "target", "macos", `.Jackin Usage.build-${process.pid}`);
  rmSync(stagingApp, { recursive: true, force: true });
  const contentsDir = join(stagingApp, "Contents");
  const macOSDir = join(contentsDir, "MacOS");
  const resourcesDir = join(contentsDir, "Resources");
  mkdirSync(macOSDir, { recursive: true });
  mkdirSync(resourcesDir, { recursive: true });

  const targetBinary = join(macOSDir, "JackinUsage");
  cpSync(builtBinary, targetBinary);
  chmodSync(targetBinary, 0o755);

  const version = resolveBuildVersion(repoRoot);
  writeFileSync(join(contentsDir, "Info.plist"), infoPlistContent(version), "utf8");

  let foundAppBundle = false;
  for (const entry of readdirSync(binDir)) {
    if (!entry.endsWith(".bundle")) {
      continue;
    }
    const sourceBundle = join(binDir, entry);
    if (!statSync(sourceBundle).isDirectory()) {
      continue;
    }
    cpSync(sourceBundle, join(resourcesDir, entry), { recursive: true });
    if (entry === "JackinUsage_JackinUsage.bundle") {
      foundAppBundle = true;
    }
  }
  if (!foundAppBundle) {
    throw new Error(`Expected JackinUsage_JackinUsage.bundle in ${binDir}`);
  }

  runCommand(["/usr/bin/codesign", "--force", "--deep", "--sign", "-", stagingApp]);
  runCommand(["/usr/bin/codesign", "--verify", "--strict", stagingApp]);

  copyAppBundle(stagingApp, outputApp);
  rmSync(stagingApp, { recursive: true, force: true });

  console.log(`Built ${outputApp}`);

  if (options.smoke) {
    await smokeTestBundle(outputApp);
    console.log(`Smoke check passed for ${outputApp}`);
  }

  if (options.installDir) {
    const installedApp = join(options.installDir, "Jackin Usage.app");
    copyAppBundle(outputApp, installedApp);
    runCommand(["/usr/bin/codesign", "--verify", "--strict", installedApp]);
    console.log(`Installed ${installedApp}`);
  }
}

if (import.meta.main) {
  await main();
}
