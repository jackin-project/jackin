// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { existsSync, lstatSync, readdirSync, readFileSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import {
  ABOUT_DERIVATION_NOTICE,
  defaultRepoRoot,
  escapeXml,
  isSdkAtLeast,
  MIN_DEPLOYMENT_TARGET,
  parseVtoolBuildOutput,
  readCrateVersion,
  readExportSchema,
  TARGET_SDK_VERSION,
  tryCommand,
} from "./bundle-lib";

const FORBIDDEN_BUNDLE_TERMS = /\b(Sparkle|PostHog|SkyLight)\b|Sparkle\.framework|PostHog|SkyLight/i;
const OPENUSAGE_PATTERN = /openusage/i;
const NETWORK_SYMBOL_PATTERN = /NSURLSession|CFNetwork|URLSessionDataTask/i;

export interface VerificationResult {
  bundlePath: string;
  failures: string[];
}

function parseBundleArg(argv: readonly string[], repoRoot: string): string {
  let bundlePath = join(repoRoot, "dist", "Jackin Usage.app");
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--bundle") {
      const next = argv[i + 1];
      if (!next) {
        throw new Error("--bundle requires a path");
      }
      bundlePath = resolve(next);
      i += 1;
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return bundlePath;
}

function collectBundleFiles(rootDir: string): { paths: string[]; files: string[] } {
  const paths: string[] = [];
  const files: string[] = [];
  const stack: string[] = [rootDir];

  while (stack.length > 0) {
    const current = stack.pop();
    if (!current) {
      continue;
    }
    for (const entry of readdirSync(current, { withFileTypes: true })) {
      const fullPath = join(current, entry.name);
      const relPath = relative(rootDir, fullPath).replaceAll("\\", "/");
      paths.push(relPath);
      if (entry.isDirectory()) {
        stack.push(fullPath);
      } else if (entry.isFile()) {
        files.push(relPath);
      }
    }
  }

  paths.sort();
  files.sort();
  return { paths, files };
}

function assertRegularFile(path: string, label: string, failures: string[]): boolean {
  if (!existsSync(path)) {
    failures.push(`Missing ${label}: ${path}`);
    return false;
  }
  const stat = lstatSync(path);
  if (stat.isSymbolicLink() || !stat.isFile()) {
    failures.push(`Expected regular file for ${label}: ${path}`);
    return false;
  }
  return true;
}

function assertDirectory(path: string, label: string, failures: string[]): boolean {
  if (!existsSync(path)) {
    failures.push(`Missing ${label}: ${path}`);
    return false;
  }
  const stat = lstatSync(path);
  if (stat.isSymbolicLink() || !stat.isDirectory()) {
    failures.push(`Expected directory for ${label}: ${path}`);
    return false;
  }
  return true;
}

