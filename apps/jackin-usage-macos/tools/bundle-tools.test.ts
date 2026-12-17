// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { afterEach, describe, expect, test } from "bun:test";
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  ABOUT_DERIVATION_NOTICE,
  archiveAppBundle,
  buildInfoPlistEntries,
  compareDotVersions,
  compileAppIcon,
  copyAppBundle,
  infoPlistContent,
  isSdkAtLeast,
  loadInfoPlistTemplate,
  parseVtoolBuildOutput,
  readExportSchema,
  resolveBuildMetadata,
  resolveBundlePaths,
  resolveCodesignIdentity,
  restampSdkVersion,
  runCommand,
  serializePlist,
  signAppBundle,
  tryCommand,
} from "./bundle-lib";
import { verifyBundle } from "./verify";

const tempDirs: string[] = [];
const originalCodesignEnv = process.env.JACKIN_USAGE_CODESIGN_IDENTITY;
const SUBPROCESS_TEST_TIMEOUT_MS = 30_000;

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

function repoRootPath(): string {
  return resolve(import.meta.dir, "..", "..", "..");
}

function runGit(dir: string, args: readonly string[]): string {
  return runCommand(["git", "-C", dir, ...args]);
}

function writeWorkspaceFixture(root: string, version: string, schema: number): void {
  mkdirSync(join(root, "crates", "jackin"), { recursive: true });
  mkdirSync(join(root, "crates", "usage", "jackin-usage", "src"), { recursive: true });
  writeFileSync(join(root, "Cargo.toml"), `[workspace.package]\nversion = "${version}"\n`, "utf8");
  writeFileSync(
    join(root, "crates", "jackin", "Cargo.toml"),
    `[package]\nname = "jackin"\nversion.workspace = true\n`,
    "utf8",
  );
  writeFileSync(
    join(root, "crates", "usage", "jackin-usage", "src", "export.rs"),
    `pub const EXPORT_SCHEMA: u32 = ${schema};\n`,
    "utf8",
  );
}

function compileFixtureBinary(
  outPath: string,
  options: {
    arch?: "arm64" | "x86_64";
    embeddedText?: string;
    extraFlags?: readonly string[];
    cBody?: string;
    restampSdk?: string;
  } = {},
): void {
  const workDir = createTempDir("jackin-c-fixture-");
  const sourcePath = join(workDir, "main.c");
  const textLiteral = JSON.stringify(options.embeddedText ?? ABOUT_DERIVATION_NOTICE);
  const body = options.cBody ?? `int main(void) { volatile const char *s = ${textLiteral}; return s[0] == 0; }`;
  writeFileSync(sourcePath, `${body}\n`, "utf8");

  runCommand([
    "/usr/bin/clang",
    "-arch",
    options.arch ?? "arm64",
    "-mmacosx-version-min=15.0",
    ...(options.extraFlags ?? []),
    sourcePath,
    "-o",
    outPath,
  ]);
  chmodSync(outPath, 0o755);

  if (options.restampSdk) {
    const stamped = `${outPath}.stamped`;
    runCommand(["/usr/bin/vtool", "-set-build-version", "macos", "15.0", options.restampSdk, "-replace", "-output", stamped, outPath]);
    chmodSync(stamped, 0o755);
    copyFileSync(stamped, outPath);
    rmSync(stamped, { force: true });
  }
}

function createValidBundleFixture(rootDir: string): string {
  const repoRoot = repoRootPath();
  const paths = resolveBundlePaths(repoRoot);
  const appPath = join(rootDir, "Jackin Usage.app");
  const contentsDir = join(appPath, "Contents");
  const macOSDir = join(contentsDir, "MacOS");
  const resourcesDir = join(contentsDir, "Resources");
  const resourceBundle = join(resourcesDir, "JackinUsage_JackinUsage.bundle");

  mkdirSync(macOSDir, { recursive: true });
  mkdirSync(resourceBundle, { recursive: true });
  writeFileSync(
    join(resourceBundle, "Info.plist"),
    serializePlist({
      CFBundleIdentifier: "JackinUsage_JackinUsage",
      CFBundleName: "JackinUsage_JackinUsage",
      CFBundlePackageType: "BNDL",
    }),
    "utf8",
  );

  const binaryPath = join(macOSDir, "JackinUsage");
  compileFixtureBinary(binaryPath, { restampSdk: "15.0" });
  restampSdkVersion(binaryPath);

  const metadata = resolveBuildMetadata(repoRoot);
  writeFileSync(join(contentsDir, "Info.plist"), infoPlistContent(metadata, paths.plistTemplateFile), "utf8");
  compileAppIcon(paths.iconsetDir, join(resourcesDir, "AppIcon.icns"));
  copyFileSync(paths.noticeFile, join(resourcesDir, "NOTICE.txt"));
  signAppBundle(appPath, "-");
  return appPath;
}

