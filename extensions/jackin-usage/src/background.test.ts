// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "bun:test";
import { BRIDGE_SOURCE, GOOGLE_PAGE, OPENAI_API, PROTOCOL_VERSION, type ExtensionMessage } from "./protocol";

const organization = "org-Test";
const account = "012345-ABCDEF-678901";
const recipeUrl = `${GOOGLE_PAGE}/m/billing/${account}/credits`;
const apiKey = "AIza" + "A".repeat(35);
const bearer = "Bearer test-fixture";

function storage() {
  const data = new Map<string, unknown>();
  return {
    data,
    async get(keys?: string | string[] | null) {
      const selected = typeof keys === "string" ? [keys] : keys ?? [...data.keys()];
      return Object.fromEntries(selected.filter((key) => data.has(key)).map((key) => [key, data.get(key)]));
    },
    async set(items: Record<string, unknown>) {
      for (const [key, value] of Object.entries(items)) data.set(key, value);
    },
    async remove(keys: string | string[]) {
      for (const key of typeof keys === "string" ? [keys] : keys) data.delete(key);
    },
  };
}

function event<Args extends unknown[]>() {
  const listeners: Array<(...args: Args) => unknown> = [];
  return {
    addListener(listener: (...args: Args) => unknown) {
      listeners.push(listener);
    },
    emit(...args: Args) {
      for (const listener of listeners) listener(...args);
    },
  };
}

async function withWorker(
  name: string,
  fetchBilling: (url: string, init?: RequestInit) => Response | Promise<Response>,
  run: (worker: Awaited<ReturnType<typeof startWorker>>) => Promise<void>,
  options?: { openAiCookies?: boolean; tab?: chrome.tabs.Tab },
): Promise<void> {
  const originalFetch = globalThis.fetch;
  try {
    globalThis.fetch = async (input: string | URL | Request, init?: RequestInit) => fetchBilling(String(input), init);
    await run(await startWorker(name, options));
  } finally {
    globalThis.fetch = originalFetch;
    Reflect.deleteProperty(globalThis, "chrome");
  }
}

async function startWorker(name: string, options?: { openAiCookies?: boolean; tab?: chrome.tabs.Tab }) {
  const chromeId = "jackin-test-extension";
  const local = storage();
  const session = storage();
  const native = event<[unknown]>();
  const onMessage = event<[unknown, chrome.runtime.MessageSender]>();
  const onBeforeSendHeaders = event<[chrome.webRequest.RequestDetails & { requestId: string }]>();
  const onCompleted = event<[chrome.webRequest.RequestDetails & { requestId: string; statusCode: number }]>();
  const messages: ExtensionMessage[] = [];
  const subscribers = new Set<(message: ExtensionMessage) => void>();
  const chromeApi = {
    runtime: {
      id: chromeId,
      onMessage,
      connectNative: () => ({
        onMessage: native,
        onDisconnect: event<[]>(),
        postMessage(message: ExtensionMessage) {
          messages.push(message);
          for (const subscriber of subscribers) subscriber(message);
        },
      }),
    },
    storage: { local, session },
    cookies: {
      get: async ({ name }: { name: string }) => name === "SAPISID" ? { value: "sapisid-fixture" } : null,
      getAll: async () => options?.openAiCookies ? [{ name: "cookie", value: "cookie-fixture" }] : [],
    },
    tabs: { get: async () => options?.tab ?? { incognito: false } },
    alarms: { onAlarm: event<[]>(), get: async () => ({}) },
    webRequest: {
      onBeforeSendHeaders,
      onCompleted,
      onBeforeRedirect: event<[]>(),
      onErrorOccurred: event<[]>(),
    },
    declarativeNetRequest: { updateSessionRules: async () => {} },
  };
  Object.defineProperty(globalThis, "chrome", { value: chromeApi, configurable: true });
  await import(`./background.ts?${name}`);
  native.emit({ type: "hello_ack", protocol_version: PROTOCOL_VERSION, targets: [] });

  function waitFor<Type extends ExtensionMessage["type"]>(type: Type): Promise<Extract<ExtensionMessage, { type: Type }>> {
    return new Promise((resolve) => {
      const listener = (message: ExtensionMessage) => {
        if (message.type !== type) return;
        subscribers.delete(listener);
        resolve(message as Extract<ExtensionMessage, { type: Type }>);
      };
      subscribers.add(listener);
    });
  }

  return { chromeId, local, session, native, onMessage, onBeforeSendHeaders, onCompleted, messages, waitFor };
}

