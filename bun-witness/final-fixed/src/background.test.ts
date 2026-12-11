// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "bun:test";
import { BRIDGE_SOURCE, GOOGLE_API, GOOGLE_PAGE, OPENAI_API, OPENAI_PAGE, PROTOCOL_VERSION, type ExtensionMessage } from "./protocol";

const organization = "org-Test";
const account = "012345-ABCDEF-678901";
const googlePage = `${GOOGLE_PAGE}/billing/${account}`;
const googleGet = `${GOOGLE_PAGE}/m/billing/${account}/credits`;
const googlePost = `${GOOGLE_API}/v1/CloudBilling/GetCredits`;
const openAiPage = `${OPENAI_PAGE}/settings/organization/billing/credit-grants`;
const openAiSession = `${OPENAI_PAGE}/api/auth/session`;
const openAiGrants = `${OPENAI_API}/dashboard/billing/credit_grants`;
const openAiMe = `${OPENAI_API}/v1/me`;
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

interface WorkerOptions {
  openAiCookie?: () => string | null;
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
      onChanged: onCookieChanged,
      get: async ({ name }: { name: string }) => name === "SAPISID" ? { value: "sapisid-fixture" } : null,
      getAll: async () => {
        const value = options?.openAiCookie?.();
        return value ? [{ name: "cookie", value }] : [];
      },
    },
    tabs: { get: async () => ({ incognito: false, url: googlePage }) },
    alarms: { onAlarm: event<[]>(), get: async () => ({}) },
    webRequest: {
      onBeforeRequest,
      onBeforeSendHeaders,
      onCompleted: event<[]>(),
      onBeforeRedirect: event<[]>(),
      onErrorOccurred: event<[]>(),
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

  function hint(pageUrl: string, recipes: unknown[] = [], documentId = "document") {
    const tab = { id: 42, incognito: false, url: pageUrl };
    onMessage.emit({ source: BRIDGE_SOURCE, pageUrl, recipes }, { id: chromeId, frameId: 0, documentId, tab, url: pageUrl });
  }

  function observeGoogle(url: string, method: string, headers: chrome.webRequest.Header[] = [], body?: string, documentId = "document") {
    const details = {
      requestId: crypto.randomUUID(), tabId: 42, frameId: 0, documentId, url, method, initiator: GOOGLE_PAGE,
    };
    if (body) {
      onBeforeRequest.emit({
        ...details, requestBody: { raw: [{ bytes: new TextEncoder().encode(body).buffer }] },
      });
    }
    onBeforeSendHeaders.emit({ ...details, requestHeaders: headers });
  }

  return { local, session, native, messages, waitFor, refresh, hint, observeGoogle, onCookieChanged };
}

function session(options: { token: string }) {
  return Response.json({ accessToken: options.token });
}

test("OpenAI renews once after grants 401 and binds the cached bearer to current cookies", async () => {
  let cookie: string | null = "first";
  let accepted = "seed";
  let token = "seed";
  await withWorker("openai-cookies", (url, init) => {
    if (url === openAiSession) return session({ token });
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
    const signedOut = await worker.refresh("signed-out", [openAiTarget]);
    expect(signedOut.results[0]?.status).toBe("not_signed_in");
    expect(worker.messages.filter((message) => message.type === "capture")).toHaveLength(2);
  }, { openAiCookie: () => cookie });
});

test("a cookie change cancels a replay before it can publish the previous session", async () => {
  const inFlight = gate();
  const release = gate();
  let cookie = "first";
  let wait = false;
  await withWorker("openai-cookie-change", async (url, init) => {
    if (url === openAiSession) return session({ token: cookie });
    if (url !== openAiGrants) return Response.json({}, { status: 403 });
    if (wait) {
      inFlight.resolve();
      await release.promise;
      expect(init?.signal?.aborted).toBe(true);
    }
    return Response.json({ total_available: 7 });
  }, async (worker) => {
    expect((await worker.refresh("seed", [openAiTarget])).results[0]?.status).toBe("captured");
    wait = true;
    const stale = worker.refresh("stale", [openAiTarget]);
    await inFlight.promise;
    cookie = "second";
    worker.onCookieChanged.emit({ cookie: { name: "cookie", value: cookie, domain: "platform.openai.com", path: "/" } });
    release.resolve();
    expect((await stale).results[0]).toEqual({
      account_id: "openai", status: "error", message: null, code: "capture_unavailable",
    });
    expect(worker.messages.filter((message) => message.type === "capture")).toHaveLength(1);
    wait = false;
    expect((await worker.refresh("changed", [openAiTarget])).results[0]?.status).toBe("captured");
  }, { openAiCookie: () => cookie });
});

test("OpenAI retries default organization discovery after a 401 from /v1/me", async () => {
  let token = "seed";
  await withWorker("openai-me", (url, init) => {
    if (url === openAiSession) return session({ token });
    if (url === openAiMe) {
      const authorization = new Headers(init?.headers).get("Authorization");
      return authorization === "Bearer replacement"
        ? Response.json({ orgs: { data: [{ id: "org-Other" }, { id: organization, is_default: true }] } })
        : Response.json({}, { status: 401 });
    }
    return Response.json({ total_available: 7 });
  }, async (worker) => {
    await worker.refresh("seed", [openAiTarget]);
    token = "replacement";
    const captured = worker.waitFor("capture");
    worker.hint(openAiPage);
    const capture = await captured;
    expect(capture.identity).toBe(organization);
    expect(capture.responses).toHaveLength(1);
    expect(capture.responses[0]?.request_org_header).toBe(organization);
    expect(capture.observed_at_ms).toBeGreaterThan(1_000_000_000_000);
  }, { openAiCookie: () => "shared-cookie" });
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
      account_id: "google", status: "error", message: null, code: "capture_unavailable",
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
    worker.hint(googlePage, [get, post]);
    expect((await worker.refresh("cleared-headers", [googleTarget])).results[0]?.status).toBe("captured");
    expect(JSON.stringify([...worker.session.data.values()])).not.toContain(apiKey);
    expect(JSON.stringify([...worker.session.data.values()])).not.toContain("xGoogAuthUser");
  }, { initialLocal: legacy });
});

function gate() {
  let resolve = () => {};
  const promise = new Promise<void>((release) => { resolve = release; });
  return { promise, resolve };
}

test("manual targets take the next available slot and canceled work cannot publish", async () => {
  const blocked = gate();
  const saturated = gate();
  const admit = gate();
  let fetching = 0;
  await withWorker("priority", async (url, init) => {
    if (url === openAiSession) return session({ token: "test-fixture" });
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
  }, { openAiCookie: () => "queue-cookie" });
});