afterEach(() => {
  if (originalCodesignEnv === undefined) {
    delete process.env.JACKIN_USAGE_CODESIGN_IDENTITY;
  } else {
    process.env.JACKIN_USAGE_CODESIGN_IDENTITY = originalCodesignEnv;
  }
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) {
      rmSync(dir, { recursive: true, force: true });
    }
  }
});

describe("metadata, schema, and Info.plist generation", () => {
  test("readExportSchema parses EXPORT_SCHEMA from repo and rejects missing or malformed sources", () => {
    const wireSource = readFileSync(join(repoRootPath(), "apps", "jackin-usage-macos", "Sources", "JackinUsage", "Jackin", "JackinWire.swift"), "utf8");
    expect(readExportSchema(repoRootPath())).toBe(Number(wireSource.match(/static let supportedSchema: UInt32 = (\d+)/)?.[1]));

    const missingRoot = createTempDir("jackin-missing-schema-");
    expect(() => readExportSchema(missingRoot)).toThrow();

    const badRoot = createTempDir("jackin-bad-schema-");
    mkdirSync(join(badRoot, "crates", "usage", "jackin-usage", "src"), { recursive: true });
    writeFileSync(join(badRoot, "crates", "usage", "jackin-usage", "src", "export.rs"), "pub const OTHER: u32 = 1;\n", "utf8");
    expect(() => readExportSchema(badRoot)).toThrow(/Unable to parse EXPORT_SCHEMA/);
  });

  test("resolveBuildMetadata reads git count, sha, and schema, with non-git fallbacks", () => {
    const nonGit = createTempDir("jackin-meta-nogit-");
    writeWorkspaceFixture(nonGit, "0.4.2", 5);
    expect(resolveBuildMetadata(nonGit)).toEqual({
      semver: "0.4.2",
      display: "0.4.2",
      buildNumber: "1",
      commit: "unknown",
      schema: 5,
    });

    const gitRoot = createTempDir("jackin-meta-git-");
    writeWorkspaceFixture(gitRoot, "0.4.2", 7);
    runGit(gitRoot, ["init"]);
    runGit(gitRoot, ["config", "user.name", "Test User"]);
    runGit(gitRoot, ["config", "user.email", "test@example.com"]);
    runGit(gitRoot, ["add", "."]);
    runGit(gitRoot, ["commit", "-m", "one"]);
    writeFileSync(join(gitRoot, "README.md"), "two\n", "utf8");
    runGit(gitRoot, ["add", "README.md"]);
    runGit(gitRoot, ["commit", "-m", "two"]);

    const headSha = runGit(gitRoot, ["rev-parse", "HEAD"]);
    expect(resolveBuildMetadata(gitRoot)).toEqual({
      semver: "0.4.2",
      display: `0.4.2-dev (${headSha.slice(0, 8)})`,
      buildNumber: "2",
      commit: headSha,
      schema: 7,
    });
  });

  test("loadInfoPlistTemplate validates JSON templates and rejects malformed inputs", () => {
    const dir = createTempDir("jackin-plist-template-");
    const valid = loadInfoPlistTemplate(resolveBundlePaths(repoRootPath()).plistTemplateFile);
    expect(valid.CFBundleIdentifier).toBe("com.jackin-project.usage");
    expect(valid.CFBundleIconFile).toBe("AppIcon");
    expect(valid.LSUIElement).toBe(true);

    const arrayJson = join(dir, "array.json");
    writeFileSync(arrayJson, "[]", "utf8");
    expect(() => loadInfoPlistTemplate(arrayJson)).toThrow(/expected JSON object/);

    const floatJson = join(dir, "float.json");
    writeFileSync(floatJson, JSON.stringify({ ...valid, BadFloat: 1.5 }), "utf8");
    expect(() => loadInfoPlistTemplate(floatJson)).toThrow(/Invalid Info.plist value/);

    const missingKeyJson = join(dir, "missing.json");
    const { CFBundleIconFile: _removed, ...incomplete } = valid;
    writeFileSync(missingKeyJson, JSON.stringify(incomplete), "utf8");
    expect(() => loadInfoPlistTemplate(missingKeyJson)).toThrow(/Missing required key CFBundleIconFile/);
  });

  test("serializePlist renders booleans, integers, XML escapes, dynamic overrides, and passes plutil -lint", () => {
    const dir = createTempDir("jackin-plist-lint-");
    const template = loadInfoPlistTemplate(resolveBundlePaths(repoRootPath()).plistTemplateFile);
    const entries = buildInfoPlistEntries(
      { ...template, DisabledFlag: false, CFBundleVersion: "999" },
      {
        semver: "0.2.0",
        display: "0.2.0-dev (deadbeef) & <test>",
        buildNumber: "42",
        commit: "deadbeef".repeat(5),
        schema: 9,
      },
    );
    const xml = serializePlist(entries);
    expect(xml).toContain("<key>LSUIElement</key>\n  <true/>");
    expect(xml).toContain("<key>DisabledFlag</key>\n  <false/>");
    expect(xml).toContain("<key>JackinUsageSchema</key>\n  <integer>9</integer>");
    expect(xml).toContain("<key>CFBundleVersion</key>\n  <string>42</string>");
    expect(xml).toContain("0.2.0-dev (deadbeef) &amp; &lt;test&gt;");

    const plistPath = join(dir, "Info.plist");
    writeFileSync(plistPath, xml, "utf8");
    expect(runCommand(["/usr/bin/plutil", "-lint", plistPath])).toContain(": OK");
  });
});

