// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { homedir } from "node:os";
import { join, resolve } from "node:path";
import {
  assembleAppBundle,
  copyAppBundle,
  defaultRepoRoot,
  runCommand,
  smokeTestBundle,
} from "../tools/bundle-lib";

export type { BuildVersion, GitVersionInfo } from "../tools/bundle-lib";
export {
  formatDisplayVersion,
  infoPlistContent,
  readCrateVersion,
  readGitVersionInfo,
  resolveBuildVersion,
} from "../tools/bundle-lib";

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

async function main(): Promise<void> {
  const options = parseArgs(Bun.argv.slice(2));
  const repoRoot = defaultRepoRoot();
  const outputApp = join(repoRoot, "target", "macos", "Jackin Usage.app");

  assembleAppBundle({
    configuration: options.configuration,
    destinationApp: outputApp,
    repoRoot,
  });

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
