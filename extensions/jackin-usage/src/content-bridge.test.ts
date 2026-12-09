// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "bun:test";
import {
  BRIDGE_SOURCE,
  GOOGLE_PAGE,
  MAIN_SOURCE,
  OPENAI_AUTH_STORAGE_KEY,
  OPENAI_PAGE,
  OPENAI_SESSION_QUERY_SOURCE,
  OPENAI_SESSION_SOURCE,
} from "./protocol";

interface BridgeHarnessOptions {
  href: string;
  isTop?: boolean;
  readyState?: DocumentReadyState;
  initialStorage?: Record<string, string>;
}

async function withContentBridge(
  name: string,
  options: BridgeHarnessOptions,
  run: (harness: {
    sentMessages: unknown[];
    storageData: Map<string, string>;
    emitWindow: (type: string, event: unknown) => void;
    emitDocument: (type: string, event: unknown) => void;
    queryRuntime: (message: unknown) => unknown;
    setHref: (href: string) => void;
    setReadyState: (state: DocumentReadyState) => void;
  }) => Promise<void>,
): Promise<void> {
  const originals = new Map<PropertyKey, PropertyDescriptor | undefined>();
  for (const key of ["window", "location", "document", "chrome"] as const) {
    originals.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
  }
  const intervals: number[] = [];
  const timeouts: number[] = [];
  const windowListeners = new Map<string, Array<(event: unknown) => void>>();
  const docListeners = new Map<string, Array<(event: unknown) => void>>();
  const runtimeListeners: Array<(message: unknown, sender: unknown, sendResponse: (res?: unknown) => void) => void> = [];
  const sentMessages: unknown[] = [];
  const storageData = new Map(Object.entries(options.initialStorage ?? {}));
  let currentUrl = new URL(options.href);
  let readyState: DocumentReadyState = options.readyState ?? "complete";

  const locationObj = {
    get href() { return currentUrl.href; },
    get origin() { return currentUrl.origin; },
  };
  const windowObj: Record<string, unknown> = {
    location: locationObj,
    localStorage: {
      getItem: (key: string) => storageData.get(key) ?? null,
    },
    addEventListener: (type: string, listener: (event: unknown) => void) => {
      const list = windowListeners.get(type) ?? [];
      list.push(listener);
      windowListeners.set(type, list);
    },
    setTimeout: (fn: () => void, ms: number) => {
      const id = Number(setTimeout(fn, ms));
      timeouts.push(id);
      return id;
    },
    clearTimeout: (id: number | undefined) => {
      if (id !== undefined) clearTimeout(id);
    },
    setInterval: (fn: () => void, ms: number) => {
      const id = Number(setInterval(fn, ms));
      intervals.push(id);
      return id;
    },
  };
  windowObj.top = options.isTop === false ? {} : windowObj;

  const documentObj = {
    get readyState() { return readyState; },
    addEventListener: (type: string, listener: (event: unknown) => void) => {
      const list = docListeners.get(type) ?? [];
      list.push(listener);
      docListeners.set(type, list);
    },
  };
  const chromeObj = {
    runtime: {
      sendMessage: async (message: unknown) => {
        sentMessages.push(message);
      },
      onMessage: {
        addListener: (listener: (message: unknown, sender: unknown, sendResponse: (res?: unknown) => void) => void) => {
          runtimeListeners.push(listener);
        },
      },
    },
  };

  Object.defineProperty(globalThis, "window", { value: windowObj, configurable: true });
  Object.defineProperty(globalThis, "location", { value: locationObj, configurable: true });
  Object.defineProperty(globalThis, "document", { value: documentObj, configurable: true });
  Object.defineProperty(globalThis, "chrome", { value: chromeObj, configurable: true });

  try {
    await import(`./content-bridge.ts?${name}`);
    await run({
      sentMessages,
      storageData,
      emitWindow(type, event) {
        for (const listener of windowListeners.get(type) ?? []) listener(event);
      },
      emitDocument(type, event) {
        for (const listener of docListeners.get(type) ?? []) listener(event);
      },
      queryRuntime(message) {
        let reply: unknown = undefined;
        for (const listener of runtimeListeners) {
          listener(message, {}, (response) => { reply = response; });
        }
        return reply;
      },
      setHref(href) {
        currentUrl = new URL(href);
      },
      setReadyState(state) {
        readyState = state;
      },
    });
  } finally {
    for (const id of intervals) clearInterval(id);
    for (const id of timeouts) clearTimeout(id);
    for (const [key, descriptor] of originals) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  }
}