describe("vtool parsing, version comparison, and SDK restamping", () => {
  test("parseVtoolBuildOutput handles presence and absence of tool LD and rejects malformed text", () => {
    const withTool = `
Load command 11
      cmd LC_BUILD_VERSION
  cmdsize 32
 platform MACOS
    minos 15.0
      sdk 15.0
   ntools 1
     tool LD
  version 27106.1
`;
    expect(parseVtoolBuildOutput(withTool)).toEqual({
      platform: "MACOS",
      minos: "15.0",
      sdk: "15.0",
      ldVersion: "27106.1",
    });

    const withoutTool = `
 platform MACOS
    minos 15.0
      sdk 26.0
   ntools 0
`;
    expect(parseVtoolBuildOutput(withoutTool)).toEqual({
      platform: "MACOS",
      minos: "15.0",
      sdk: "26.0",
      ldVersion: null,
    });

    expect(() => parseVtoolBuildOutput("not a build section")).toThrow(/Unable to parse vtool/);
  });

  test("compareDotVersions and isSdkAtLeast handle numeric comparisons and reject non-numeric versions", () => {
    expect(compareDotVersions("26", "26.0")).toBe(0);
    expect(compareDotVersions("26.10", "26.2")).toBe(1);
    expect(compareDotVersions("26.0.1", "26.0")).toBe(1);
    expect(compareDotVersions("15.0", "26.0")).toBe(-1);
    expect(isSdkAtLeast("26.0", "26.0")).toBe(true);
    expect(isSdkAtLeast("26.1", "26.0")).toBe(true);
    expect(isSdkAtLeast("25.9", "26.0")).toBe(false);
    expect(() => compareDotVersions("26.x", "26.0")).toThrow(/Invalid version comparison/);
  });

  test(
    "restampSdkVersion updates sdk 15.0 to 26.0, preserves mode, cleans temp files, and rejects invalid binaries",
    () => {
    const dir = createTempDir("jackin-restamp-");
    const binPath = join(dir, "TestBin");
    compileFixtureBinary(binPath, { restampSdk: "15.0" });

    const before = parseVtoolBuildOutput(runCommand(["/usr/bin/vtool", "-show-build", binPath]));
    expect(before.sdk).toBe("15.0");

    const after = restampSdkVersion(binPath);
    expect(after.platform).toBe("MACOS");
    expect(after.minos).toBe("15.0");
    expect(isSdkAtLeast(after.sdk, "26.0")).toBe(true);
    expect(statSync(binPath).mode & 0o777).toBe(0o755);
    expect(readdirSync(dir).some((entry) => entry.includes(".restamp-"))).toBe(false);

    const notMachO = join(dir, "plain.txt");
    writeFileSync(notMachO, "hello\n", "utf8");
    expect(() => restampSdkVersion(notMachO)).toThrow();
    expect(() => restampSdkVersion(join(dir, "missing"))).toThrow();
  },
    SUBPROCESS_TEST_TIMEOUT_MS,
  );
});

