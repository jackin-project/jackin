// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "bun:test";
import {
  BRIDGE_SOURCE,
  GOOGLE_API,
  GOOGLE_CONSOLE_API,
  GOOGLE_PAGE,
  OPENAI_API,
  OPENAI_AUTH_STORAGE_KEY,
  OPENAI_PAGE,
  OPENAI_SESSION_QUERY_SOURCE,
  OPENAI_SESSION_SOURCE,
  PROTOCOL_VERSION,
  asRecord,
  type ExtensionMessage,
} from "./protocol";

const organization = "org-Test";
const account = "012345-ABCDEF-678901";
const googlePage = `${GOOGLE_PAGE}/billing/${account}`;
const googleGet = `${GOOGLE_PAGE}/m/billing/${account}/credits`;
const googlePost = `${GOOGLE_API}/v1/CloudBilling/GetCredits`;
const googleFreeTrialUrl = `${GOOGLE_CONSOLE_API}/v3/entityServices/FreetrialEntityService/schemas/FREETRIAL_GRAPHQL:batchGraphql`;
const openAiPage = `${OPENAI_PAGE}/settings/organization/billing/credit-grants`;
const openAiGrants = `${OPENAI_API}/dashboard/billing/credit_grants`;
const openAiMe = `${OPENAI_API}/v1/me`;
const openAiUsage = `${OPENAI_API}/v1/usage`;
const apiKey = "AIza" + "A".repeat(35);
const openAiTarget = { account_id: "openai", provider: "openai-platform", identity: organization };
const googleTarget = { account_id: "google", provider: "google-cloud-billing", identity: account };

