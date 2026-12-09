// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { mkdir, rm } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { EXTENSION_VERSION, GOOGLE_API, GOOGLE_CONSOLE_API, GOOGLE_PAGE, OPENAI_API, OPENAI_PAGE } from "./src/protocol";

const root = new URL(".", import.meta.url);
const dist = new URL("dist/", root);
const openAiMatches = [`${OPENAI_PAGE}/*`];
const googleMatches = [`${GOOGLE_PAGE}/*`];
const manifest = {
  manifest_version: 3,
  name: "jackin Usage Bridge",
  version: EXTENSION_VERSION,
  permissions: ["alarms", "cookies", "declarativeNetRequest", "nativeMessaging", "scripting", "storage", "webRequest"],
  host_permissions: [OPENAI_PAGE, OPENAI_API, GOOGLE_PAGE, GOOGLE_API, GOOGLE_CONSOLE_API].map((origin) => `${origin}/*`),
  background: { service_worker: "background.js", type: "module" },
  content_scripts: [
    { matches: openAiMatches, js: ["content-main.js"], run_at: "document_start", world: "MAIN" },
    { matches: openAiMatches, js: ["content-bridge.js"], run_at: "document_start", world: "ISOLATED" },
    { matches: googleMatches, all_frames: true, js: ["content-main.js"], run_at: "document_start", world: "MAIN" },
    { matches: googleMatches, all_frames: true, js: ["content-bridge.js"], run_at: "document_start", world: "ISOLATED" },
  ],
};

await rm(dist, { recursive: true, force: true });
await mkdir(dist, { recursive: true });

await Promise.all([
  Bun.build({
    entrypoints: [fileURLToPath(new URL("src/background.ts", root))],
    outdir: fileURLToPath(dist),
    minify: false,
    target: "browser",
    format: "esm",
  }),
  Bun.build({
    entrypoints: ["src/content-main.ts", "src/content-bridge.ts"].map((file) => fileURLToPath(new URL(file, root))),
    outdir: fileURLToPath(dist),
    minify: false,
    target: "browser",
    format: "iife",
  }),
]);

await Bun.write(new URL("manifest.json", dist), JSON.stringify(manifest, null, 2) + "\n");