function verifyInfoPlist(plistPath: string, repoRoot: string, failures: string[]): Record<string, unknown> | null {
  const converted = tryCommand(["/usr/bin/plutil", "-convert", "json", "-o", "-", plistPath]);
  if (converted.exitCode !== 0) {
    failures.push(`Info.plist failed plutil parse: ${converted.stderr || converted.stdout}`);
    return null;
  }

  let plist: Record<string, unknown>;
  try {
    const parsed: unknown = JSON.parse(converted.stdout);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      failures.push("Info.plist JSON root is not an object");
      return null;
    }
    plist = parsed as Record<string, unknown>;
  } catch (error) {
    failures.push(`Failed to parse Info.plist JSON: ${String(error)}`);
    return null;
  }

  const expectedStrings: Record<string, string> = {
    CFBundleIdentifier: "com.jackin-project.usage",
    CFBundleExecutable: "JackinUsage",
    CFBundleName: "Jackin Usage",
    CFBundleDisplayName: "Jackin Usage",
    LSMinimumSystemVersion: MIN_DEPLOYMENT_TARGET,
    CFBundleIconFile: "AppIcon",
    CFBundleShortVersionString: readCrateVersion(repoRoot),
  };

  for (const [key, expected] of Object.entries(expectedStrings)) {
    if (plist[key] !== expected) {
      failures.push(`Info.plist ${key} expected ${JSON.stringify(expected)}, got ${JSON.stringify(plist[key])}`);
    }
  }

  if (plist.LSUIElement !== true) {
    failures.push(`Info.plist LSUIElement expected true, got ${JSON.stringify(plist.LSUIElement)}`);
  }

  const bundleVersion = plist.CFBundleVersion;
  if (typeof bundleVersion !== "string" || !/^\d+$/.test(bundleVersion)) {
    failures.push(`Info.plist CFBundleVersion expected numeric string, got ${JSON.stringify(bundleVersion)}`);
  }

  for (const key of ["JackinUsageDisplayVersion", "JackinUsageCommit", "NSHumanReadableCopyright"] as const) {
    const value = plist[key];
    if (typeof value !== "string" || value.trim().length === 0) {
      failures.push(`Info.plist ${key} must be a non-empty string`);
    }
  }

  const expectedSchema = readExportSchema(repoRoot);
  if (plist.JackinUsageSchema !== expectedSchema) {
    failures.push(
      `Info.plist JackinUsageSchema expected ${expectedSchema}, got ${JSON.stringify(plist.JackinUsageSchema)}`,
    );
  }

  return plist;
}

function checkPlistOpenUsageKeys(value: unknown, path: string, failures: string[]): void {
  if (typeof value === "string") {
    if (OPENUSAGE_PATTERN.test(value) && path !== "NSHumanReadableCopyright") {
      failures.push(`Disallowed OpenUsage reference in Info.plist key ${path}: ${value}`);
    }
    return;
  }
  if (Array.isArray(value)) {
    for (let i = 0; i < value.length; i += 1) {
      checkPlistOpenUsageKeys(value[i], `${path}[${i}]`, failures);
    }
    return;
  }
  if (value && typeof value === "object") {
    for (const [key, nested] of Object.entries(value)) {
      if (OPENUSAGE_PATTERN.test(key)) {
        failures.push(`Disallowed OpenUsage key in Info.plist: ${key}`);
      }
      const nextPath = path.length > 0 ? `${path}.${key}` : key;
      checkPlistOpenUsageKeys(nested, nextPath, failures);
    }
  }
}