function storage(initial?: Record<string, unknown>) {
  const data = new Map(Object.entries(initial ?? {}));
  return {
    data,
    async get(keys?: string | string[] | null) {
      const selected = typeof keys === "string" ? [keys] : keys ?? [...data.keys()];
      return Object.fromEntries(selected.filter((key) => data.has(key)).map((key) => [key, structuredClone(data.get(key))]));
    },
    async set(items: Record<string, unknown>) {
      for (const [key, value] of Object.entries(items)) data.set(key, structuredClone(value));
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

interface WorkerTab {
  id: number;
  url: string;
  incognito?: boolean;
  active?: boolean;
  token?: string | null;
  sendMessageFails?: boolean;
  executeToken?: string | null;
}

interface WorkerOptions {
  openAiCookie?: () => string | null;
  openAiCookies?: () => chrome.cookies.Cookie[];
  tabs?: () => WorkerTab[];
  initialLocal?: Record<string, unknown>;
}

async function withWorker(
  name: string,
  fetchBilling: (url: string, init?: RequestInit) => Response | Promise<Response>,
  run: (worker: Awaited<ReturnType<typeof startWorker>>) => Promise<void>,
  options?: WorkerOptions,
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

async function startWorker(name: string, options?: WorkerOptions) {
  const chromeId = "jackin-test-extension";
  const local = storage(options?.initialLocal);
  const session = storage();
  const native = event<[unknown]>();
  const onMessage = event<[unknown, chrome.runtime.MessageSender]>();
  const onBeforeRequest = event<[chrome.webRequest.RequestBodyDetails]>();
  const onCookieChanged = event<[{ cookie: chrome.cookies.Cookie }]>();
  const onBeforeSendHeaders = event<[chrome.webRequest.RequestDetails]>();
  const onCompleted = event<[chrome.webRequest.CompletedDetails]>();
  const onErrorOccurred = event<[chrome.webRequest.RequestDetails]>();
  const messages: ExtensionMessage[] = [];
  const subscribers = new Set<(message: ExtensionMessage) => void>();
  const currentTabs = () => options?.tabs?.() ?? [{ id: 42, url: googlePage, incognito: false }];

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
      onChanged: onCookieChanged,
      get: async ({ name }: { name: string }) => name === "SAPISID" ? { value: "sapisid-fixture" } : null,
      getAll: async () => {
        if (options?.openAiCookies) return options.openAiCookies();
        const value = options?.openAiCookie?.();
        return value ? [{ name: "cookie", value }] : [];
      },
    },
    tabs: {
      get: async (tabId: number) => {
        const found = currentTabs().find((tab) => tab.id === tabId);
        return found ?? { id: tabId, incognito: false, url: googlePage };
      },
      query: async (queryInfo: chrome.tabs.QueryInfo) => {
        const patterns = typeof queryInfo.url === "string" ? [queryInfo.url] : queryInfo.url ?? [];
        return currentTabs().filter((tab) => !patterns.length || patterns.some((pattern) => {
          const prefix = pattern.endsWith("*") ? pattern.slice(0, -1) : pattern;
          return tab.url.startsWith(prefix);
        }));
      },
      sendMessage: async (tabId: number, message: unknown) => {
        const found = currentTabs().find((tab) => tab.id === tabId);
        if (!found || found.sendMessageFails) throw new Error("Could not establish connection. Receiving end does not exist.");
        const record = asRecord(message);
        if (record?.source === OPENAI_SESSION_QUERY_SOURCE) {
          return { source: OPENAI_SESSION_SOURCE, accessToken: found.token ?? null };
        }
        return undefined;
      },
    },
    scripting: {
      executeScript: async <Args extends unknown[], Result>(injection: chrome.scripting.ScriptInjection<Args, Result>) => {
        const found = currentTabs().find((tab) => tab.id === injection.target.tabId);
        if (!found) throw new Error("No tab");
        const token = found.executeToken !== undefined ? found.executeToken : found.token ?? null;
        const raw = token === null ? null : JSON.stringify({ accessToken: token, refreshToken: "refresh-fixture", tokenType: "Bearer" });
        const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
        const mockWindow: Record<string, unknown> = {
          location: { origin: OPENAI_PAGE },
          localStorage: { getItem: (key: string) => key === OPENAI_AUTH_STORAGE_KEY ? raw : null },
        };
        mockWindow.top = mockWindow;
        Object.defineProperty(globalThis, "window", { value: mockWindow, configurable: true });
        try {
          const args = (injection.args ?? []) as Args;
          return [{ frameId: 0, result: injection.func(...args) }];
        } finally {
          if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
          else Reflect.deleteProperty(globalThis, "window");
        }
      },
    },
    alarms: { onAlarm: event<[]>(), get: async () => ({}) },
    webRequest: {
      onBeforeRequest,
      onBeforeSendHeaders,
      onCompleted,
      onBeforeRedirect: event<[]>(),
      onErrorOccurred,
    },
    declarativeNetRequest: { updateSessionRules: async () => {} },
  };
  Object.defineProperty(globalThis, "chrome", { value: chromeApi, configurable: true });
  await import(`./background.ts?${name}`);
  native.emit({ type: "hello_ack", protocol_version: PROTOCOL_VERSION });

  function waitFor<Type extends ExtensionMessage["type"]>(type: Type, requestId?: string | null) {
    return new Promise<Extract<ExtensionMessage, { type: Type }>>((resolve) => {
      const listener = (message: ExtensionMessage) => {
        if (message.type !== type || requestId !== undefined && (!("request_id" in message) || message.request_id !== requestId)) return;
        subscribers.delete(listener);
        resolve(message as Extract<ExtensionMessage, { type: Type }>);
      };
      subscribers.add(listener);
    });
  }

  function refresh(requestId: string, targets: unknown[]) {
    const done = waitFor("refresh_done", requestId);
    native.emit({ type: "refresh", request_id: requestId, targets });
    return done;
  }

  function hint(pageUrl: string, recipes: unknown[] = [], documentId = "document", frameId = 0, tabUrl = pageUrl) {
    const tab = { id: 42, incognito: false, url: tabUrl };
    onMessage.emit({ source: BRIDGE_SOURCE, pageUrl, recipes }, { id: chromeId, frameId, documentId, tab, url: pageUrl });
  }

  function emitOpenAiSession(accessToken: string | null, tab: { id?: number; url?: string; incognito?: boolean } = { id: 7, url: openAiPage, incognito: false }) {
    onMessage.emit(
      { source: OPENAI_SESSION_SOURCE, accessToken },
      { id: chromeId, frameId: 0, documentId: "openai-doc", tab, url: tab.url ?? openAiPage },
    );
  }

  function observeOpenAiApi(url: string, headers: chrome.webRequest.Header[], tabId = 7) {
    const details = {
      requestId: crypto.randomUUID(), tabId, frameId: 0, documentId: "openai-doc", url, method: "GET", initiator: OPENAI_PAGE,
    };
    onBeforeSendHeaders.emit({ ...details, requestHeaders: headers });
  }

  function observeGoogle(
    url: string,
    method: string,
    headers: chrome.webRequest.Header[] = [],
    body?: string,
    documentId: string | undefined = "document",
    frameId = 0,
    completedStatus?: number,
  ) {
    const details = {
      requestId: crypto.randomUUID(), tabId: 42, frameId, documentId, url, method, initiator: GOOGLE_PAGE,
    };
    if (body) {
      onBeforeRequest.emit({
        ...details, requestBody: { raw: [{ bytes: new TextEncoder().encode(body).buffer }] },
      });
    }
    onBeforeSendHeaders.emit({ ...details, requestHeaders: headers });
    if (completedStatus !== undefined) {
      onCompleted.emit({ ...details, statusCode: completedStatus });
    }
    return details;
  }

  return {
    local,
    session,
    native,
    messages,
    waitFor,
    refresh,
    hint,
    emitOpenAiSession,
    observeOpenAiApi,
    observeGoogle,
    onCookieChanged,
    onCompleted,
    onErrorOccurred,
  };
}

function gate() {
  let resolve = () => {};
  const promise = new Promise<void>((release) => { resolve = release; });
  return { promise, resolve };
}

test("OpenAI acquires bearer from oai-auth:onboard tabs, scripting fallback, and webRequest, and handles not_signed_in", async () => {
  let tabs: WorkerTab[] = [];
  let accepted = "tab-token";
  await withWorker("openai-sources", (url, init) => {
    expect(url).toBe(openAiGrants);
    const authorization = new Headers(init?.headers).get("Authorization");
    return authorization === `Bearer ${accepted}`
      ? Response.json({ total_available: accepted === "tab-token" ? 5 : accepted === "script-token" ? 8 : 11 })
      : Response.json({}, { status: 401 });
  }, async (worker) => {
    expect((await worker.refresh("missing", [openAiTarget])).results[0]?.status).toBe("not_signed_in");

    tabs = [
      { id: 1, url: openAiPage, incognito: true, token: "incognito-secret" },
      { id: 2, url: openAiPage, incognito: false, token: "tab-token" },
    ];
    expect((await worker.refresh("send-message", [openAiTarget])).results[0]?.status).toBe("captured");
    expect(JSON.stringify([...worker.session.data.values()])).toContain("Bearer tab-token");
    expect(JSON.stringify([...worker.local.data.values()])).not.toContain("Bearer ");

    worker.session.data.clear();
    accepted = "script-token";
    tabs = [
      { id: 3, url: openAiPage, incognito: false, sendMessageFails: true, executeToken: "script-token" },
    ];
    expect((await worker.refresh("execute-script", [openAiTarget])).results[0]?.status).toBe("captured");

    accepted = "webrequest-token";
    tabs = [
      { id: 7, url: openAiPage, incognito: false, token: null },
      { id: 8, url: openAiPage, incognito: true, token: "incognito-web" },
      { id: 9, url: googlePage, incognito: false, token: null },
    ];
    worker.observeOpenAiApi(openAiUsage, [{ name: "Authorization", value: "Bearer incognito-web" }], 8);
    worker.observeOpenAiApi(openAiUsage, [{ name: "Authorization", value: "Bearer wrong-origin-web" }], 9);
    worker.observeOpenAiApi(openAiUsage, [{ name: "Authorization", value: "Bearer webrequest-token" }], 7);
    expect((await worker.refresh("webrequest", [openAiTarget])).results[0]?.status).toBe("captured");

    accepted = "never-matches";
    expect((await worker.refresh("expired", [openAiTarget])).results[0]?.status).toBe("not_signed_in");
    expect(JSON.stringify([...worker.session.data.values()])).not.toContain("Bearer ");
  }, { tabs: () => tabs });
});

test("OpenAI renews once after grants 401 and binds the cached bearer to current auth cookies", async () => {
  let cookie: string | null = "first";
  let accepted = "seed";
  let token = "seed";
  await withWorker("openai-cookies", (url, init) => {
    if (url !== openAiGrants) return Response.json({}, { status: 403 });
    const authorization = new Headers(init?.headers).get("Authorization");
    return authorization === `Bearer ${accepted}`
      ? Response.json({ total_available: accepted === "seed" ? 5 : 8 })
      : Response.json({}, { status: 401 });
  }, async (worker) => {
    expect((await worker.refresh("seed", [openAiTarget])).results[0]?.status).toBe("captured");
    token = "renewed";
    accepted = "renewed";
    expect((await worker.refresh("renew", [openAiTarget])).results[0]?.status).toBe("captured");
    expect(worker.messages.filter((message) => message.type === "capture").map(({ responses }) => responses[0]?.body))
      .toEqual(['{"total_available":5}', '{"total_available":8}']);

    cookie = "changed";
    token = "replacement";
    await worker.refresh("new-cookies", [openAiTarget]);
    expect(worker.messages.filter((message) => message.type === "capture")).toHaveLength(2);
    expect(JSON.stringify([...worker.session.data.values()])).not.toContain("Bearer ");

    cookie = null;
    token = "after-signout";
    const stillInTab = await worker.refresh("no-cookies", [openAiTarget]);
    expect(stillInTab.results[0]?.status).toBe("not_signed_in");
  }, {
    openAiCookie: () => cookie,
    tabs: () => [{ id: 7, url: openAiPage, incognito: false, token }],
  });
});

test("Cloudflare and Stripe cookies do not abort OpenAI refreshes while auth cookies and session signouts do", async () => {
  const inFlight = gate();
  const release = gate();
  let cookies: chrome.cookies.Cookie[] = [{ name: "oai-did", value: "first" }];
  let token: string | null = "first-token";
  let wait = false;
  await withWorker("openai-cookie-change", async (url, init) => {
    if (url !== openAiGrants) return Response.json({}, { status: 403 });
    if (wait) {
      inFlight.resolve();
      await release.promise;
    }
    return Response.json({ total_available: init?.signal?.aborted ? 99 : 7 });
  }, async (worker) => {
    wait = true;
    const cfRefresh = worker.refresh("cf-noise", [openAiTarget]);
    await inFlight.promise;
    cookies = [{ name: "oai-did", value: "first" }, { name: "__cf_bm", value: "rotated" }];
    for (const name of ["__cf_bm", "_cfuvid", "__stripe_mid", "__stripe_sid"]) {
      worker.onCookieChanged.emit({ cookie: { name, value: "rotated", domain: ".openai.com", path: "/" } });
    }
    release.resolve();
    expect((await cfRefresh).results[0]?.status).toBe("captured");

    const authAbort = gate();
    const authRelease = gate();
    const originalFetch = globalThis.fetch;
    globalThis.fetch = async (input, init) => {
      authAbort.resolve();
      await authRelease.promise;
      expect(init?.signal?.aborted).toBe(true);
      return originalFetch(input, init);
    };
    const stale = worker.refresh("stale-cookie", [openAiTarget]);
    await authAbort.promise;
    cookies = [{ name: "oai-did", value: "second" }];
    token = "second-token";
    worker.onCookieChanged.emit({ cookie: { name: "oai-did", value: "second", domain: "platform.openai.com", path: "/" } });
    authRelease.resolve();
    expect((await stale).results[0]).toEqual({
      account_id: "openai", status: "error", code: "capture_unavailable",
    });

    const signoutAbort = gate();
    const signoutRelease = gate();
    globalThis.fetch = async (input, init) => {
      signoutAbort.resolve();
      await signoutRelease.promise;
      expect(init?.signal?.aborted).toBe(true);
      return originalFetch(input, init);
    };
    const beforeSignout = worker.refresh("stale-signout", [openAiTarget]);
    await signoutAbort.promise;
    token = null;
    worker.emitOpenAiSession(null);
    signoutRelease.resolve();
    expect((await beforeSignout).results[0]).toEqual({
      account_id: "openai", status: "error", code: "capture_unavailable",
    });
    expect((await worker.refresh("after-signout", [openAiTarget])).results[0]?.status).toBe("not_signed_in");
  }, {
    openAiCookies: () => cookies,
    tabs: () => [{ id: 7, url: openAiPage, incognito: false, token }],
  });
});

test("OpenAI checks /v1/me membership on grants 403/404 and reports identity_mismatch for foreign profiles", async () => {
  let token = "seed";
  let grantsStatus = 403;
  let meCalls = 0;
  let meResponse: () => Response = () => Response.json({ orgs: { data: [{ id: "org-Other" }] } });

  await withWorker("openai-org-mismatch", (url, init) => {
    const authorization = new Headers(init?.headers).get("Authorization");
    if (url === openAiMe) {
      meCalls++;
      return meResponse();
    }
    if (url === openAiGrants) {
      if (authorization === "Bearer renewed") return Response.json({ total_available: 12 });
      return Response.json({}, { status: grantsStatus });
    }
    return Response.json({}, { status: 404 });
  }, async (worker) => {
    worker.emitOpenAiSession("seed");
    const foreign = await worker.refresh("foreign-403", [
      openAiTarget,
      { account_id: "second", provider: "openai-platform", identity: "org-SecondForeign" },
    ]);
    expect(foreign.results).toEqual([
      { account_id: "openai", status: "identity_mismatch" },
      { account_id: "second", status: "identity_mismatch" },
    ]);
    expect(meCalls).toBe(1);

    const member403 = await worker.refresh("member-check-403", [
      { account_id: "other", provider: "openai-platform", identity: "org-Other" },
    ]);
    expect(member403.results[0]).toEqual({ account_id: "other", status: "error", code: "service" });

    grantsStatus = 404;
    const member404 = await worker.refresh("member-check-404", [
      { account_id: "other", provider: "openai-platform", identity: "org-Other" },
    ]);
    expect(member404.results[0]).toEqual({ account_id: "other", status: "error", code: "service" });

    token = "foreign-404-token";
    worker.emitOpenAiSession("foreign-404-token");
    const foreign404 = await worker.refresh("foreign-404", [openAiTarget]);
    expect(foreign404.results[0]).toEqual({ account_id: "openai", status: "identity_mismatch" });

    token = "fresh-401";
    worker.emitOpenAiSession("fresh-401");
    meResponse = () => Response.json({});
    const emptyMe = await worker.refresh("empty-me", [openAiTarget]);
    expect(emptyMe.results[0]).toEqual({ account_id: "openai", status: "error", code: "service" });

    token = "needs-renew";
    worker.emitOpenAiSession("needs-renew");
    let meAttempts = 0;
    meResponse = () => {
      meAttempts++;
      if (meAttempts === 1) {
        token = "renewed";
        return Response.json({}, { status: 401 });
      }
      return Response.json({ active_org_id: "org-Other" });
    };
    const retried = await worker.refresh("me-401-retry", [openAiTarget]);
    expect(retried.results[0]?.status).toBe("captured");
  }, {
    tabs: () => [{ id: 7, url: openAiPage, incognito: false, token }],
  });
});

test("OpenAI retries default organization discovery after a 401 from /v1/me", async () => {
  let token = "seed";
  await withWorker("openai-me", (url, init) => {
    if (url === openAiMe) {
      const authorization = new Headers(init?.headers).get("Authorization");
      return authorization === "Bearer replacement"
        ? Response.json({ orgs: { data: [{ id: "org-Other" }, { id: organization, is_default: true }] } })
        : Response.json({}, { status: 401 });
    }
    return Response.json({ total_available: 7 });
  }, async (worker) => {
    worker.emitOpenAiSession("seed");
    await worker.refresh("seed", [openAiTarget]);
    token = "replacement";
    const captured = worker.waitFor("capture");
    worker.hint(openAiPage);
    const capture = await captured;
    expect(capture.identity).toBe(organization);
    expect(capture.responses).toHaveLength(1);
    expect(capture.responses[0]?.request_org_header).toBe(organization);
    expect(capture.observed_at_ms).toBeGreaterThan(1_000_000_000_000);
  }, {
    openAiCookie: () => "shared-cookie",
    tabs: () => [{ id: 7, url: openAiPage, incognito: false, token }],
  });
});

test("Google persists only observed document and account recipes and clears absent cached headers", async () => {
  const legacy = { [`google-billing:${account}`]: [{ url: googleGet, xGoogApiKey: apiKey }] };
  const requestBody = JSON.stringify({ name: `billingAccounts/${account}` });
  const get = { provider: "google-cloud-billing", identityHint: account, url: googleGet, method: "GET" };
  const post = { ...get, url: googlePost, method: "POST", contentType: "application/json", requestBody };
  const googleHeaders = [{ name: "X-Goog-Api-Key", value: apiKey }, { name: "X-Goog-AuthUser", value: "1" }];
  let headersExpected = true;
  await withWorker("google", (url, init) => {
    const headers = new Headers(init?.headers);
    expect(headers.get("Authorization")?.startsWith("SAPISIDHASH ")).toBe(true);
    expect(headers.get("X-Goog-Api-Key")).toBe(headersExpected ? apiKey : null);
    expect(headers.get("X-Goog-AuthUser")).toBe(headersExpected ? "1" : null);
    expect(init?.body).toBe(url === googlePost ? requestBody : null);
    return Response.json({
      remainingAmount: { currencyCode: "USD", units: 12 },
      billingAccountId: account,
      pageToken: "discard-this-marker",
    });
  }, async (worker) => {
    worker.observeGoogle(googleGet, "GET", googleHeaders);
    worker.observeGoogle(googlePost, "POST", [...googleHeaders, { name: "Content-Type", value: "application/json" }], requestBody);
    worker.hint(googlePage, [get, post], "wrong-document");
    worker.hint(googlePage, [
      { ...post, requestBody: JSON.stringify({ name: `billingAccounts/${account}`, pageSize: 45 }) },
      { ...post, url: googlePost.replace("/v1/", "/untrusted/v1/") },
    ]);
    expect((await worker.refresh("unobserved", [googleTarget])).results[0]).toEqual({
      account_id: "google", status: "error", code: "capture_unavailable",
    });
    expect(worker.local.data.size).toBe(1);

    const passive = worker.waitFor("capture");
    worker.hint(googlePage, [get, post]);
    const capture = await passive;
    expect(capture.identity).toBe(account);
    expect(capture.responses).toHaveLength(2);
    expect(capture.responses.map(({ request_billing_account_id }) => request_billing_account_id)).toEqual([account, account]);
    expect(JSON.stringify(capture)).not.toContain("discard-this-marker");
    expect(worker.local.data.get(`google-billing:${account}`)).toEqual(legacy[`google-billing:${account}`]);
    expect(JSON.stringify(worker.local.data.get("usage-v2:google-recipes"))).not.toContain(apiKey);
    expect(JSON.stringify([...worker.session.data.values()])).toContain(apiKey);

    headersExpected = false;
    worker.observeGoogle(googleGet, "GET", [], undefined, "new-document");
    worker.observeGoogle(googlePost, "POST", [{ name: "Content-Type", value: "application/json" }], requestBody, "new-document");
    worker.hint(googlePage, [get, post], "new-document");
    expect((await worker.refresh("cleared-headers", [googleTarget])).results[0]?.status).toBe("captured");
    expect(JSON.stringify([...worker.session.data.values()])).not.toContain(apiKey);
    expect(JSON.stringify([...worker.session.data.values()])).not.toContain("xGoogAuthUser");
  }, { initialLocal: legacy });
});

test("OpenAI does not coalesce new batches onto aborted or invalidated in-flight /v1/me probes", async () => {
  const firstMeStarted = gate();
  const releaseFirstMe = gate();
  const secondBatchFirstMeStarted = gate();
  const releaseSecondBatchFirstMe = gate();
  let meCall = 0;
  let token = "shared-bearer";
  let meSignals: Array<AbortSignal | null | undefined> = [];

  await withWorker("openai-me-coalesce-abort", async (url, init) => {
    if (url === openAiGrants) return Response.json({}, { status: 403 });
    if (url !== openAiMe) return Response.json({}, { status: 404 });
    meCall++;
    meSignals.push(init?.signal);
    if (meCall === 1) {
      firstMeStarted.resolve();
      await releaseFirstMe.promise;
      return Response.json({ orgs: { data: [{ id: "org-Wrong" }] } });
    }
    if (meCall === 2) {
      return Response.json({ orgs: { data: [{ id: "org-Other" }] } });
    }
    if (meCall === 3) {
      secondBatchFirstMeStarted.resolve();
      await releaseSecondBatchFirstMe.promise;
      return Response.json({ orgs: { data: [{ id: "org-Wrong" }] } });
    }
    return Response.json({ orgs: { data: [{ id: "org-Another" }] } });
  }, async (worker) => {
    worker.emitOpenAiSession(token);
    worker.native.emit({ type: "refresh", request_id: "cancel-me", targets: [openAiTarget] });
    await firstMeStarted.promise;
    worker.native.emit({ type: "cancel", request_id: "cancel-me" });
    expect(meSignals[0]?.aborted).toBe(true);

    const afterCancel = worker.refresh("after-cancel-me", [openAiTarget]);
    expect((await afterCancel).results[0]).toEqual({ account_id: "openai", status: "identity_mismatch" });
    expect(meCall).toBe(2);
    releaseFirstMe.resolve();

    token = "shared-bearer-2";
    worker.emitOpenAiSession(token);
    const staleMe = worker.refresh("invalidated-me", [openAiTarget]);
    await secondBatchFirstMeStarted.promise;
    worker.onCookieChanged.emit({ cookie: { name: "oai-did", value: "rotated", domain: "platform.openai.com", path: "/" } });
    expect(meSignals[2]?.aborted).toBe(true);

    const freshAfterInvalidate = worker.refresh("fresh-after-invalidate", [openAiTarget]);
    expect((await freshAfterInvalidate).results[0]).toEqual({ account_id: "openai", status: "identity_mismatch" });
    expect((await staleMe).results[0]).toEqual({ account_id: "openai", status: "error", code: "capture_unavailable" });
    expect(meCall).toBe(4);
    releaseSecondBatchFirstMe.resolve();
  }, {
    openAiCookies: () => [{ name: "oai-did", value: "v1" }],
    tabs: () => [{ id: 7, url: openAiPage, incognito: false, token }],
  });
});

test("Google out-of-order onCompleted does not resurrect cleared headers or revert newer authUser", async () => {
  const requestBody = JSON.stringify({ name: `billingAccounts/${account}` });
  await withWorker("google-out-of-order", () => Response.json({
    remainingAmount: { currencyCode: "USD", units: 25 },
    billingAccountId: account,
  }), async (worker) => {
    const staleWithHeaders = worker.observeGoogle(
      googlePost,
      "POST",
      [{ name: "X-Goog-Api-Key", value: apiKey }, { name: "X-Goog-AuthUser", value: "1" }, { name: "Content-Type", value: "application/json" }],
      requestBody,
      "doc-1",
      0,
    );
    const newerCleared = worker.observeGoogle(
      googlePost,
      "POST",
      [{ name: "Content-Type", value: "application/json" }],
      requestBody,
      "doc-2",
      0,
    );

    const firstCapture = worker.waitFor("capture");
    worker.onCompleted.emit({ ...newerCleared, statusCode: 200 });
    await firstCapture;

    expect(JSON.stringify(worker.local.data.get("usage-v2:google-recipes"))).toContain('"authUser":null');
    expect(JSON.stringify([...worker.session.data.values()])).not.toContain(apiKey);
    expect(JSON.stringify([...worker.session.data.values()])).not.toContain("xGoogAuthUser");

    worker.onCompleted.emit({ ...staleWithHeaders, statusCode: 200 });
    await new Promise((resolve) => setTimeout(resolve, 20));

    expect(JSON.stringify(worker.local.data.get("usage-v2:google-recipes"))).toContain('"authUser":null');
    expect(JSON.stringify(worker.local.data.get("usage-v2:google-recipes"))).not.toContain('"authUser":"1"');
    expect(JSON.stringify([...worker.session.data.values()])).not.toContain(apiKey);
    expect(JSON.stringify([...worker.session.data.values()])).not.toContain("xGoogAuthUser");

    const staleAuth1 = worker.observeGoogle(
      googleGet,
      "GET",
      [{ name: "X-Goog-Api-Key", value: apiKey }, { name: "X-Goog-AuthUser", value: "1" }],
      undefined,
      "doc-3",
      0,
    );
    const newerAuth2 = worker.observeGoogle(
      googleGet,
      "GET",
      [{ name: "X-Goog-AuthUser", value: "2" }],
      undefined,
      "doc-4",
      0,
    );

    const secondCapture = worker.waitFor("capture");
    worker.onCompleted.emit({ ...newerAuth2, statusCode: 200 });
    await secondCapture;
    worker.onCompleted.emit({ ...staleAuth1, statusCode: 200 });
    await new Promise((resolve) => setTimeout(resolve, 20));

    expect(JSON.stringify(worker.local.data.get("usage-v2:google-recipes"))).toContain('"authUser":"2"');
    expect(JSON.stringify(worker.local.data.get("usage-v2:google-recipes"))).not.toContain('"authUser":"1"');
    expect(JSON.stringify([...worker.session.data.values()])).not.toContain(apiKey);
    expect(JSON.stringify([...worker.session.data.values()])).toContain('"xGoogAuthUser":"2"');
  });
});

test("Google captures subframe onCompleted requests, retains authUser after session clear, and maps missing API key 401/403", async () => {
  const requestBody = JSON.stringify({ name: `billingAccounts/${account}` });
  let postStatus = 200;
  let currentTab: WorkerTab = { id: 42, url: googlePage, incognito: true };
  await withWorker("google-subframe", (_url, init) => {
    const headers = new Headers(init?.headers);
    if (headers.get("X-Goog-AuthUser") !== "2") return Response.json({}, { status: 403 });
    if (postStatus !== 200) return Response.json({}, { status: postStatus });
    return Response.json({
      remainingAmount: { currencyCode: "USD", units: 20 },
      billingAccountId: account,
    });
  }, async (worker) => {
    worker.observeGoogle(
      googlePost,
      "POST",
      [{ name: "X-Goog-Api-Key", value: apiKey }, { name: "X-Goog-AuthUser", value: "2" }, { name: "Content-Type", value: "application/json" }],
      requestBody,
      undefined,
      5,
      200,
    );
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(worker.local.data.get("usage-v2:google-recipes")).toBe(undefined);

    currentTab = { id: 42, url: googlePage, incognito: false };
    const passive = worker.waitFor("capture");
    worker.observeGoogle(
      googlePost,
      "POST",
      [{ name: "X-Goog-Api-Key", value: apiKey }, { name: "X-Goog-AuthUser", value: "2" }, { name: "Content-Type", value: "application/json" }],
      requestBody,
      undefined,
      5,
      200,
    );
    const capture = await passive;
    expect(capture.identity).toBe(account);
    expect(JSON.stringify(worker.local.data.get("usage-v2:google-recipes"))).toContain('"authUser":"2"');
    expect(JSON.stringify(worker.local.data.get("usage-v2:google-recipes"))).not.toContain(apiKey);

    worker.session.data.clear();
    expect((await worker.refresh("after-restart-ok", [googleTarget])).results[0]?.status).toBe("captured");

    postStatus = 403;
    expect((await worker.refresh("missing-key-403", [googleTarget])).results[0]).toEqual({
      account_id: "google", status: "error", code: "capture_unavailable",
    });

    postStatus = 401;
    expect((await worker.refresh("missing-key-401", [googleTarget])).results[0]).toEqual({
      account_id: "google", status: "error", code: "capture_unavailable",
    });
  }, { tabs: () => [currentTab] });
});

test("Google Free Trial batchGraphql resolves account from onCompleted, replays with query key, and handles missing key 401/403", async () => {
  const observedUrl = `${googleFreeTrialUrl}?key=${apiKey}&prettyPrint=false`;
  const expectedReplayUrl = `${googleFreeTrialUrl}?prettyPrint=false&key=${apiKey}`;
  const rawBody = JSON.stringify({
    querySignature: "sig-trial-1",
    operationName: "GetUserFreeTrialStatus",
    requestContext: { locale: "en" },
  });
  const graphqlResponse = [{
    results: [{
      data: {
        getUserFreeTrialStatus: {
          billingAccountFreeTrials: [{
            creditRemainingMicros: "384830000",
            creditRemainingCurrencyCode: "SGD",
            expirationTime: "2027-02-06T16:08:42.701427Z",
            endTime: null,
            state: "ACTIVE",
            trialType: "NINETY_DAY_WITH_NO_BUSINESS_EMAIL",
          }],
        },
      },
      path: [],
    }],
  }];
  let currentTab: WorkerTab = { id: 42, url: `${GOOGLE_PAGE}/billing`, incognito: false };
  let replayStatus = 200;

  await withWorker("google-freetrial-graphql", (url, init) => {
    const headers = new Headers(init?.headers);
    expect(headers.get("Authorization")?.startsWith("SAPISIDHASH ")).toBe(true);
    if (replayStatus !== 200) {
      expect(url).toBe(`${googleFreeTrialUrl}?prettyPrint=false`);
      expect(headers.get("X-Goog-Api-Key")).toBeNull();
      return Response.json({}, { status: replayStatus });
    }
    expect(url).toBe(expectedReplayUrl);
    expect(headers.get("X-Goog-Api-Key")).toBe(apiKey);
    expect(headers.get("X-Goog-AuthUser")).toBe("2");
    expect(headers.get("Content-Type")).toBe("text/plain");
    return Response.json(graphqlResponse);
  }, async (worker) => {
    worker.observeGoogle(
      observedUrl,
      "POST",
      [{ name: "X-Goog-AuthUser", value: "2" }, { name: "Content-Type", value: "text/plain;charset=utf-8" }],
      rawBody,
      "doc-no-account",
      0,
      200,
    );
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(worker.local.data.get("usage-v2:google-recipes")).toBe(undefined);

    currentTab = { id: 42, url: `${googlePage}/credits?authuser=2`, incognito: false };
    const passive = worker.waitFor("capture");
    worker.observeGoogle(
      observedUrl,
      "POST",
      [{ name: "X-Goog-AuthUser", value: "2" }, { name: "Content-Type", value: "text/plain;charset=utf-8" }],
      rawBody,
      "doc-trial",
      0,
      200,
    );
    const capture = await passive;
    expect(capture.identity).toBe(account);
    expect(capture.responses).toHaveLength(1);
    const projectedBody = capture.responses[0]?.body;
    expect(projectedBody ? JSON.parse(projectedBody) : null).toEqual({
      billingAccountIds: [],
      remainingAmount: { currencyCode: "SGD", units: 384, nanos: 830_000_000 },
      expires_at: 1801930122,
      trial_active: true,
      label: "Welcome credit",
    });

    const localRecipes = worker.local.data.get("usage-v2:google-recipes");
    expect(JSON.stringify(localRecipes)).not.toContain(apiKey);
    expect(JSON.stringify(localRecipes)).toContain(`${googleFreeTrialUrl}?prettyPrint=false`);
    expect(JSON.stringify(worker.session.data.get("usage-v2:google-headers"))).toContain(apiKey);

    worker.hint(`${googlePage}/credits`, [{
      provider: "google-cloud-billing",
      identityHint: account,
      url: observedUrl,
      method: "POST",
      contentType: "text/plain;charset=utf-8",
      requestBody: rawBody,
      authUser: "2",
    }], "doc-trial");
    await new Promise((resolve) => setTimeout(resolve, 20));
    const storedRecipes = asRecord(worker.local.data.get("usage-v2:google-recipes"));
    expect(Array.isArray(storedRecipes?.[account]) ? storedRecipes[account] : []).toHaveLength(1);

    expect((await worker.refresh("trial-refresh-ok", [googleTarget])).results[0]?.status).toBe("captured");

    worker.session.data.clear();
    replayStatus = 403;
    expect((await worker.refresh("trial-missing-key-403", [googleTarget])).results[0]).toEqual({
      account_id: "google", status: "error", code: "capture_unavailable",
    });

    replayStatus = 401;
    expect((await worker.refresh("trial-missing-key-401", [googleTarget])).results[0]).toEqual({
      account_id: "google", status: "error", code: "capture_unavailable",
    });
  }, { tabs: () => [currentTab] });
});

test("Google Free Trial batchGraphql out-of-order onCompleted does not resurrect cleared apiKey or authUser", async () => {
  const body = JSON.stringify({
    operationName: "GetUserFreeTrialStatus",
    querySignature: "sig-ooo",
    requestContext: {},
  });
  await withWorker("google-freetrial-ooo", () => Response.json([{
    results: [{
      data: {
        getUserFreeTrialStatus: {
          billingAccountFreeTrials: [{
            creditRemainingMicros: "1000000",
            creditRemainingCurrencyCode: "USD",
            state: "ACTIVE",
          }],
        },
      },
    }],
  }]), async (worker) => {
    const stale = worker.observeGoogle(
      `${googleFreeTrialUrl}?key=${apiKey}`,
      "POST",
      [{ name: "X-Goog-AuthUser", value: "1" }, { name: "Content-Type", value: "application/json" }],
      body,
      "doc-ooo-1",
      0,
    );
    const newer = worker.observeGoogle(
      googleFreeTrialUrl,
      "POST",
      [{ name: "Content-Type", value: "application/json" }],
      body,
      "doc-ooo-2",
      0,
    );
    const first = worker.waitFor("capture");
    worker.onCompleted.emit({ ...newer, statusCode: 200 });
    await first;
    worker.onCompleted.emit({ ...stale, statusCode: 200 });
    await new Promise((resolve) => setTimeout(resolve, 20));

    expect(JSON.stringify(worker.local.data.get("usage-v2:google-recipes"))).toContain('"authUser":null');
    expect(JSON.stringify(worker.local.data.get("usage-v2:google-recipes"))).not.toContain('"authUser":"1"');
    expect(JSON.stringify([...worker.session.data.values()])).not.toContain(apiKey);
    expect(JSON.stringify([...worker.session.data.values()])).not.toContain("xGoogAuthUser");
  });
});

test("Google Free Trial batchGraphql rejects hints without verified tab account and ignores mismatched authUser hints", async () => {
  const body = JSON.stringify({
    operationName: "GetUserFreeTrialStatus",
    querySignature: "sig-reg",
    requestContext: {},
  });
  const trialResponse = [{
    results: [{
      data: {
        getUserFreeTrialStatus: {
          billingAccountFreeTrials: [{
            creditRemainingMicros: "150000000",
            creditRemainingCurrencyCode: "USD",
            state: "ACTIVE",
          }],
        },
      },
    }],
  }];
  let currentTab: WorkerTab = { id: 42, url: `${GOOGLE_PAGE}/billing`, incognito: false };

  await withWorker("google-freetrial-security-regressions", () => Response.json(trialResponse), async (worker) => {
    worker.observeGoogle(
      `${googleFreeTrialUrl}?key=${apiKey}`,
      "POST",
      [{ name: "X-Goog-AuthUser", value: "2" }, { name: "Content-Type", value: "application/json" }],
      body,
      "doc-subframe",
      5,
    );
    worker.hint(
      `${googlePage}/credits`,
      [{
        provider: "google-cloud-billing",
        identityHint: account,
        url: `${googleFreeTrialUrl}?key=${apiKey}`,
        method: "POST",
        contentType: "application/json",
        requestBody: body,
        authUser: "2",
      }],
      "doc-subframe",
      5,
      `${GOOGLE_PAGE}/billing`,
    );
    worker.hint(
      `${googlePage}/credits`,
      [{
        provider: "google-cloud-billing",
        identityHint: account,
        url: `${googleFreeTrialUrl}?key=${apiKey}`,
        method: "POST",
        contentType: "application/json",
        requestBody: body,
        authUser: "2",
      }],
      "doc-subframe",
      0,
      `${GOOGLE_PAGE}/billing`,
    );
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(worker.local.data.get("usage-v2:google-recipes")).toBe(undefined);
    expect(worker.session.data.get("usage-v2:google-headers")).toBe(undefined);

    currentTab = { id: 42, url: `${googlePage}/credits?authuser=1`, incognito: false };
    const req1 = worker.observeGoogle(
      `${googleFreeTrialUrl}?key=${apiKey}`,
      "POST",
      [{ name: "X-Goog-AuthUser", value: "1" }, { name: "Content-Type", value: "application/json" }],
      body,
      "doc-first",
      0,
    );
    const req2 = worker.observeGoogle(
      googleFreeTrialUrl,
      "POST",
      [{ name: "Content-Type", value: "application/json" }],
      body,
      "doc-second",
      0,
    );
    worker.hint(
      `${googlePage}/credits`,
      [{
        provider: "google-cloud-billing",
        identityHint: account,
        url: googleFreeTrialUrl,
        method: "POST",
        contentType: "application/json",
        requestBody: body,
        authUser: "9",
      }],
      "doc-second",
      0,
      `${googlePage}/credits`,
    );
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(worker.local.data.get("usage-v2:google-recipes")).toBe(undefined);

    worker.onErrorOccurred.emit(req2);
    const passive = worker.waitFor("capture");
    worker.onCompleted.emit({ ...req1, statusCode: 200 });
    const capture = await passive;
    expect(capture.identity).toBe(account);
    expect(JSON.stringify(worker.local.data.get("usage-v2:google-recipes"))).toContain('"authUser":"1"');
    expect(JSON.stringify(worker.session.data.get("usage-v2:google-headers"))).toContain(apiKey);
    expect(JSON.stringify(worker.session.data.get("usage-v2:google-headers"))).toContain('"xGoogAuthUser":"1"');

    const otherAccount = "999999-BBBBBB-111111";
    const switchedReq = worker.observeGoogle(
      `${googleFreeTrialUrl}?key=${apiKey}`,
      "POST",
      [{ name: "X-Goog-AuthUser", value: "2" }, { name: "Content-Type", value: "application/json" }],
      body,
      "doc-switch",
      0,
    );
    await new Promise((resolve) => setTimeout(resolve, 0));
    currentTab = { id: 42, url: `${GOOGLE_PAGE}/billing/${otherAccount}?authuser=2`, incognito: false };
    worker.onCompleted.emit({ ...switchedReq, statusCode: 200 });
    worker.hint(
      `${GOOGLE_PAGE}/billing/${otherAccount}`,
      [{
        provider: "google-cloud-billing",
        identityHint: otherAccount,
        url: `${googleFreeTrialUrl}?key=${apiKey}`,
        method: "POST",
        contentType: "application/json",
        requestBody: body,
        authUser: "2",
      }],
      "doc-switch",
      0,
      `${GOOGLE_PAGE}/billing/${otherAccount}`,
    );
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect((worker.local.data.get("usage-v2:google-recipes") as Record<string, unknown> | undefined)?.[otherAccount]).toBe(undefined);
    expect((worker.session.data.get("usage-v2:google-headers") as Record<string, unknown> | undefined)?.[otherAccount]).toBe(undefined);
  }, { tabs: () => [currentTab] });
});

test("manual targets take the next available slot and canceled work cannot publish", async () => {
  const blocked = gate();
  const saturated = gate();
  const admit = gate();
  let fetching = 0;
  await withWorker("priority", async (url, init) => {
    if (url !== openAiGrants) return Response.json({});
    const org = new Headers(init?.headers).get("OpenAI-Organization");
    if (org === "org-Slot0") {
      if (++fetching === 4) saturated.resolve();
      await admit.promise;
    } else if (org?.startsWith("org-Slot")) {
      if (++fetching === 4) saturated.resolve();
      await blocked.promise;
    }
    return Response.json({ total_available: 2 });
  }, async (worker) => {
    worker.emitOpenAiSession("test-fixture");
    const targets = Array.from({ length: 4 }, (_, index) => ({
      ...openAiTarget, account_id: `slot${index}`, identity: `org-Slot${index}`,
    }));
    worker.native.emit({ type: "refresh", request_id: "saturate", targets });
    await saturated.promise;
    worker.hint(openAiPage + "?organization=org-Passive");
    await new Promise((resolve) => setTimeout(resolve, 0));
    const priority = worker.refresh("priority", [{ ...openAiTarget, identity: "org-Manual" }]);
    const passive = worker.waitFor("capture", null);
    const slotCapture = worker.waitFor("capture", "saturate");
    admit.resolve();
    await slotCapture;
    const next = await worker.waitFor("capture");
    try {
      expect(next.identity).toBe("org-Manual");
      expect((await priority).results[0]?.status).toBe("captured");
    } finally {
      worker.native.emit({ type: "cancel", request_id: "saturate" });
      blocked.resolve();
    }
    expect((await worker.refresh("after-cancel", [openAiTarget])).results[0]?.status).toBe("captured");
    await passive;
    expect(worker.messages.filter((message) => message.type === "capture" && message.request_id === "saturate")).toHaveLength(1);
    expect(worker.messages.filter((message) => message.type === "refresh_done" && message.request_id === "saturate")).toHaveLength(0);
  }, {
    openAiCookie: () => "queue-cookie",
    tabs: () => [{ id: 7, url: openAiPage, incognito: false, token: "test-fixture" }],
  });
});
