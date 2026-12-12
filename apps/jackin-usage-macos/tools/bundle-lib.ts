// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import {
  chmodSync,
  cpSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";

export type PlistValue = string | number | boolean;

export type InfoPlistTemplate = Record<string, PlistValue>;

export interface GitVersionInfo {
  shortSha: string;
  isExactReleaseTag: boolean;
}

export interface GitBuildMetadata extends GitVersionInfo {
  fullSha: string;
  commitCount: number;
}

export interface BuildVersion {
  semver: string;
  display: string;
}

export interface BuildMetadata extends BuildVersion {
  buildNumber: string;
  commit: string;
  schema: number;
}

export interface VtoolBuildInfo {
  platform: string;
  minos: string;
  sdk: string;
  ldVersion: string | null;
}

export interface BundlePaths {
  repoRoot: string;
  packageDir: string;
  resourcesDir: string;
  iconsetDir: string;
  noticeFile: string;
  plistTemplateFile: string;
}

export interface AssembleOptions {
  configuration: "debug" | "release";
  destinationApp: string;
  codesignIdentity?: string;
  repoRoot?: string;
}

export interface CommandResult {
  exitCode: number;
  stdout: string;
  stderr: string;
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

const REQUIRED_PLIST_TEMPLATE_KEYS = [
  "CFBundleDevelopmentRegion",
  "CFBundleDisplayName",
  "CFBundleExecutable",
  "CFBundleIconFile",
  "CFBundleIdentifier",
  "CFBundleInfoDictionaryVersion",
  "CFBundleName",
  "CFBundlePackageType",
  "LSMinimumSystemVersion",
  "LSUIElement",
  "NSHighResolutionCapable",
  "NSHumanReadableCopyright",
] as const;

export const MIN_DEPLOYMENT_TARGET = "15.0";
export const TARGET_SDK_VERSION = "26.0";
export const ABOUT_DERIVATION_NOTICE =
  "Jackin Usage is derived from OpenUsage by Robin Ebers (MIT). It is not the official OpenUsage and is not affiliated with or endorsed by it.";

export function defaultRepoRoot(): string {
  return resolve(import.meta.dir, "..", "..", "..");
}

export function resolveBundlePaths(repoRoot: string = defaultRepoRoot()): BundlePaths {
  const packageDir = join(repoRoot, "apps", "jackin-usage-macos");
  const resourcesDir = join(packageDir, "Resources");
  return {
    repoRoot,
    packageDir,
    resourcesDir,
    iconsetDir: join(resourcesDir, "AppIcon.iconset"),
    noticeFile: join(resourcesDir, "NOTICE.txt"),
    plistTemplateFile: join(resourcesDir, "Info.plist.json"),
  };
}

export function tryCommand(cmd: readonly string[], cwd?: string): CommandResult {
  const result = Bun.spawnSync({
    cmd: [...cmd],
    cwd,
    stdout: "pipe",
    stderr: "pipe",
  });
  return {
    exitCode: result.exitCode,
    stdout: new TextDecoder().decode(result.stdout).trim(),
    stderr: new TextDecoder().decode(result.stderr).trim(),
  };
}

export function runCommand(cmd: readonly string[], cwd?: string): string {
  const result = tryCommand(cmd, cwd);
  if (result.exitCode !== 0) {
    throw new Error(`${cmd.join(" ")} failed (exit ${result.exitCode}): ${result.stderr || result.stdout}`);
  }
  return result.stdout;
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

export function readExportSchema(repoRoot: string): number {
  const exportPath = join(repoRoot, "crates", "usage", "jackin-usage", "src", "export.rs");
  const source = readFileSync(exportPath, "utf8");
  const match = source.match(/pub\s+const\s+EXPORT_SCHEMA\s*:\s*u32\s*=\s*(\d+)\s*;/);
  if (!match) {
    throw new Error(`Unable to parse EXPORT_SCHEMA from ${exportPath}`);
  }
  return Number.parseInt(match[1], 10);
}

function tryGit(repoRoot: string, args: readonly string[]): string | null {
  const result = tryCommand(["git", "-C", repoRoot, ...args]);
  if (result.exitCode !== 0) {
    return null;
  }
  return result.stdout.length > 0 ? result.stdout : null;
}

export function readGitBuildMetadata(repoRoot: string, pkgVersion: string): GitBuildMetadata | null {
  const fullSha = tryGit(repoRoot, ["rev-parse", "--verify", "-q", "HEAD"]);
  if (!fullSha) {
    return null;
  }
  const shortSha = fullSha.slice(0, 8);
  if (shortSha.length < 7 || !/^[0-9a-f]+$/i.test(shortSha)) {
    return null;
  }
  const rawCount = tryGit(repoRoot, ["rev-list", "--count", "HEAD"]);
  const commitCount = rawCount ? Number.parseInt(rawCount, 10) : 1;
  const tagTarget = tryGit(repoRoot, ["rev-parse", "--verify", "-q", `refs/tags/v${pkgVersion}^{commit}`]);
  return {
    fullSha,
    shortSha,
    commitCount: Number.isFinite(commitCount) && commitCount > 0 ? commitCount : 1,
    isExactReleaseTag: tagTarget === fullSha,
  };
}

export function readGitVersionInfo(repoRoot: string, pkgVersion: string): GitVersionInfo | null {
  const meta = readGitBuildMetadata(repoRoot, pkgVersion);
  if (!meta) {
    return null;
  }
  return {
    shortSha: meta.shortSha,
    isExactReleaseTag: meta.isExactReleaseTag,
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

export function resolveBuildMetadata(repoRoot: string): BuildMetadata {
  const semver = readCrateVersion(repoRoot);
  const git = readGitBuildMetadata(repoRoot, semver);
  const schema = readExportSchema(repoRoot);
  return {
    semver,
    display: formatDisplayVersion(semver, git),
    buildNumber: git ? String(git.commitCount) : "1",
    commit: git ? git.fullSha : "unknown",
    schema,
  };
}

export function escapeXml(value: string): string {
  return value
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&apos;");
}

function isPlistValue(value: unknown): value is PlistValue {
  if (typeof value === "string" || typeof value === "boolean") {
    return true;
  }
  return typeof value === "number" && Number.isInteger(value);
}

export function loadInfoPlistTemplate(templatePath: string): InfoPlistTemplate {
  const parsed: unknown = JSON.parse(readFileSync(templatePath, "utf8"));
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error(`Invalid Info.plist template in ${templatePath}: expected JSON object`);
  }
  const template: InfoPlistTemplate = {};
  for (const [key, value] of Object.entries(parsed)) {
    if (!isPlistValue(value)) {
      throw new Error(`Invalid Info.plist value for ${key} in ${templatePath}`);
    }
    template[key] = value;
  }
  for (const requiredKey of REQUIRED_PLIST_TEMPLATE_KEYS) {
    if (!(requiredKey in template)) {
      throw new Error(`Missing required key ${requiredKey} in ${templatePath}`);
    }
  }
  return template;
}

export function buildInfoPlistEntries(
  template: InfoPlistTemplate,
  version: BuildVersion & Partial<BuildMetadata>,
): Record<string, PlistValue> {
  return {
    ...template,
    CFBundleShortVersionString: version.semver,
    CFBundleVersion: version.buildNumber ?? "1",
    JackinUsageCommit: version.commit ?? "unknown",
    JackinUsageDisplayVersion: version.display,
    JackinUsageSchema: version.schema ?? 3,
  };
}

function serializePlistValue(value: PlistValue): string {
  if (typeof value === "string") {
    return `<string>${escapeXml(value)}</string>`;
  }
  if (typeof value === "boolean") {
    return value ? "<true/>" : "<false/>";
  }
  return `<integer>${value}</integer>`;
}

export function serializePlist(entries: Record<string, PlistValue>): string {
  const lines = [
    '<?xml version="1.0" encoding="UTF-8"?>',
    '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">',
    '<plist version="1.0">',
    "<dict>",
  ];
  for (const key of Object.keys(entries).sort((a, b) => a.localeCompare(b))) {
    lines.push(`  <key>${escapeXml(key)}</key>`, `  ${serializePlistValue(entries[key])}`);
  }
  lines.push("</dict>", "</plist>", "");
  return lines.join("\n");
}

export function infoPlistContent(
  version: BuildVersion & Partial<BuildMetadata>,
  templatePath: string = resolveBundlePaths().plistTemplateFile,
): string {
  const template = loadInfoPlistTemplate(templatePath);
  return serializePlist(buildInfoPlistEntries(template, version));
}

export function compareDotVersions(left: string, right: string): number {
  const leftParts = left.split(".").map((part) => Number.parseInt(part, 10));
  const rightParts = right.split(".").map((part) => Number.parseInt(part, 10));
  if (leftParts.some(Number.isNaN) || rightParts.some(Number.isNaN)) {
    throw new Error(`Invalid version comparison: ${left} vs ${right}`);
  }
  const length = Math.max(leftParts.length, rightParts.length);
  for (let i = 0; i < length; i += 1) {
    const a = leftParts[i] ?? 0;
    const b = rightParts[i] ?? 0;
    if (a !== b) {
      return a < b ? -1 : 1;
    }
  }
  return 0;
}

export function parseVtoolBuildOutput(output: string): VtoolBuildInfo {
  let platform: string | null = null;
  let minos: string | null = null;
  let sdk: string | null = null;
  let ldVersion: string | null = null;
  let sawToolLd = false;

  for (const rawLine of output.split(/\r?\n/)) {
    const trimmed = rawLine.trim();
    if (trimmed.startsWith("platform ")) {
      platform = trimmed.slice("platform ".length).trim() || null;
    } else if (trimmed.startsWith("minos ")) {
      minos = trimmed.slice("minos ".length).trim() || null;
    } else if (trimmed.startsWith("sdk ")) {
      sdk = trimmed.slice("sdk ".length).trim() || null;
    } else if (trimmed === "tool LD") {
      sawToolLd = true;
    } else if (sawToolLd && trimmed.startsWith("version ")) {
      ldVersion = trimmed.slice("version ".length).trim() || null;
      sawToolLd = false;
    } else {
      sawToolLd = false;
    }
  }

  if (!platform || !minos || !sdk) {
    throw new Error(`Unable to parse vtool -show-build output:\n${output}`);
  }
  return { platform, minos, sdk, ldVersion };
}

export function isSdkAtLeast(sdk: string, minimumSdk: string = TARGET_SDK_VERSION): boolean {
  return compareDotVersions(sdk, minimumSdk) >= 0;
}

export function restampSdkVersion(
  binaryPath: string,
  minos: string = MIN_DEPLOYMENT_TARGET,
  sdk: string = TARGET_SDK_VERSION,
): VtoolBuildInfo {
  const beforeOutput = runCommand(["/usr/bin/vtool", "-show-build", binaryPath]);
  const before = parseVtoolBuildOutput(beforeOutput);
  const tempOutput = `${binaryPath}.restamp-${process.pid}`;
  rmSync(tempOutput, { force: true });

  const args = ["/usr/bin/vtool", "-set-build-version", "macos", minos, sdk];
  if (before.ldVersion) {
    args.push("-tool", "ld", before.ldVersion);
  }
  args.push("-replace", "-output", tempOutput, binaryPath);

  try {
    runCommand(args);
    chmodSync(tempOutput, 0o755);
    renameSync(tempOutput, binaryPath);
  } catch (error) {
    rmSync(tempOutput, { force: true });
    throw error;
  }

  const afterOutput = runCommand(["/usr/bin/vtool", "-show-build", binaryPath]);
  const after = parseVtoolBuildOutput(afterOutput);
  if (after.platform !== "MACOS") {
    throw new Error(`Expected MACOS platform after restamp, got ${after.platform}`);
  }
  if (after.minos !== minos) {
    throw new Error(`Expected minos ${minos} after restamp, got ${after.minos}`);
  }
  if (!isSdkAtLeast(after.sdk, sdk)) {
    throw new Error(`Expected sdk >= ${sdk} after restamp, got ${after.sdk}`);
  }
  return after;
}

export function compileAppIcon(iconsetDir: string, outputIcns: string): void {
  if (!existsSync(iconsetDir)) {
    throw new Error(`Missing AppIcon iconset at ${iconsetDir}`);
  }
  mkdirSync(dirname(outputIcns), { recursive: true });
  runCommand(["/usr/bin/iconutil", "-c", "icns", "-o", outputIcns, iconsetDir]);
}

export function resolveCodesignIdentity(explicit?: string): string {
  const candidate = explicit ?? process.env.JACKIN_USAGE_CODESIGN_IDENTITY;
  if (candidate && candidate.trim().length > 0) {
    return candidate.trim();
  }
  return "-";
}

export function signAppBundle(appPath: string, explicitIdentity?: string): void {
  const identity = resolveCodesignIdentity(explicitIdentity);
  runCommand([
    "/usr/bin/codesign",
    "--force",
    "--sign",
    identity,
    "--options",
    "runtime",
    "--timestamp=none",
    appPath,
  ]);
  runCommand(["/usr/bin/codesign", "--verify", "--strict", appPath]);
}

export function copyAppBundle(sourceApp: string, destinationApp: string): void {
  const parent = dirname(destinationApp);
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

export function archiveAppBundle(appPath: string, outputZip: string): void {
  mkdirSync(dirname(outputZip), { recursive: true });
  rmSync(outputZip, { force: true });
  runCommand(["/usr/bin/ditto", "-c", "-k", "--keepParent", appPath, outputZip]);
}

export async function smokeTestBundle(appPath: string): Promise<void> {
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

export function assembleAppBundle(options: AssembleOptions): string {
  const paths = resolveBundlePaths(options.repoRoot);
  runCommand(["swift", "build", "-c", options.configuration], paths.packageDir);
  const binDir = runCommand(["swift", "build", "-c", options.configuration, "--show-bin-path"], paths.packageDir);

  const builtBinary = join(binDir, "JackinUsageApp");
  if (!existsSync(builtBinary)) {
    throw new Error(`Missing built binary at ${builtBinary}`);
  }
  if (!existsSync(paths.noticeFile)) {
    throw new Error(`Missing NOTICE file at ${paths.noticeFile}`);
  }

  const destinationParent = dirname(options.destinationApp);
  mkdirSync(destinationParent, { recursive: true });
  const stagingApp = join(destinationParent, `.Jackin Usage.build-${process.pid}`);
  rmSync(stagingApp, { recursive: true, force: true });

  try {
    const contentsDir = join(stagingApp, "Contents");
    const macOSDir = join(contentsDir, "MacOS");
    const resourcesDir = join(contentsDir, "Resources");
    mkdirSync(macOSDir, { recursive: true });
    mkdirSync(resourcesDir, { recursive: true });

    const targetBinary = join(macOSDir, "JackinUsage");
    cpSync(builtBinary, targetBinary);
    chmodSync(targetBinary, 0o755);
    restampSdkVersion(targetBinary);

    const version = resolveBuildMetadata(paths.repoRoot);
    writeFileSync(join(contentsDir, "Info.plist"), infoPlistContent(version, paths.plistTemplateFile), "utf8");
    compileAppIcon(paths.iconsetDir, join(resourcesDir, "AppIcon.icns"));
    cpSync(paths.noticeFile, join(resourcesDir, "NOTICE.txt"));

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

    signAppBundle(stagingApp, options.codesignIdentity);
    copyAppBundle(stagingApp, options.destinationApp);
  } finally {
    rmSync(stagingApp, { recursive: true, force: true });
  }

  return options.destinationApp;
}