test("OpenAI top frame syncs oai-auth:onboard updates, signouts, and runtime queries without leaking secrets", async () => {
  const onboard = JSON.stringify({
    accessToken: "jwt.access.one",
    refreshToken: "refresh-secret-one",
    idToken: "id-secret-one",
    tokenType: "Bearer",
  });
  await withContentBridge("openai-top", {
    href: `${OPENAI_PAGE}/settings/organization/billing/credit-grants`,
    initialStorage: { [OPENAI_AUTH_STORAGE_KEY]: onboard },
  }, async (harness) => {
    expect(harness.sentMessages).toEqual([{ source: OPENAI_SESSION_SOURCE, accessToken: "jwt.access.one" }]);
    expect(JSON.stringify(harness.sentMessages)).not.toContain("refresh-secret-one");
    expect(JSON.stringify(harness.sentMessages)).not.toContain("id-secret-one");

    const updated = JSON.stringify({ accessToken: "jwt.access.two", refreshToken: "refresh-secret-two", tokenType: "Bearer" });
    harness.storageData.set(OPENAI_AUTH_STORAGE_KEY, updated);
    harness.emitWindow("storage", { key: OPENAI_AUTH_STORAGE_KEY });
    expect(harness.sentMessages.at(-1)).toEqual({ source: OPENAI_SESSION_SOURCE, accessToken: "jwt.access.two" });
    expect(harness.queryRuntime({ source: OPENAI_SESSION_QUERY_SOURCE })).toEqual({
      source: OPENAI_SESSION_SOURCE,
      accessToken: "jwt.access.two",
    });

    harness.storageData.delete(OPENAI_AUTH_STORAGE_KEY);
    harness.emitWindow("storage", { key: null });
    expect(harness.sentMessages.at(-1)).toEqual({ source: OPENAI_SESSION_SOURCE, accessToken: null });
    expect(harness.queryRuntime({ source: OPENAI_SESSION_QUERY_SOURCE })).toEqual({
      source: OPENAI_SESSION_SOURCE,
      accessToken: null,
    });
  });
});

test("OpenAI subframes ignore oai-auth:onboard, runtime queries, and billing hints", async () => {
  const onboard = JSON.stringify({ accessToken: "jwt.access.subframe", tokenType: "Bearer" });
  await withContentBridge("openai-subframe", {
    href: `${OPENAI_PAGE}/settings/organization/billing/credit-grants`,
    isTop: false,
    initialStorage: { [OPENAI_AUTH_STORAGE_KEY]: onboard },
  }, async (harness) => {
    harness.emitWindow("pageshow", {});
    await new Promise((resolve) => setTimeout(resolve, 500));
    expect(harness.sentMessages).toHaveLength(0);
    expect(harness.queryRuntime({ source: OPENAI_SESSION_QUERY_SOURCE })).toBe(undefined);
  });
});

test("Google subframes suppress empty navigation hints and forward observed billing recipes", async () => {
  const account = "012345-ABCDEF-678901";
  const pageUrl = `${GOOGLE_PAGE}/billing/${account}`;
  const recipe = {
    provider: "google-cloud-billing",
    identityHint: account,
    url: `${GOOGLE_PAGE}/m/billing/${account}/credits`,
    method: "GET",
    authUser: "2",
  };
  await withContentBridge("google-subframe", {
    href: pageUrl,
    isTop: false,
  }, async (harness) => {
    harness.emitWindow("pageshow", {});
    await new Promise((resolve) => setTimeout(resolve, 500));
    expect(harness.sentMessages).toHaveLength(0);

    harness.emitWindow("message", {
      source: window,
      origin: GOOGLE_PAGE,
      data: { source: MAIN_SOURCE, pageUrl, recipe },
    });
    await new Promise((resolve) => setTimeout(resolve, 500));
    expect(harness.sentMessages).toEqual([{
      source: BRIDGE_SOURCE,
      pageUrl,
      recipes: [{ ...recipe, contentType: null, requestBody: null }],
    }]);
  });
});

test("OpenAI non-auth navigation and DOMContentLoaded do not emit null signout when oai-auth:onboard was never present", async () => {
  await withContentBridge("openai-absent-onboard", {
    href: `${OPENAI_PAGE}/settings/organization/billing/credit-grants`,
    readyState: "loading",
  }, async (harness) => {
    harness.setReadyState("interactive");
    harness.emitDocument("DOMContentLoaded", {});
    harness.setReadyState("complete");
    harness.emitWindow("pageshow", {});
    harness.emitWindow("popstate", {});
    await new Promise((resolve) => setTimeout(resolve, 820));
    expect(harness.sentMessages.filter((message) => {
      const record = message as { source?: string; accessToken?: unknown };
      return record.source === OPENAI_SESSION_SOURCE && record.accessToken === null;
    })).toHaveLength(0);

    harness.setHref(`${OPENAI_PAGE}/login`);
    harness.emitWindow("popstate", {});
    expect(harness.sentMessages.at(-1)).toEqual({ source: OPENAI_SESSION_SOURCE, accessToken: null });
  });
});