test("an optional OpenAI endpoint rejection preserves the credit capture and session Bearer", async () => {
  let grantsStatus = 200;
  await withWorker("openai", (url, init) => {
    expect(new Headers(init?.headers).get("Authorization")).toBe(bearer);
    if (url === `${OPENAI_API}/dashboard/billing/credit_grants`) {
      return Response.json({ total_available: 5 }, { status: grantsStatus });
    }
    expect(url).toBe(`${OPENAI_API}/dashboard/organization/data_sharing`);
    return Response.json({}, { status: 403 });
  }, async (worker) => {
    const key = `openai-bearer:${organization}`;
    await worker.session.set({ [key]: bearer });
    const targets = [{ account_id: "openai", provider: "openai-platform", identity: organization }];
    const done = worker.waitFor("refresh_done");
    worker.native.emit({ type: "refresh", request_id: "openai-success", targets });
    expect((await done).results).toEqual([{ account_id: "openai", status: "captured", message: null }]);
    expect(worker.messages.filter((message) => message.type === "capture").map(({ responses }) => responses)).toEqual([[
      { url: `${OPENAI_API}/dashboard/billing/credit_grants`, status: 200, request_org_header: organization, body: '{"total_available":5}' },
    ]]);
    expect(worker.session.data.get(key)).toBe(bearer);

    grantsStatus = 401;
    const rejected = worker.waitFor("refresh_done");
    worker.native.emit({ type: "refresh", request_id: "openai-rejected", targets });
    expect((await rejected).results).toEqual([{ account_id: "openai", status: "not_signed_in", message: null }]);
    expect(worker.messages.filter((message) => message.type === "capture").length).toBe(1);
    expect(worker.session.data.has(key)).toBe(false);
  });
});

test("a passive Google hint replays billing and keeps observed credentials in session storage", async () => {
  await withWorker("google", (url, init) => {
    const headers = new Headers(init?.headers);
    expect(headers.get("Authorization")?.startsWith("SAPISIDHASH ")).toBe(true);
    if (url === recipeUrl) {
      expect(headers.get("X-Goog-Api-Key")).toBe(apiKey);
      expect(headers.get("X-Goog-AuthUser")).toBe("1");
      return Response.json({ source: "service-worker-response" });
    }
    expect(url).toBe(recipeUrl.replace("/credits", "/overview"));
    return Response.json({ source: "failed-recipe" }, { status: 404 });
  }, async (worker) => {
    const pageUrl = `${GOOGLE_PAGE}/billing/${account}`;
    const tab = { id: 42, incognito: false, url: pageUrl };
    const request = { requestId: "request-1", tabId: 42, frameId: 0, documentId: "document", url: recipeUrl, method: "GET", initiator: GOOGLE_PAGE };
    worker.onBeforeSendHeaders.emit({ ...request, requestHeaders: [
      { name: "X-Goog-Api-Key", value: apiKey }, { name: "X-Goog-AuthUser", value: "1" },
    ] });
    worker.onCompleted.emit({ ...request, statusCode: 200 });
    const recipe = { provider: "google-cloud-billing", identityHint: account, url: recipeUrl, method: "GET" };
    const captured = worker.waitFor("capture");
    worker.onMessage.emit({
      source: BRIDGE_SOURCE,
      pageUrl,
      recipes: [recipe, { ...recipe, url: recipeUrl.replace("/credits", "/overview") }],
      page: { url: pageUrl },
      responses: [{ url: recipeUrl, status: 200, body: '{"source":"page-sentinel"}' }],
      observedOrgs: [],
    }, { id: worker.chromeId, frameId: 0, documentId: "document", tab, url: pageUrl });
    const capture = await captured;
    expect(capture.request_id).toBeNull();
    expect(capture.identity).toBe(account);
    expect(capture.responses.map(({ body }) => body)).toEqual(['{"source":"service-worker-response"}']);
    expect(JSON.stringify([...worker.local.data.values()])).not.toContain(apiKey);
    expect(JSON.stringify([...worker.session.data.values()])).toContain(apiKey);
    expect(JSON.stringify([...worker.session.data.values()])).toContain('"xGoogAuthUser":"1"');
  });
});


