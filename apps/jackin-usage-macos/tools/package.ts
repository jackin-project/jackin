// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { join } from "node:path";
import { archiveAppBundle, assembleAppBundle, copyAppBundle, defaultRepoRoot } from "./bundle-lib";

function main(): void {
  const repoRoot = defaultRepoRoot();
  const distApp = join(repoRoot, "dist", "Jackin Usage.app");
  const distZip = join(repoRoot, "dist", "jackin-usage-app.zip");
  const targetApp = join(repoRoot, "target", "macos", "Jackin Usage.app");

  assembleAppBundle({
    configuration: "release",
    destinationApp: distApp,
    repoRoot,
  });
  copyAppBundle(distApp, targetApp);
  archiveAppBundle(distApp, distZip);

  console.log(`Packaged ${distApp}`);
  console.log(`Archived ${distZip}`);
}

if (import.meta.main) {
  main();
}