describe("icon compilation, runtime signing, atomic copy, and zip archive", () => {
  test("compileAppIcon produces valid icns and rejects missing iconset", () => {
    const dir = createTempDir("jackin-icns-");
    const icnsPath = join(dir, "AppIcon.icns");
    compileAppIcon(resolveBundlePaths(repoRootPath()).iconsetDir, icnsPath);
    expect(readFileSync(icnsPath).subarray(0, 4).toString("ascii")).toBe("icns");

    expect(() => compileAppIcon(join(dir, "missing.iconset"), join(dir, "out.icns"))).toThrow(/Missing AppIcon iconset/);
  });

  test("resolveCodesignIdentity prefers explicit > env > ad-hoc", () => {
    process.env.JACKIN_USAGE_CODESIGN_IDENTITY = "Developer ID Application: Example";
    expect(resolveCodesignIdentity("Explicit Identity")).toBe("Explicit Identity");
    expect(resolveCodesignIdentity()).toBe("Developer ID Application: Example");
    delete process.env.JACKIN_USAGE_CODESIGN_IDENTITY;
    expect(resolveCodesignIdentity()).toBe("-");
  });

  test(
    "signAppBundle applies hardened runtime without get-task-allow, copyAppBundle swaps cleanly, and archiveAppBundle creates zip",
    () => {
    const dir = createTempDir("jackin-sign-copy-");
    const appPath = createValidBundleFixture(dir);

    const details = tryCommand(["/usr/bin/codesign", "-dv", "--verbose=4", appPath]);
    expect(`${details.stdout}\n${details.stderr}`).toMatch(/flags=0x[0-9a-f]+\([^)]*runtime[^)]*\)/i);

    const destParent = join(dir, "dest");
    const destApp = join(destParent, "Jackin Usage.app");
    mkdirSync(destApp, { recursive: true });
    writeFileSync(join(destApp, "stale.txt"), "stale", "utf8");
    copyAppBundle(appPath, destApp);
    expect(existsSync(join(destApp, "stale.txt"))).toBe(false);
    expect(readdirSync(destParent)).toEqual(["Jackin Usage.app"]);
    expect(tryCommand(["/usr/bin/codesign", "--verify", "--strict", destApp]).exitCode).toBe(0);

    const zipPath = join(dir, "jackin-usage-app.zip");
    archiveAppBundle(destApp, zipPath);
    const listing = runCommand(["/usr/bin/unzip", "-l", zipPath]);
    expect(listing).toContain("Jackin Usage.app/Contents/MacOS/JackinUsage");
  },
    SUBPROCESS_TEST_TIMEOUT_MS,
  );
});