function verifyBinary(binaryPath: string, failures: string[]): void {
  const lipo = tryCommand(["/usr/bin/lipo", "-archs", binaryPath]);
  if (lipo.exitCode !== 0 || lipo.stdout !== "arm64") {
    failures.push(`Expected arm64 binary from lipo -archs, got exit ${lipo.exitCode}: ${lipo.stdout || lipo.stderr}`);
  }

  const vtool = tryCommand(["/usr/bin/vtool", "-show-build", binaryPath]);
  if (vtool.exitCode !== 0) {
    failures.push(`vtool -show-build failed: ${vtool.stderr || vtool.stdout}`);
  } else {
    try {
      const info = parseVtoolBuildOutput(vtool.stdout);
      if (info.platform !== "MACOS") {
        failures.push(`vtool platform expected MACOS, got ${info.platform}`);
      }
      if (info.minos !== MIN_DEPLOYMENT_TARGET) {
        failures.push(`vtool minos expected ${MIN_DEPLOYMENT_TARGET}, got ${info.minos}`);
      }
      if (!isSdkAtLeast(info.sdk, TARGET_SDK_VERSION)) {
        failures.push(`vtool sdk expected >= ${TARGET_SDK_VERSION}, got ${info.sdk}`);
      }
    } catch (error) {
      failures.push(String(error));
    }
  }

  const otool = tryCommand(["/usr/bin/otool", "-L", binaryPath]);
  if (otool.exitCode !== 0) {
    failures.push(`otool -L failed: ${otool.stderr || otool.stdout}`);
  } else {
    const lines = otool.stdout.split(/\r?\n/).slice(1);
    for (const rawLine of lines) {
      const line = rawLine.trim();
      if (line.length === 0) {
        continue;
      }
      const libPath = line.replace(/\s+\(compatibility version.*$/, "");
      if (!libPath.startsWith("/System/Library/") && !libPath.startsWith("/usr/lib/")) {
        failures.push(`Non-system linked library in otool -L: ${libPath}`);
      }
    }
  }

  const nm = tryCommand(["/usr/bin/nm", "-u", binaryPath]);
  if (nm.exitCode !== 0) {
    failures.push(`nm -u failed: ${nm.stderr || nm.stdout}`);
  } else {
    for (const line of nm.stdout.split(/\r?\n/)) {
      if (NETWORK_SYMBOL_PATTERN.test(line)) {
        failures.push(`Disallowed network symbol in nm -u: ${line.trim()}`);
      }
    }
  }
}

function verifyCodeSignature(bundlePath: string, failures: string[]): void {
  const verify = tryCommand(["/usr/bin/codesign", "--verify", "--strict", bundlePath]);
  if (verify.exitCode !== 0) {
    failures.push(`codesign --verify --strict failed: ${verify.stderr || verify.stdout}`);
  }

  const details = tryCommand(["/usr/bin/codesign", "-dv", "--verbose=4", bundlePath]);
  const combinedDetails = `${details.stdout}\n${details.stderr}`;
  if (details.exitCode !== 0) {
    failures.push(`codesign -dv failed: ${details.stderr || details.stdout}`);
  } else if (!/flags=0x[0-9a-f]+\([^)]*runtime[^)]*\)/i.test(combinedDetails)) {
    failures.push("codesign signature is missing hardened runtime flag (--options runtime)");
  }

  const entitlements = tryCommand(["/usr/bin/codesign", "-d", "--entitlements", "-", bundlePath]);
  if (entitlements.exitCode !== 0) {
    failures.push(`codesign -d --entitlements - failed: ${entitlements.stderr || entitlements.stdout}`);
  } else if (entitlements.stdout.includes("get-task-allow")) {
    failures.push("Disallowed get-task-allow entitlement present in signature");
  }
}

function verifyPlistRawOpenUsage(fullPath: string, copyright: string | null, failures: string[]): void {
  const rawBuffer = readFileSync(fullPath);
  const rawText = rawBuffer.subarray(0, 6).toString("ascii") === "bplist"
    ? tryCommand(["/usr/bin/plutil", "-convert", "xml1", "-o", "-", fullPath]).stdout
    : rawBuffer.toString("utf8");
  if (FORBIDDEN_BUNDLE_TERMS.test(rawText)) {
    failures.push("Forbidden term in Contents/Info.plist");
  }
  const stripped = copyright
    ? rawText.replace(
        new RegExp(`<key>NSHumanReadableCopyright</key>\\s*<string>${escapeXml(copyright).replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}</string>`),
        "<key>NSHumanReadableCopyright</key>",
      )
    : rawText;
  if (OPENUSAGE_PATTERN.test(stripped)) {
    failures.push("Disallowed OpenUsage string in Contents/Info.plist outside NSHumanReadableCopyright");
  }
}

