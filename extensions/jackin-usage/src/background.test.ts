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
  hangSendMessage?: boolean;
  hangExecuteScript?: boolean;
  executeToken?: string | null;
}

interface WorkerOptions {
  openAiCookie?: () => string | null;
  openAiCookies?: () => chrome.cookies.Cookie[];
  tabs?: () => WorkerTab[];
  reloadTab?: (tabId: number) => void | Promise<void>;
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
        if (found.hangSendMessage) return await new Promise(() => {});
        const record = asRecord(message);
        if (record?.source === OPENAI_SESSION_QUERY_SOURCE) {
          return { source: OPENAI_SESSION_SOURCE, accessToken: found.token ?? null };
        }
        return undefined;
      },
      ...(options?.reloadTab
        ? {
            reload: async (tabId: number) => {
              await options.reloadTab?.(tabId);
            },
          }
        : {}),
    },
    scripting: {
      executeScript: async <Args extends unknown[], Result>(injection: chrome.scripting.ScriptInjection<Args, Result>) => {
        const found = currentTabs().find((tab) => tab.id === injection.target.tabId);
        if (!found) throw new Error("No tab");
        if (found.hangExecuteScript) return await new Promise<Array<chrome.scripting.InjectionResult<Result>>>(() => {});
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

async function withVirtualClock(
  run: (clock: {
    now: () => number;
    delay: (ms: number) => Promise<void>;
    advance: (ms: number) => Promise<void>;
  }) => Promise<void>,
): Promise<void> {
  const originalSetTimeout = globalThis.setTimeout;
  const originalClearTimeout = globalThis.clearTimeout;
  const originalPerfNow = performance.now.bind(performance);
  const originalAbortTimeout = AbortSignal.timeout;

  let currentNow = 1000;
  let nextTimerId = 1;
  const timers = new Map<number, { dueAt: number; callback: () => void }>();

  const scheduleTimer = (callback: (...args: unknown[]) => void, delay = 0, ...args: unknown[]): number => {
    const id = nextTimerId++;
    const normalized = Number.isFinite(delay) ? Math.max(0, delay) : 0;
    timers.set(id, { dueAt: currentNow + normalized, callback: () => callback(...args) });
    return id;
  };
  const cancelTimer = (id: unknown): void => {
    if (typeof id === "number") timers.delete(id);
  };

  Reflect.set(globalThis, "setTimeout", scheduleTimer);
  Reflect.set(globalThis, "clearTimeout", cancelTimer);
  Reflect.set(performance, "now", () => currentNow);
  Reflect.set(AbortSignal, "timeout", (ms: number) => {
    const controller = new AbortController();
    scheduleTimer(() => controller.abort(new DOMException("The operation timed out.", "TimeoutError")), ms);
    return controller.signal;
  });

  async function flush(): Promise<void> {
    for (let i = 0; i < 4; i++) {
      await new Promise<void>((resolve) => originalSetTimeout(resolve, 0));
    }
  }

  async function advance(ms: number): Promise<void> {
    const targetNow = currentNow + Math.max(0, ms);
    await flush();
    for (;;) {
      let nextId: number | undefined;
      let nextTimer: { dueAt: number; callback: () => void } | undefined;
      for (const [id, entry] of timers) {
        if (entry.dueAt <= targetNow && (!nextTimer || entry.dueAt < nextTimer.dueAt)) {
          nextId = id;
          nextTimer = entry;
        }
      }
      if (nextId === undefined || !nextTimer) break;
      timers.delete(nextId);
      currentNow = nextTimer.dueAt;
      nextTimer.callback();
      await flush();
    }
    currentNow = targetNow;
    await flush();
  }

  function delay(ms: number): Promise<void> {
    return new Promise((resolve) => {
      scheduleTimer(() => resolve(), ms);
    });
  }

  try {
    await run({ now: () => currentNow, delay, advance });
  } finally {
    timers.clear();
    Reflect.set(globalThis, "setTimeout", originalSetTimeout);
    Reflect.set(globalThis, "clearTimeout", originalClearTimeout);
    Reflect.set(performance, "now", originalPerfNow);
    Reflect.set(AbortSignal, "timeout", originalAbortTimeout);
  }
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
      account_id: "google", status: "not_signed_in",
    });

    postStatus = 401;
    expect((await worker.refresh("missing-key-401", [googleTarget])).results[0]).toEqual({
      account_id: "google", status: "not_signed_in",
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
      account_id: "google", status: "not_signed_in",
    });

    replayStatus = 401;
    expect((await worker.refresh("trial-missing-key-401", [googleTarget])).results[0]).toEqual({
      account_id: "google", status: "not_signed_in",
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

test("OpenAI recovers from 401 by reloading an open billing tab and coalesces concurrent targets", async () => {
  let token = "expired-token";
  let reloadCount = 0;
  let reloadHandler: ((tabId: number) => void | Promise<void>) | undefined;
  const targets = [
    { account_id: "openai-1", provider: "openai-platform", identity: "org-One" },
    { account_id: "openai-2", provider: "openai-platform", identity: "org-Two" },
    { account_id: "openai-3", provider: "openai-platform", identity: "org-Three" },
  ];

  await withWorker("openai-reload-coalesce", (url, init) => {
    if (url !== openAiGrants) return Response.json({}, { status: 404 });
    const authorization = new Headers(init?.headers).get("Authorization");
    const org = new Headers(init?.headers).get("OpenAI-Organization");
    if (authorization === "Bearer fresh-token" || authorization === "Bearer webrequest-fresh") {
      return Response.json({ total_available: org === "org-One" ? 10 : org === "org-Two" ? 20 : 30 });
    }
    return Response.json({}, { status: 401 });
  }, async (worker) => {
    const firstReloadStarted = gate();
    const releaseFirstReload = gate();
    reloadHandler = async (tabId) => {
      reloadCount++;
      expect(tabId).toBe(7);
      if (reloadCount > 1) throw new Error("unexpected duplicate reload");
      firstReloadStarted.resolve();
      worker.emitOpenAiSession("expired-token", { id: 7, url: openAiPage, incognito: false });
      await releaseFirstReload.promise;
      token = "fresh-token";
      worker.emitOpenAiSession("fresh-token", { id: 7, url: openAiPage, incognito: false });
    };

    const batch = worker.refresh("coalesced-reload", targets);
    await firstReloadStarted.promise;
    releaseFirstReload.resolve();
    const done = await batch;
    expect(done.results).toEqual([
      { account_id: "openai-1", status: "captured" },
      { account_id: "openai-2", status: "captured" },
      { account_id: "openai-3", status: "captured" },
    ]);
    expect(reloadCount).toBe(1);
    expect(JSON.stringify([...worker.session.data.values()])).toContain("Bearer fresh-token");
  }, {
    openAiCookie: () => "reload-cookie",
    tabs: () => [{ id: 7, url: openAiPage, incognito: false, token }],
    reloadTab: (tabId) => reloadHandler?.(tabId),
  });

  let webToken = "expired-web";
  let webReloadHandler: ((tabId: number) => void | Promise<void>) | undefined;
  await withWorker("openai-reload-webrequest-and-cancel", (url, init) => {
    if (url !== openAiGrants) return Response.json({}, { status: 404 });
    const authorization = new Headers(init?.headers).get("Authorization");
    return authorization === "Bearer webrequest-fresh"
      ? Response.json({ total_available: 42 })
      : Response.json({}, { status: 401 });
  }, async (worker) => {
    const reloadStarted = gate();
    const releaseReload = gate();
    webReloadHandler = async (tabId) => {
      reloadStarted.resolve();
      await releaseReload.promise;
      webToken = "webrequest-fresh";
      worker.observeOpenAiApi(openAiUsage, [{ name: "Authorization", value: "Bearer webrequest-fresh" }], tabId);
    };

    worker.native.emit({ type: "refresh", request_id: "cancel-me", targets: [targets[0]] });
    const keepBatch = worker.refresh("keep-me", [targets[1]]);
    await reloadStarted.promise;
    worker.native.emit({ type: "cancel", request_id: "cancel-me" });
    releaseReload.resolve();
    expect((await keepBatch).results[0]).toEqual({ account_id: "openai-2", status: "captured" });
    expect(worker.messages.filter((message) => message.type === "refresh_done" && message.request_id === "cancel-me")).toHaveLength(0);
  }, {
    openAiCookie: () => "reload-web-cookie",
    tabs: () => [{ id: 7, url: openAiPage, incognito: false, token: webToken }],
    reloadTab: (tabId) => webReloadHandler?.(tabId),
  });
});

test("OpenAI does not reload non-billing or incognito tabs on 401", async () => {
  let token = "expired-token";
  let reloadHandler: ((tabId: number) => void | Promise<void>) | undefined;

  await withWorker("openai-no-nonbilling-reload", (url, init) => {
    if (url !== openAiGrants) return Response.json({}, { status: 404 });
    const authorization = new Headers(init?.headers).get("Authorization");
    return authorization === "Bearer fresh-token"
      ? Response.json({ total_available: 15 })
      : Response.json({}, { status: 401 });
  }, async (worker) => {
    reloadHandler = (tabId) => {
      token = "fresh-token";
      worker.emitOpenAiSession("fresh-token", { id: tabId, url: openAiPage, incognito: false });
    };
    const done = await worker.refresh("non-billing-tabs", [openAiTarget]);
    expect(done.results[0]).toEqual({ account_id: "openai", status: "not_signed_in" });
  }, {
    openAiCookie: () => "nonbilling-cookie",
    tabs: () => [
      { id: 10, url: `${OPENAI_PAGE}/playground`, incognito: false, token },
      { id: 11, url: `${OPENAI_PAGE}/docs/overview`, incognito: false, token },
      { id: 12, url: `${OPENAI_PAGE}/api-keys`, incognito: false, token },
      { id: 13, url: `${OPENAI_PAGE}/`, incognito: false, token },
      { id: 14, url: openAiPage, incognito: true, token },
    ],
    reloadTab: (tabId) => reloadHandler?.(tabId),
  });
});

test("OpenAI enforces reload cooldown when billing tab reload yields no fresh bearer", async () => {
  await withVirtualClock(async (clock) => {
    let token = "expired-1";
    let reloadPhase: "noop" | "would-succeed" = "noop";
    let reloadHandler: ((tabId: number) => void | Promise<void>) | undefined;

    await withWorker("openai-reload-cooldown-timeout", (url, init) => {
      if (url !== openAiGrants) return Response.json({}, { status: 404 });
      const authorization = new Headers(init?.headers).get("Authorization");
      if (authorization === "Bearer fresh-from-reload" || authorization === "Bearer fresh-external") {
        return Response.json({ total_available: 33 });
      }
      return Response.json({}, { status: 401 });
    }, async (worker) => {
      reloadHandler = (tabId) => {
        if (reloadPhase === "would-succeed") {
          token = "fresh-from-reload";
          worker.emitOpenAiSession("fresh-from-reload", { id: tabId, url: openAiPage, incognito: false });
        }
      };

      const firstPending = worker.refresh("cooldown-first", [openAiTarget]);
      await clock.advance(6000);
      expect((await firstPending).results[0]).toEqual({ account_id: "openai", status: "not_signed_in" });

      token = "expired-2";
      reloadPhase = "would-succeed";
      const suppressed = await worker.refresh("cooldown-suppressed", [openAiTarget]);
      expect(suppressed.results[0]).toEqual({ account_id: "openai", status: "not_signed_in" });

      token = "fresh-external";
      worker.emitOpenAiSession("fresh-external");
      const external = await worker.refresh("external-session", [openAiTarget]);
      expect(external.results[0]).toEqual({ account_id: "openai", status: "captured" });

      token = "expired-3";
      await clock.advance(60_000);
      const afterCooldown = await worker.refresh("cooldown-expired", [openAiTarget]);
      expect(afterCooldown.results[0]).toEqual({ account_id: "openai", status: "captured" });
    }, {
      openAiCookie: () => "cooldown-cookie",
      tabs: () => [{ id: 7, url: openAiPage, incognito: false, token }],
      reloadTab: (tabId) => reloadHandler?.(tabId),
    });

    let execToken = "expired-exec";
    let execReloadHandler: ((tabId: number) => void | Promise<void>) | undefined;
    await withWorker("openai-reload-execute-fallback", (url, init) => {
      if (url !== openAiGrants) return Response.json({}, { status: 404 });
      const authorization = new Headers(init?.headers).get("Authorization");
      return authorization === "Bearer fresh-exec"
        ? Response.json({ total_available: 21 })
        : Response.json({}, { status: 401 });
    }, async (worker) => {
      execReloadHandler = () => {
        execToken = "fresh-exec";
      };
      const recoveredPending = worker.refresh("exec-fallback", [openAiTarget]);
      await clock.advance(6000);
      expect((await recoveredPending).results[0]).toEqual({ account_id: "openai", status: "captured" });
    }, {
      openAiCookie: () => "exec-fallback-cookie",
      tabs: () => [{ id: 7, url: openAiPage, incognito: false, sendMessageFails: true, executeToken: execToken }],
      reloadTab: (tabId) => execReloadHandler?.(tabId),
    });
  });

  let throwToken = "expired-throw-1";
  let throwAttempt = 0;
  let throwReloadHandler: ((tabId: number) => void | Promise<void>) | undefined;
  await withWorker("openai-reload-cooldown-throw", (url, init) => {
    if (url !== openAiGrants) return Response.json({}, { status: 404 });
    const authorization = new Headers(init?.headers).get("Authorization");
    return authorization === "Bearer fresh-after-throw"
      ? Response.json({ total_available: 17 })
      : Response.json({}, { status: 401 });
  }, async (worker) => {
    throwReloadHandler = (tabId) => {
      throwAttempt++;
      if (throwAttempt === 1) throw new Error("tab crashed");
      throwToken = "fresh-after-throw";
      worker.emitOpenAiSession("fresh-after-throw", { id: tabId, url: openAiPage, incognito: false });
    };

    expect((await worker.refresh("throw-first", [openAiTarget])).results[0]).toEqual({
      account_id: "openai", status: "not_signed_in",
    });
    throwToken = "expired-throw-2";
    expect((await worker.refresh("throw-suppressed", [openAiTarget])).results[0]).toEqual({
      account_id: "openai", status: "not_signed_in",
    });
  }, {
    openAiCookie: () => "cooldown-throw-cookie",
    tabs: () => [{ id: 7, url: openAiPage, incognito: false, token: throwToken }],
    reloadTab: (tabId) => throwReloadHandler?.(tabId),
  });
});

test("OpenAI recovers fast and slow concurrent targets when document_start re-emits expired token", async () => {
  let token = "expired-token";
  let reloadCount = 0;
  let reloadHandler: ((tabId: number) => void | Promise<void>) | undefined;
  const slowUnauthorizedGate = gate();
  const fastTarget = { account_id: "fast", provider: "openai-platform", identity: "org-Fast" };
  const slowTarget = { account_id: "slow", provider: "openai-platform", identity: "org-Slow" };

  await withWorker("openai-fast-slow-concurrent", async (url, init) => {
    if (url !== openAiGrants) return Response.json({}, { status: 404 });
    const authorization = new Headers(init?.headers).get("Authorization");
    const org = new Headers(init?.headers).get("OpenAI-Organization");
    if (authorization === "Bearer fresh-token") {
      return Response.json({ total_available: org === "org-Fast" ? 12 : 24 });
    }
    if (org === "org-Slow") await slowUnauthorizedGate.promise;
    return Response.json({}, { status: 401 });
  }, async (worker) => {
    reloadHandler = (tabId) => {
      reloadCount++;
      worker.emitOpenAiSession("expired-token", { id: tabId, url: openAiPage, incognito: false });
      token = "fresh-token";
      worker.emitOpenAiSession("fresh-token", { id: tabId, url: openAiPage, incognito: false });
      slowUnauthorizedGate.resolve();
    };

    const batch = await worker.refresh("fast-slow", [fastTarget, slowTarget]);
    expect(batch.results).toEqual([
      { account_id: "fast", status: "captured" },
      { account_id: "slow", status: "captured" },
    ]);
    expect(reloadCount).toBe(1);
  }, {
    openAiCookie: () => "fast-slow-cookie",
    tabs: () => [{ id: 7, url: openAiPage, incognito: false, token }],
    reloadTab: (tabId) => reloadHandler?.(tabId),
  });
});

test("OpenAI resets reload cooldown after cookie invalidation and mid-reload full cancellation", async () => {
  let cookies: chrome.cookies.Cookie[] = [{ name: "oai-did", value: "v1" }];
  let cookieToken = "expired-cookie";
  let cookieReloadCount = 0;
  let cookieReloadHandler: ((tabId: number) => void | Promise<void>) | undefined;

  await withWorker("openai-reload-cookie-reset", (url, init) => {
    if (url !== openAiGrants) return Response.json({}, { status: 404 });
    const authorization = new Headers(init?.headers).get("Authorization");
    return authorization === "Bearer fresh-after-cookie"
      ? Response.json({ total_available: 29 })
      : Response.json({}, { status: 401 });
  }, async (worker) => {
    const reloadStarted = gate();
    const releaseReload = gate();
    cookieReloadHandler = async (tabId) => {
      cookieReloadCount++;
      if (cookieReloadCount === 1) {
        reloadStarted.resolve();
        await releaseReload.promise;
        return;
      }
      cookieToken = "fresh-after-cookie";
      worker.emitOpenAiSession("fresh-after-cookie", { id: tabId, url: openAiPage, incognito: false });
    };

    const pending = worker.refresh("cookie-abort", [openAiTarget]);
    await reloadStarted.promise;
    cookies = [{ name: "oai-did", value: "v2" }];
    cookieToken = "expired-after-cookie";
    worker.onCookieChanged.emit({ cookie: { name: "oai-did", value: "v2", domain: "platform.openai.com", path: "/" } });
    expect((await pending).results[0]).toEqual({ account_id: "openai", status: "error", code: "capture_unavailable" });
    releaseReload.resolve();

    const recovered = await worker.refresh("after-cookie-reload", [openAiTarget]);
    expect(recovered.results[0]).toEqual({ account_id: "openai", status: "captured" });
    expect(cookieReloadCount).toBe(2);
  }, {
    openAiCookies: () => cookies,
    tabs: () => [{ id: 7, url: openAiPage, incognito: false, token: cookieToken }],
    reloadTab: (tabId) => cookieReloadHandler?.(tabId),
  });

  let cancelToken = "expired-cancel";
  let cancelReloadCount = 0;
  let cancelReloadHandler: ((tabId: number) => void | Promise<void>) | undefined;
  await withWorker("openai-reload-full-cancel-reset", (url, init) => {
    if (url !== openAiGrants) return Response.json({}, { status: 404 });
    const authorization = new Headers(init?.headers).get("Authorization");
    return authorization === "Bearer fresh-after-cancel"
      ? Response.json({ total_available: 31 })
      : Response.json({}, { status: 401 });
  }, async (worker) => {
    const firstStarted = gate();
    const releaseFirst = gate();
    cancelReloadHandler = async (tabId) => {
      cancelReloadCount++;
      if (cancelReloadCount === 1) {
        firstStarted.resolve();
        await releaseFirst.promise;
        return;
      }
      cancelToken = "fresh-after-cancel";
      worker.emitOpenAiSession("fresh-after-cancel", { id: tabId, url: openAiPage, incognito: false });
    };

    worker.native.emit({ type: "refresh", request_id: "abort-all", targets: [openAiTarget] });
    await firstStarted.promise;
    worker.native.emit({ type: "cancel", request_id: "abort-all" });
    releaseFirst.resolve();

    const retry = await worker.refresh("immediate-after-cancel", [openAiTarget]);
    expect(retry.results[0]).toEqual({ account_id: "openai", status: "captured" });
    expect(cancelReloadCount).toBe(2);
  }, {
    openAiCookie: () => "cancel-reset-cookie",
    tabs: () => [{ id: 7, url: openAiPage, incognito: false, token: cancelToken }],
    reloadTab: (tabId) => cancelReloadHandler?.(tabId),
  });
});

test("OpenAI budgets tab queries and reload wait inside REFRESH_TIMEOUT_MS", async () => {
  await withVirtualClock(async (clock) => {
    let delayedToken = "expired-delayed";
    let delayedReloadHandler: ((tabId: number) => void | Promise<void>) | undefined;
    await withWorker("openai-reload-budget-delayed-fetch", async (url, init) => {
      if (url !== openAiGrants) return Response.json({}, { status: 404 });
      const authorization = new Headers(init?.headers).get("Authorization");
      if (authorization === "Bearer fresh-delayed") {
        await clock.delay(1500);
        expect(init?.signal?.aborted).toBe(false);
        return Response.json({ total_available: 44 });
      }
      await clock.delay(2000);
      expect(init?.signal?.aborted).toBe(false);
      return Response.json({}, { status: 401 });
    }, async (worker) => {
      delayedReloadHandler = async (tabId) => {
        await clock.delay(2500);
        delayedToken = "fresh-delayed";
        worker.emitOpenAiSession("fresh-delayed", { id: tabId, url: openAiPage, incognito: false });
      };

      const start = clock.now();
      const pending = worker.refresh("delayed-success", [openAiTarget]);
      await clock.advance(6000);
      expect((await pending).results[0]).toEqual({ account_id: "openai", status: "captured" });
      expect(clock.now() - start).toBe(6000);
    }, {
      openAiCookie: () => "delayed-cookie",
      tabs: () => [{ id: 7, url: openAiPage, incognito: false, token: delayedToken }],
      reloadTab: (tabId) => delayedReloadHandler?.(tabId),
    });

    let tightReloadCalled = false;
    let tightReloadHandler: ((tabId: number) => void | Promise<void>) | undefined;
    await withWorker("openai-reload-budget-exhausted", async (url) => {
      if (url !== openAiGrants) return Response.json({}, { status: 404 });
      await clock.delay(5700);
      return Response.json({}, { status: 401 });
    }, async (worker) => {
      tightReloadHandler = (tabId) => {
        tightReloadCalled = true;
        worker.emitOpenAiSession("never-used", { id: tabId, url: openAiPage, incognito: false });
      };
      worker.emitOpenAiSession("expired-tight");
      await clock.advance(0);
      const start = clock.now();
      const pending = worker.refresh("budget-exhausted", [openAiTarget]);
      await clock.advance(10_200);
      expect((await pending).results[0]).toEqual({ account_id: "openai", status: "not_signed_in" });
      expect(tightReloadCalled).toBe(false);
      expect(clock.now() - start).toBe(10_200);
    }, {
      openAiCookie: () => "budget-exhausted-cookie",
      tabs: () => [
        { id: 5, url: `${OPENAI_PAGE}/playground`, incognito: false, active: true, hangSendMessage: true, hangExecuteScript: true },
        { id: 6, url: `${OPENAI_PAGE}/docs`, incognito: false, sendMessageFails: true, hangExecuteScript: true },
        { id: 7, url: openAiPage, incognito: false, token: "expired-tight" },
      ],
      reloadTab: (tabId) => tightReloadHandler?.(tabId),
    });

    let partialReloadCount = 0;
    let partialReloadHandler: ((tabId: number) => void | Promise<void>) | undefined;
    await withWorker("openai-reload-partial-budget", async (url) => {
      if (url !== openAiGrants) return Response.json({}, { status: 404 });
      await clock.delay(5000);
      return Response.json({}, { status: 401 });
    }, async (worker) => {
      partialReloadHandler = () => {
        partialReloadCount++;
      };
      worker.emitOpenAiSession("expired-partial");
      await clock.advance(0);
      const pending = worker.refresh("partial-budget", [openAiTarget]);
      await clock.advance(10_500);
      expect((await pending).results[0]).toEqual({ account_id: "openai", status: "not_signed_in" });
      expect(partialReloadCount).toBe(1);
    }, {
      openAiCookie: () => "partial-budget-cookie",
      tabs: () => [
        { id: 6, url: `${OPENAI_PAGE}/playground`, incognito: false, active: true, hangSendMessage: true, hangExecuteScript: true },
        { id: 7, url: openAiPage, incognito: false, token: "expired-partial" },
      ],
      reloadTab: (tabId) => partialReloadHandler?.(tabId),
    });

    await withWorker("openai-hung-tab-query-timeout", (url, init) => {
      if (url !== openAiGrants) return Response.json({}, { status: 404 });
      const authorization = new Headers(init?.headers).get("Authorization");
      return authorization === "Bearer fallback-tab-token"
        ? Response.json({ total_available: 55 })
        : Response.json({}, { status: 401 });
    }, async (worker) => {
      const pending = worker.refresh("hung-tab-recovery", [openAiTarget]);
      await clock.advance(3000);
      expect((await pending).results[0]).toEqual({ account_id: "openai", status: "captured" });
    }, {
      openAiCookie: () => "hung-tab-cookie",
      tabs: () => [
        { id: 7, url: openAiPage, incognito: false, active: true, hangSendMessage: true, hangExecuteScript: true },
        { id: 8, url: openAiPage, incognito: false, token: "fallback-tab-token" },
      ],
    });

    let slowToken = "expired-slow-15s";
    let slowReloadHandler: ((tabId: number) => void | Promise<void>) | undefined;
    await withWorker("openai-reload-past-8s-within-15s", async (url, init) => {
      if (url !== openAiGrants) return Response.json({}, { status: 404 });
      const authorization = new Headers(init?.headers).get("Authorization");
      if (authorization === "Bearer fresh-slow-15s") {
        await clock.delay(3000);
        expect(init?.signal?.aborted).toBe(false);
        return Response.json({ total_available: 66 });
      }
      await clock.delay(4500);
      expect(init?.signal?.aborted).toBe(false);
      return Response.json({}, { status: 401 });
    }, async (worker) => {
      slowReloadHandler = async (tabId) => {
        await clock.delay(3500);
        slowToken = "fresh-slow-15s";
        worker.emitOpenAiSession("fresh-slow-15s", { id: tabId, url: openAiPage, incognito: false });
      };

      const start = clock.now();
      const pending = worker.refresh("slow-15s-success", [openAiTarget]);
      await clock.advance(11_000);
      expect((await pending).results[0]).toEqual({ account_id: "openai", status: "captured" });
      expect(clock.now() - start).toBe(11_000);
    }, {
      openAiCookie: () => "slow-15s-cookie",
      tabs: () => [{ id: 7, url: openAiPage, incognito: false, token: slowToken }],
      reloadTab: (tabId) => slowReloadHandler?.(tabId),
    });
  });
});

test("forwards Retry-After delta-seconds and HTTP-date on 429 through RefreshResult", async () => {
  let retryAfterHeader: string | null = "120";
  await withWorker("openai-retry-after-429", (url) => {
    if (url !== openAiGrants) return Response.json({}, { status: 404 });
    return Response.json({}, {
      status: 429,
      headers: retryAfterHeader !== null ? { "Retry-After": retryAfterHeader } : undefined,
    });
  }, async (worker) => {
    worker.emitOpenAiSession("rate-limited-bearer");
    expect((await worker.refresh("openai-429-seconds", [openAiTarget])).results[0]).toEqual({
      account_id: "openai",
      status: "error",
      code: "rate_limited",
      retry_after_seconds: 120,
    });

    const futureDate = new Date(Date.now() + 95_000).toUTCString();
    retryAfterHeader = futureDate;
    const dateResult = (await worker.refresh("openai-429-date", [openAiTarget])).results[0];
    expect(dateResult?.status).toBe("error");
    expect(dateResult?.code).toBe("rate_limited");
    expect(
      typeof dateResult?.retry_after_seconds === "number" &&
      dateResult.retry_after_seconds >= 90 &&
      dateResult.retry_after_seconds <= 96,
    ).toBe(true);

    retryAfterHeader = null;
    expect((await worker.refresh("openai-429-missing", [openAiTarget])).results[0]).toEqual({
      account_id: "openai",
      status: "error",
      code: "rate_limited",
    });
  }, {
    openAiCookie: () => "openai-429-cookie",
  });

  const requestBody = JSON.stringify({ name: `billingAccounts/${account}` });
  let google429 = false;
  await withWorker("google-retry-after-429", () => {
    if (google429) {
      return Response.json({}, { status: 429, headers: { "Retry-After": "45" } });
    }
    return Response.json({
      remainingAmount: { currencyCode: "USD", units: 20 },
      billingAccountId: account,
    });
  }, async (worker) => {
    const passive = worker.waitFor("capture");
    worker.observeGoogle(
      googlePost,
      "POST",
      [{ name: "X-Goog-Api-Key", value: apiKey }, { name: "Content-Type", value: "application/json" }],
      requestBody,
      undefined,
      5,
      200,
    );
    await passive;

    google429 = true;
    expect((await worker.refresh("google-429-seconds", [googleTarget])).results[0]).toEqual({
      account_id: "google",
      status: "error",
      code: "rate_limited",
      retry_after_seconds: 45,
    });
  }, {
    tabs: () => [{ id: 42, url: googlePage, incognito: false }],
  });
});