test("a passive OpenAI billing load resolves the default org without recording failed or unrelated headers", async () => {
  const pageUrl = "https://platform.openai.com/settings/organization/billing/credit-grants";
  const tab = { id: 47, incognito: false, url: pageUrl };
  await withWorker("openai-passive", (url, init) => {
    expect(init?.credentials).toBe("include");
    if (url === "https://platform.openai.com/api/auth/session") return Response.json({ accessToken: "test-fixture" });
    const headers = new Headers(init?.headers);
    expect(headers.get("Authorization")).toBe(bearer);
    if (url === `${OPENAI_API}/v1/me`) {
      return Response.json({ orgs: { data: [{ id: "org-Other" }, { id: organization, is_default: true }] } });
    }
    expect(headers.get("OpenAI-Organization")).toBe(organization);
    if (url === `${OPENAI_API}/dashboard/organization/data_sharing`) return Response.json({}, { status: 404 });
    expect(url).toBe(`${OPENAI_API}/dashboard/billing/credit_grants`);
    return Response.json({ total_available: 7 });
  }, async (worker) => {
    const requests = [
      { identity: "org-Failed", url: `${OPENAI_API}/dashboard/billing/credit_grants`, statusCode: 403 },
      { identity: "org-Unrelated", url: `${OPENAI_API}/v1/organizations`, statusCode: 200 },
    ];
    for (const { identity, url, statusCode } of requests) {
      const request = { requestId: identity, tabId: 47, frameId: 0, documentId: "openai-document", url, method: "GET", initiator: "https://platform.openai.com" };
      worker.onBeforeSendHeaders.emit({ ...request, requestHeaders: [
        { name: "Authorization", value: "Bearer discarded-fixture" }, { name: "OpenAI-Organization", value: identity },
      ] });
      worker.onCompleted.emit({ ...request, statusCode });
    }
    const captured = worker.waitFor("capture");
    worker.onMessage.emit({
      source: BRIDGE_SOURCE, pageUrl, recipes: [], page: { url: pageUrl }, responses: [], observedOrgs: [],
    }, { id: worker.chromeId, frameId: 0, documentId: "openai-document", tab, url: pageUrl });
    const capture = await captured;
    expect(capture.identity).toBe(organization);
    expect(capture.observed_orgs).toEqual([organization]);
    expect(capture.responses[0]?.request_org_header).toBe(organization);
    expect([...worker.session.data.entries()]).toEqual([["openai-bearer:session", bearer]]);
  }, { openAiCookies: true, tab });
});

test("a fast active target can publish its capture while another target is still fetching", async () => {
  let releaseSlow = () => {};
  const slow = new Promise<Response>((resolve) => {
    releaseSlow = () => resolve(Response.json({ total_available: 1 }));
  });
  await withWorker("active-parallel", (url, init) => {
    if (url === `${OPENAI_API}/dashboard/organization/data_sharing`) return Response.json({});
    expect(url).toBe(`${OPENAI_API}/dashboard/billing/credit_grants`);
    const org = new Headers(init?.headers).get("OpenAI-Organization");
    return org === "org-Slow" ? slow : Response.json({ total_available: 2 });
  }, async (worker) => {
    await worker.session.set({ "openai-bearer:session": bearer });
    const targets = [
      { account_id: "slow", provider: "openai-platform", identity: "org-Slow" },
      { account_id: "fast", provider: "openai-platform", identity: "org-Fast" },
    ];
    const captured = worker.waitFor("capture");
    const done = worker.waitFor("refresh_done");
    worker.native.emit({ type: "refresh", request_id: "parallel", targets });
    let timer: ReturnType<typeof setTimeout> | undefined;
    let first: Awaited<typeof captured> | null = null;
    try {
      first = await Promise.race([captured, new Promise<null>((resolve) => { timer = setTimeout(() => resolve(null), 300); })]);
    } finally {
      clearTimeout(timer);
      releaseSlow();
    }
    const complete = await done;
    expect(first?.identity).toBe("org-Fast");
    expect(complete.results).toEqual([
      { account_id: "slow", status: "captured", message: null },
      { account_id: "fast", status: "captured", message: null },
    ]);
  });
});