describe("verifyBundle and bundle CLI", () => {
  test(
    "passes on a valid hermetic bundle and verify.ts CLI exits 0",
    () => {
    const dir = createTempDir("jackin-verify-ok-");
    const appPath = createValidBundleFixture(dir);
    const result = verifyBundle(appPath, repoRootPath());
    expect(result.failures).toEqual([]);

    const cli = tryCommand([
      "bun",
      "--no-env-file",
      "--config=/dev/null",
      join(repoRootPath(), "apps", "jackin-usage-macos", "tools", "verify.ts"),
      "--bundle",
      appPath,
    ]);
    expect(cli.exitCode).toBe(0);
    expect(cli.stdout).toContain(`Verified ${appPath}`);
  },
    SUBPROCESS_TEST_TIMEOUT_MS,
  );

  test(
    "rejects Sparkle, PostHog, SkyLight, and non-exempt OpenUsage references",
    () => {
    const dir = createTempDir("jackin-verify-strings-");
    const baseApp = createValidBundleFixture(dir);

    const sparkleApp = join(dir, "Sparkle.app");
    copyAppBundle(baseApp, sparkleApp);
    mkdirSync(join(sparkleApp, "Contents", "Resources", "Sparkle.framework"), { recursive: true });
    writeFileSync(join(sparkleApp, "Contents", "Resources", "Sparkle.framework", "Sparkle"), "Sparkle\n", "utf8");
    signAppBundle(sparkleApp, "-");
    const sparkleRes = verifyBundle(sparkleApp, repoRootPath());
    expect(sparkleRes.failures.some((msg) => msg.includes("Forbidden path inside bundle: Contents/Resources/Sparkle.framework"))).toBe(true);
    expect(sparkleRes.failures.some((msg) => msg.includes("Forbidden term in Contents/Resources/Sparkle.framework/Sparkle"))).toBe(true);

    const termsApp = join(dir, "Terms.app");
    copyAppBundle(baseApp, termsApp);
    writeFileSync(join(termsApp, "Contents", "Resources", "extra.txt"), "PostHog\nSkyLight\nopenusage leak\n", "utf8");
    signAppBundle(termsApp, "-");
    const termsRes = verifyBundle(termsApp, repoRootPath());
    expect(termsRes.failures.some((msg) => msg.includes("Forbidden term in Contents/Resources/extra.txt: PostHog"))).toBe(true);
    expect(termsRes.failures.some((msg) => msg.includes("Forbidden term in Contents/Resources/extra.txt: SkyLight"))).toBe(true);
    expect(termsRes.failures.some((msg) => msg.includes("Disallowed OpenUsage string in Contents/Resources/extra.txt"))).toBe(true);

    const pathApp = join(dir, "OpenUsagePath.app");
    copyAppBundle(baseApp, pathApp);
    writeFileSync(join(pathApp, "Contents", "Resources", "openusage.txt"), "clean\n", "utf8");
    signAppBundle(pathApp, "-");
    expect(verifyBundle(pathApp, repoRootPath()).failures.some((msg) => msg.includes("Forbidden path inside bundle: Contents/Resources/openusage.txt"))).toBe(true);

    const binLeakApp = join(dir, "BinLeak.app");
    copyAppBundle(baseApp, binLeakApp);
    compileFixtureBinary(join(binLeakApp, "Contents", "MacOS", "JackinUsage"), {
      embeddedText: "Unauthorized OpenUsage binary string",
    });
    restampSdkVersion(join(binLeakApp, "Contents", "MacOS", "JackinUsage"));
    signAppBundle(binLeakApp, "-");
    expect(verifyBundle(binLeakApp, repoRootPath()).failures.some((msg) => msg.includes("Disallowed OpenUsage string in Contents/MacOS/JackinUsage"))).toBe(true);

    const plistLeakApp = join(dir, "PlistLeak.app");
    copyAppBundle(baseApp, plistLeakApp);
    runCommand(["/usr/bin/plutil", "-insert", "CFBundleGetInfoString", "-string", "Derived OpenUsage", join(plistLeakApp, "Contents", "Info.plist")]);
    signAppBundle(plistLeakApp, "-");
    const plistLeakRes = verifyBundle(plistLeakApp, repoRootPath());
    expect(plistLeakRes.failures.some((msg) => msg.includes("Disallowed OpenUsage reference in Info.plist key CFBundleGetInfoString"))).toBe(true);
  },
    SUBPROCESS_TEST_TIMEOUT_MS,
  );

  test(
    "rejects plist, architecture, SDK, library, network symbol, signature, and structure defects",
    () => {
    const dir = createTempDir("jackin-verify-defects-");
    const baseApp = createValidBundleFixture(dir);

    const schemaApp = join(dir, "Schema.app");
    copyAppBundle(baseApp, schemaApp);
    runCommand(["/usr/bin/plutil", "-replace", "JackinUsageSchema", "-integer", "99", join(schemaApp, "Contents", "Info.plist")]);
    signAppBundle(schemaApp, "-");
    expect(verifyBundle(schemaApp, repoRootPath()).failures).toContain(`Info.plist JackinUsageSchema expected ${readExportSchema(repoRootPath())}, got 99`);

    const plistBadApp = join(dir, "PlistBad.app");
    copyAppBundle(baseApp, plistBadApp);
    runCommand(["/usr/bin/plutil", "-replace", "CFBundleIdentifier", "-string", "com.example.wrong", join(plistBadApp, "Contents", "Info.plist")]);
    runCommand(["/usr/bin/plutil", "-replace", "LSUIElement", "-bool", "false", join(plistBadApp, "Contents", "Info.plist")]);
    runCommand(["/usr/bin/plutil", "-replace", "CFBundleVersion", "-string", "abc", join(plistBadApp, "Contents", "Info.plist")]);
    signAppBundle(plistBadApp, "-");
    const plistBadRes = verifyBundle(plistBadApp, repoRootPath());
    expect(plistBadRes.failures.some((msg) => msg.includes("Info.plist CFBundleIdentifier expected"))).toBe(true);
    expect(plistBadRes.failures.some((msg) => msg.includes("Info.plist LSUIElement expected true"))).toBe(true);
    expect(plistBadRes.failures.some((msg) => msg.includes("Info.plist CFBundleVersion expected numeric string"))).toBe(true);

    const unstampApp = join(dir, "Unstamped.app");
    copyAppBundle(baseApp, unstampApp);
    compileFixtureBinary(join(unstampApp, "Contents", "MacOS", "JackinUsage"), { restampSdk: "15.0" });
    signAppBundle(unstampApp, "-");
    expect(verifyBundle(unstampApp, repoRootPath()).failures.some((msg) => msg.includes("vtool sdk expected >= 26.0, got 15.0"))).toBe(true);

    const x64App = join(dir, "X64.app");
    copyAppBundle(baseApp, x64App);
    compileFixtureBinary(join(x64App, "Contents", "MacOS", "JackinUsage"), { arch: "x86_64" });
    restampSdkVersion(join(x64App, "Contents", "MacOS", "JackinUsage"));
    signAppBundle(x64App, "-");
    expect(verifyBundle(x64App, repoRootPath()).failures.some((msg) => msg.includes("Expected arm64 binary from lipo -archs"))).toBe(true);

    const dylibSrc = join(dir, "custom.c");
    const dylibOut = join(dir, "libcustom.dylib");
    writeFileSync(dylibSrc, "int custom_fn(void) { return 7; }\n", "utf8");
    runCommand(["/usr/bin/clang", "-arch", "arm64", "-shared", "-install_name", "@rpath/libcustom.dylib", dylibSrc, "-o", dylibOut]);
    const nonSysApp = join(dir, "NonSys.app");
    copyAppBundle(baseApp, nonSysApp);
    compileFixtureBinary(join(nonSysApp, "Contents", "MacOS", "JackinUsage"), {
      extraFlags: [dylibOut],
      cBody: "extern int custom_fn(void); int main(void) { return custom_fn(); }",
    });
    restampSdkVersion(join(nonSysApp, "Contents", "MacOS", "JackinUsage"));
    signAppBundle(nonSysApp, "-");
    expect(verifyBundle(nonSysApp, repoRootPath()).failures.some((msg) => msg.includes("Non-system linked library in otool -L: @rpath/libcustom.dylib"))).toBe(true);

    const netApp = join(dir, "Network.app");
    copyAppBundle(baseApp, netApp);
    compileFixtureBinary(join(netApp, "Contents", "MacOS", "JackinUsage"), {
      extraFlags: ["-framework", "CFNetwork"],
      cBody: "extern const void *CFNetworkCopySystemProxySettings(void); int main(void) { return CFNetworkCopySystemProxySettings() == 0; }",
    });
    restampSdkVersion(join(netApp, "Contents", "MacOS", "JackinUsage"));
    signAppBundle(netApp, "-");
    expect(verifyBundle(netApp, repoRootPath()).failures.some((msg) => msg.includes("Disallowed network symbol in nm -u"))).toBe(true);

    const noRuntimeApp = join(dir, "NoRuntime.app");
    copyAppBundle(baseApp, noRuntimeApp);
    runCommand(["/usr/bin/codesign", "--force", "--sign", "-", noRuntimeApp]);
    expect(verifyBundle(noRuntimeApp, repoRootPath()).failures).toContain("codesign signature is missing hardened runtime flag (--options runtime)");

    const getTaskApp = join(dir, "GetTaskAllow.app");
    copyAppBundle(baseApp, getTaskApp);
    const entitlementsPath = join(dir, "debug.entitlements");
    writeFileSync(
      entitlementsPath,
      '<?xml version="1.0" encoding="UTF-8"?>\n<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n<plist version="1.0"><dict><key>com.apple.security.get-task-allow</key><true/></dict></plist>\n',
      "utf8",
    );
    runCommand([
      "/usr/bin/codesign",
      "--force",
      "--sign",
      "-",
      "--options",
      "runtime",
      "--timestamp=none",
      "--entitlements",
      entitlementsPath,
      getTaskApp,
    ]);
    expect(verifyBundle(getTaskApp, repoRootPath()).failures).toContain("Disallowed get-task-allow entitlement present in signature");

    const tamperedApp = join(dir, "Tampered.app");
    copyAppBundle(baseApp, tamperedApp);
    writeFileSync(join(tamperedApp, "Contents", "Resources", "NOTICE.txt"), "tampered\n", "utf8");
    expect(verifyBundle(tamperedApp, repoRootPath()).failures.some((msg) => msg.includes("codesign --verify --strict failed"))).toBe(true);

    const badIcnsApp = join(dir, "BadIcns.app");
    copyAppBundle(baseApp, badIcnsApp);
    writeFileSync(join(badIcnsApp, "Contents", "Resources", "AppIcon.icns"), "not-an-icns", "utf8");
    signAppBundle(badIcnsApp, "-");
    expect(verifyBundle(badIcnsApp, repoRootPath()).failures.some((msg) => msg.includes("Invalid AppIcon.icns header"))).toBe(true);

    const missingNoticeApp = join(dir, "MissingNotice.app");
    copyAppBundle(baseApp, missingNoticeApp);
    rmSync(join(missingNoticeApp, "Contents", "Resources", "NOTICE.txt"));
    signAppBundle(missingNoticeApp, "-");
    expect(verifyBundle(missingNoticeApp, repoRootPath()).failures.some((msg) => msg.includes("Missing NOTICE.txt"))).toBe(true);

    const symlinkPlistApp = join(dir, "SymlinkPlist.app");
    copyAppBundle(baseApp, symlinkPlistApp);
    const realPlist = join(dir, "external.plist");
    copyFileSync(join(symlinkPlistApp, "Contents", "Info.plist"), realPlist);
    rmSync(join(symlinkPlistApp, "Contents", "Info.plist"));
    symlinkSync(realPlist, join(symlinkPlistApp, "Contents", "Info.plist"));
    expect(verifyBundle(symlinkPlistApp, repoRootPath()).failures.some((msg) => msg.includes("Expected regular file for Info.plist"))).toBe(true);

    const cliFail = tryCommand([
      "bun",
      "--no-env-file",
      "--config=/dev/null",
      join(repoRootPath(), "apps", "jackin-usage-macos", "tools", "verify.ts"),
      "--bundle",
      schemaApp,
    ]);
    expect(cliFail.exitCode).toBe(1);
    expect(cliFail.stderr).toContain(`Info.plist JackinUsageSchema expected ${readExportSchema(repoRootPath())}, got 99`);
  },
    SUBPROCESS_TEST_TIMEOUT_MS,
  );

  test("verify.ts and bundle-app.ts reject invalid CLI arguments", () => {
    const verifyUnknown = tryCommand([
      "bun",
      "--no-env-file",
      "--config=/dev/null",
      join(repoRootPath(), "apps", "jackin-usage-macos", "tools", "verify.ts"),
      "--bogus",
    ]);
    expect(verifyUnknown.exitCode).not.toBe(0);

    const verifyMissingPath = tryCommand([
      "bun",
      "--no-env-file",
      "--config=/dev/null",
      join(repoRootPath(), "apps", "jackin-usage-macos", "tools", "verify.ts"),
      "--bundle",
    ]);
    expect(verifyMissingPath.exitCode).not.toBe(0);

    const bundleUnknown = tryCommand([
      "bun",
      "--no-env-file",
      "--config=/dev/null",
      join(repoRootPath(), "apps", "jackin-usage-macos", "scripts", "bundle-app.ts"),
      "--bogus",
    ]);
    expect(bundleUnknown.exitCode).not.toBe(0);

    const bundleMissingDir = tryCommand([
      "bun",
      "--no-env-file",
      "--config=/dev/null",
      join(repoRootPath(), "apps", "jackin-usage-macos", "scripts", "bundle-app.ts"),
      "--dir",
    ]);
    expect(bundleMissingDir.exitCode).not.toBe(0);
  });
});