function scanBundleStrings(bundlePath: string, plist: Record<string, unknown> | null, failures: string[]): void {
  const { paths, files } = collectBundleFiles(bundlePath);

  for (const relPath of paths) {
    if (FORBIDDEN_BUNDLE_TERMS.test(relPath) || OPENUSAGE_PATTERN.test(relPath)) {
      failures.push(`Forbidden path inside bundle: ${relPath}`);
    }
  }

  if (plist) {
    checkPlistOpenUsageKeys(plist, "", failures);
  }

  for (const relPath of files) {
    const fullPath = join(bundlePath, relPath);
    if (relPath === "Contents/Info.plist") {
      const copyright = typeof plist?.NSHumanReadableCopyright === "string" ? plist.NSHumanReadableCopyright : null;
      verifyPlistRawOpenUsage(fullPath, copyright, failures);
      continue;
    }

    const stringsRes = tryCommand(["/usr/bin/strings", "-a", fullPath]);
    if (stringsRes.exitCode !== 0) {
      failures.push(`strings failed on ${relPath}: ${stringsRes.stderr}`);
      continue;
    }

    const lines = new Set(stringsRes.stdout.split(/\r?\n/));
    if (/\.(txt|json|strings|xcstrings|xml)$/i.test(relPath)) {
      const rawBuffer = readFileSync(fullPath);
      const isUtf16Le = rawBuffer.length >= 2 && rawBuffer[0] === 0xff && rawBuffer[1] === 0xfe;
      const text = isUtf16Le ? rawBuffer.subarray(2).toString("utf16le") : rawBuffer.toString("utf8");
      for (const line of text.split(/\r?\n/)) {
        lines.add(line);
      }
    }

    for (const rawLine of lines) {
      const line = rawLine.trim();
      if (line.length === 0) {
        continue;
      }
      if (FORBIDDEN_BUNDLE_TERMS.test(line)) {
        failures.push(`Forbidden term in ${relPath}: ${line}`);
      }
      if (!OPENUSAGE_PATTERN.test(line)) {
        continue;
      }
      if (relPath === "Contents/Resources/NOTICE.txt") {
        continue;
      }
      if (relPath === "Contents/MacOS/JackinUsage" && line === ABOUT_DERIVATION_NOTICE) {
        continue;
      }
      failures.push(`Disallowed OpenUsage string in ${relPath}: ${line}`);
    }
  }
}

export function verifyBundle(bundlePath: string, repoRoot: string = defaultRepoRoot()): VerificationResult {
  const failures: string[] = [];

  if (!assertDirectory(bundlePath, "app bundle", failures)) {
    return { bundlePath, failures };
  }

  const plistPath = join(bundlePath, "Contents", "Info.plist");
  const binaryPath = join(bundlePath, "Contents", "MacOS", "JackinUsage");
  const icnsPath = join(bundlePath, "Contents", "Resources", "AppIcon.icns");
  const noticePath = join(bundlePath, "Contents", "Resources", "NOTICE.txt");
  const resourceBundlePath = join(bundlePath, "Contents", "Resources", "JackinUsage_JackinUsage.bundle");

  const hasPlist = assertRegularFile(plistPath, "Info.plist", failures);
  const hasBinary = assertRegularFile(binaryPath, "JackinUsage binary", failures);
  const hasIcns = assertRegularFile(icnsPath, "AppIcon.icns", failures);
  assertRegularFile(noticePath, "NOTICE.txt", failures);
  assertDirectory(resourceBundlePath, "SwiftPM resource bundle", failures);

  if (hasIcns) {
    const header = readFileSync(icnsPath).subarray(0, 4).toString("ascii");
    if (header !== "icns") {
      failures.push(`Invalid AppIcon.icns header: expected "icns", got ${JSON.stringify(header)}`);
    }
  }

  const plist = hasPlist ? verifyInfoPlist(plistPath, repoRoot, failures) : null;
  if (hasBinary) {
    verifyBinary(binaryPath, failures);
  }
  verifyCodeSignature(bundlePath, failures);
  scanBundleStrings(bundlePath, plist, failures);

  return { bundlePath, failures };
}

function main(): void {
  const repoRoot = defaultRepoRoot();
  const bundlePath = parseBundleArg(Bun.argv.slice(2), repoRoot);
  const result = verifyBundle(bundlePath, repoRoot);

  if (result.failures.length > 0) {
    for (const failure of result.failures) {
      console.error(`FAIL: ${failure}`);
    }
    process.exit(1);
  }

  console.log(`Verified ${bundlePath}`);
}

if (import.meta.main) {
  main();
}
