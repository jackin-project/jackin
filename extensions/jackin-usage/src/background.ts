// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import {
  BRIDGE_SOURCE,
  EXTENSION_VERSION,
  GOOGLE_API,
  GOOGLE_PAGE as GOOGLE_ORIGIN,
  NATIVE_HOST,
  OPENAI_API,
  OPENAI_PAGE as OPENAI_PAGE_ORIGIN,
  PROTOCOL_VERSION,
  asRecord,
  billingPageUrl,
  classifyApiUrl,
  classifyPageUrl,
  isOpenAiCreditGrantsUrl,
  isOpenAiDataSharingUrl,
  makeCapture,
  normalizeIdentity,
  pageIdentity,
  parseHostMessage,
  readResponseText,
  sanitizeRecipe,
  sanitizeResponse,
  type CaptureMessage,
  type ExtensionMessage,
  type ObservedResponse,
  type RefreshResult,
  type RequestRecipe,
  type Target,
} from "./protocol";
import { generateSapisidHash } from "./sapisidhash";

const OPENAI_SESSION = `${OPENAI_PAGE_ORIGIN}/api/auth/session`;
const OPENAI_ME = `${OPENAI_API}/v1/me`;
const OPENAI_GRANTS = `${OPENAI_API}/dashboard/billing/credit_grants`;
const OPENAI_SHARING = `${OPENAI_API}/dashboard/organization/data_sharing`;
const OPENAI_BILLING = `${OPENAI_PAGE_ORIGIN}/settings/organization/billing/credit-grants`;
const KEEPALIVE_ALARM = "jackin-usage-keepalive";
const RECONNECT_DELAYS = [1000, 2000, 5000, 15000, 30000] as const;
const HANDSHAKE_TIMEOUT_MS = 15000;
const REFRESH_TIMEOUT_MS = 8000;
const FETCH_TIMEOUT_MS = 3500;
const REFRESH_CONCURRENCY = 4;
const HEADER_MAX_AGE_MS = 60000;
const HEADER_LIMIT = 128;
const GOOGLE_RECIPE_LIMIT = 8;
const PASSIVE_CAPTURE_LIMIT = 4;

interface Connection {
  port: chrome.runtime.Port;
  ready: boolean;
  handshakeTimeout: ReturnType<typeof setTimeout>;
  closed: AbortController;
}

interface GoogleHeaders {
  xGoogApiKey: string | null;
  xGoogAuthUser: string | null;
}

interface GoogleRecipe {
  url: string;
  method: string;
  contentType: string | null;
  requestBody: string | null;
}

interface SeenGoogleHeaders extends GoogleHeaders {
  time: number;
}

interface OpenAiRequest {
  url: string;
  tabId: number;
  documentId: string | undefined;
  identity: string | null;
  bearer: string | null;
}

let connection: Connection | undefined;
let reconnectTimer: ReturnType<typeof setTimeout> | undefined;
let reconnectAttempt = 0;
let storageQueue = Promise.resolve().then(removeLegacyGoogleRecipes).catch(() => {});
let refreshing = 0;
const waiting = new Set<() => void>();
const pendingCaptures = new Map<string, CaptureMessage>();
const passiveRefreshes = new Map<string, boolean>();
const googleHeaders = new Map<string, SeenGoogleHeaders>();
const openAiRequests = new Map<string, OpenAiRequest>();
const openAiOrganizations = new Map<string, string>();

function browserName(): string {
  return navigator.userAgent.includes("Edg/") ? "edge" : "chrome";
}

function scheduleReconnect(): void {
  if (reconnectTimer !== undefined) return;
  const delay = RECONNECT_DELAYS[reconnectAttempt] ?? 30000;
  reconnectAttempt = Math.min(reconnectAttempt + 1, RECONNECT_DELAYS.length - 1);
  reconnectTimer = setTimeout(() => {
    reconnectTimer = undefined;
    connect();
  }, delay);
}

function loseConnection(current: Connection): void {
  if (connection !== current) return;
  connection = undefined;
  clearTimeout(current.handshakeTimeout);
  current.closed.abort();
  scheduleReconnect();
}

function closeConnection(current: Connection): void {
  loseConnection(current);
  try {
    current.port.disconnect();
  } catch {
    return;
  }
}

function post(current: Connection, message: ExtensionMessage): boolean {
  if (connection !== current) return false;
  try {
    current.port.postMessage(message);
    return true;
  } catch {
    closeConnection(current);
    return false;
  }
}

function connect(): void {
  if (connection || reconnectTimer !== undefined) return;
  try {
    const port = chrome.runtime.connectNative(NATIVE_HOST);
    const current: Connection = {
      port,
      ready: false,
      closed: new AbortController(),
      handshakeTimeout: setTimeout(() => closeConnection(current), HANDSHAKE_TIMEOUT_MS),
    };
    connection = current;
    port.onDisconnect.addListener(() => {
      void chrome.runtime.lastError;
      loseConnection(current);
    });
    port.onMessage.addListener((message) => receiveNative(current, message));
    post(current, {
      type: "hello",
      protocol_version: PROTOCOL_VERSION,
      extension_version: EXTENSION_VERSION,
      browser: browserName(),
    });
  } catch {
    if (connection) closeConnection(connection);
    scheduleReconnect();
  }
}

function receiveNative(current: Connection, value: unknown): void {
  if (connection !== current) return;
  const message = parseHostMessage(value);
  if (!message) return;
  if (message.type === "hello_ack") {
    clearTimeout(current.handshakeTimeout);
    current.ready = true;
    reconnectAttempt = 0;
    for (const [key, capture] of pendingCaptures) {
      if (!post(current, capture)) break;
      pendingCaptures.delete(key);
    }
  } else if (message.type === "ping") {
    post(current, { type: "pong", id: message.id });
  } else if (current.ready) {
    void refresh(current, message.request_id, message.targets).catch(() => {});
  }
}

function publishPassive(capture: CaptureMessage): void {
  if (connection?.ready && post(connection, capture)) return;
  const key = `${capture.provider}:${capture.identity ?? ""}`;
  pendingCaptures.delete(key);
  pendingCaptures.set(key, capture);
  if (pendingCaptures.size > PASSIVE_CAPTURE_LIMIT) {
    const earliest = pendingCaptures.keys().next().value;
    if (earliest !== undefined) pendingCaptures.delete(earliest);
  }
  connect();
}

function header(details: chrome.webRequest.RequestDetails, name: string): string | undefined {
  const values = details.requestHeaders?.filter((value) => value.name.toLowerCase() === name);
  return values?.length === 1 ? values[0]?.value : undefined;
}

function bearerHeader(value: unknown): string | null {
  if (typeof value !== "string" || value.length > 8192) return null;
  const match = /^Bearer +([A-Za-z0-9._~+/-]+=*)$/i.exec(value);
  return match ? `Bearer ${match[1]}` : null;
}

function bearerKey(identity: string | null): string {
  return `openai-bearer:${identity ?? "session"}`;
}

function sharingKey(identity: string | null): string {
  return `openai-sharing:${identity ?? "default"}`;
}

function googleRecipeKey(identity: string): string {
  return `google-billing:${identity}`;
}

function googleSessionKey(identity: string): string {
  return `google-billing-headers:${identity}`;
}

function documentKey(tab: number, document: string | undefined): string {
  return `${tab}:${document ?? ""}`;
}

function googleHeaderKey(tab: number, document: string | undefined, method: string, url: string): string {
  return `${documentKey(tab, document)}:${method}:${url}`;
}

function googleAuthUser(value: unknown): string | null {
  return typeof value === "string" && /^\d{1,3}$/.test(value) ? value : null;
}

function googleApiKey(value: unknown): string | null {
  return typeof value === "string" && /^AIza[0-9A-Za-z_-]{35}$/.test(value) ? value : null;
}

function updateStorage(operation: () => Promise<void>): Promise<void> {
  const next = storageQueue.then(operation);
  storageQueue = next.catch(() => {});
  return next;
}

function remember<Value>(map: Map<string, Value>, key: string, value: Value): void {
  map.delete(key);
  map.set(key, value);
  if (map.size > HEADER_LIMIT) {
    const earliest = map.keys().next().value;
    if (earliest !== undefined) map.delete(earliest);
  }
}

function observeRequest(details: chrome.webRequest.RequestDetails): void {
  if (details.tabId < 0 || details.frameId !== 0) return;
  const from = details.initiator;
  if (from === OPENAI_PAGE_ORIGIN && details.method === "GET" && isOpenAiCreditGrantsUrl(details.url)) {
    const organization = details.requestHeaders?.filter(({ name }) => name.toLowerCase() === "openai-organization");
    const identity = normalizeIdentity("openai-platform", organization?.[0]?.value);
    if (organization?.length && (organization.length !== 1 || !identity)) return;
    remember(openAiRequests, details.requestId, {
      url: details.url,
      tabId: details.tabId,
      documentId: details.documentId,
      identity,
      bearer: bearerHeader(header(details, "authorization")),
    });
  } else if (from === GOOGLE_ORIGIN && classifyApiUrl(details.url) === "google-cloud-billing") {
    const url = new URL(details.url);
    url.hash = "";
    const key = googleHeaderKey(details.tabId, details.documentId, details.method, url.href);
    remember(googleHeaders, key, {
      time: Date.now(),
      xGoogApiKey: googleApiKey(header(details, "x-goog-api-key")),
      xGoogAuthUser: googleAuthUser(header(details, "x-goog-authuser")),
    });
  }
}

function completeRequest(details: chrome.webRequest.CompletedDetails): void {
  const request = openAiRequests.get(details.requestId);
  openAiRequests.delete(details.requestId);
  if (!request || request.url !== details.url || request.tabId !== details.tabId ||
      request.documentId !== details.documentId || details.statusCode < 200 || details.statusCode >= 300) return;
  void updateStorage(async () => {
    const tab = await chrome.tabs.get(details.tabId);
    const pageUrl = billingPageUrl(tab.url);
    if (tab.incognito || !pageUrl || classifyPageUrl(pageUrl) !== "openai-platform") return;
    const pageOrg = pageIdentity(pageUrl);
    if (pageOrg && request.identity && pageOrg !== request.identity) return;
    if (request.identity && details.documentId) {
      remember(openAiOrganizations, documentKey(details.tabId, details.documentId), request.identity);
    }
    if (request.bearer) {
      await chrome.storage.session.set({ [bearerKey(request.identity)]: request.bearer });
    }
    startPassive("openai-platform", request.identity ?? pageOrg);
  }).catch(() => {});
}

function forgetRequest(details: { requestId: string }): void {
  openAiRequests.delete(details.requestId);
}

function googleRecipe(recipe: RequestRecipe): GoogleRecipe {
  return { url: recipe.url, method: recipe.method, contentType: recipe.contentType, requestBody: recipe.requestBody };
}

function googleRecipes(value: unknown, identity: string): GoogleRecipe[] {
  if (!Array.isArray(value)) return [];
  return value.slice(-GOOGLE_RECIPE_LIMIT).flatMap((entry: unknown) => {
    const fields = asRecord(entry);
    if (!fields) return [];
    const recipe = sanitizeRecipe({ ...fields, provider: "google-cloud-billing", identityHint: identity });
    return recipe ? [googleRecipe(recipe)] : [];
  });
}

async function removeLegacyGoogleRecipes(): Promise<void> {
  const stored = await chrome.storage.local.get(null);
  const unsafeKeys = Object.keys(stored).filter((key) => key.startsWith("google-billing:") &&
    Array.isArray(stored[key]) && stored[key].some((entry: unknown) => {
      const recipe = asRecord(entry);
      return recipe && (Object.hasOwn(recipe, "xGoogApiKey") || Object.hasOwn(recipe, "xGoogAuthUser"));
    }));
  if (unsafeKeys.length) await chrome.storage.local.remove(unsafeKeys);
}

function observedGoogleHeaders(recipe: RequestRecipe, sender: chrome.runtime.MessageSender): GoogleHeaders | null {
  const key = googleHeaderKey(sender.tab?.id ?? -1, sender.documentId, recipe.method, recipe.url);
  const observed = googleHeaders.get(key);
  const recent = observed && Date.now() - observed.time <= HEADER_MAX_AGE_MS ? observed : undefined;
  const authUser = googleAuthUser(recipe.authUser);
  if (authUser && recent?.xGoogAuthUser && authUser !== recent.xGoogAuthUser) return null;
  return { xGoogApiKey: recent?.xGoogApiKey ?? null, xGoogAuthUser: recent?.xGoogAuthUser ?? authUser };
}

function googleRequestKey(recipe: GoogleRecipe): string {
  return JSON.stringify([recipe.method, recipe.url, recipe.requestBody]);
}

async function saveGoogleRecipes(identity: string, recipes: RequestRecipe[], sender: chrome.runtime.MessageSender): Promise<void> {
  if (!recipes.length) return;
  const key = googleRecipeKey(identity);
  const headersKey = googleSessionKey(identity);
  const [local, session] = await Promise.all([chrome.storage.local.get(key), chrome.storage.session.get(headersKey)]);
  const existing = googleRecipes(local[key], identity);
  const byRequest = new Map(existing.map((recipe) => [googleRequestKey(recipe), recipe]));
  const headers = new Map(Object.entries(asRecord(session[headersKey]) ?? {}));
  for (const recipe of recipes) {
    const observed = observedGoogleHeaders(recipe, sender);
    if (!observed) continue;
    const requestKey = googleRequestKey(recipe);
    byRequest.delete(requestKey);
    byRequest.set(requestKey, googleRecipe(recipe));
    if (observed.xGoogApiKey || observed.xGoogAuthUser) headers.set(requestKey, observed);
  }
  const retained = [...byRequest.entries()].slice(-GOOGLE_RECIPE_LIMIT);
  await chrome.storage.session.set({ [headersKey]: Object.fromEntries(retained.flatMap(([requestKey]) =>
    headers.has(requestKey) ? [[requestKey, headers.get(requestKey)]] : [])) });
  await chrome.storage.local.set({ [key]: retained.map(([, recipe]) => recipe) });
}

function handlePassive(value: unknown, sender: chrome.runtime.MessageSender): void {
  const message = asRecord(value);
  if (message?.source !== BRIDGE_SOURCE || sender.id !== chrome.runtime.id ||
      sender.frameId !== 0 || !sender.tab || sender.tab.incognito) return;
  const pageUrl = billingPageUrl(message.pageUrl);
  if (!pageUrl || billingPageUrl(sender.url) !== pageUrl || !Array.isArray(message.recipes)) return;
  const provider = classifyPageUrl(pageUrl);
  if (!provider) return;
  const recipes = message.recipes.slice(-32).flatMap((value: unknown) => {
    const recipe = sanitizeRecipe(value);
    return recipe?.provider === provider ? [recipe] : [];
  });
  void updateStorage(async () => {
    const pageAccount = pageIdentity(pageUrl);
    if (provider === "openai-platform") {
      const observed = sender.documentId && openAiOrganizations.get(documentKey(sender.tab?.id ?? -1, sender.documentId));
      const identity = pageAccount ?? (observed || null);
      const sharing = recipes.reverse().find((recipe) => !recipe.identityHint || recipe.identityHint === identity);
      if (sharing) await chrome.storage.local.set({ [sharingKey(identity)]: sharing.url });
      startPassive(provider, identity, Boolean(sharing));
      return;
    }
    const identities = pageAccount ? [pageAccount] : [...new Set(recipes.flatMap(({ identityHint }) => identityHint ? [identityHint] : []))];
    for (const identity of identities) {
      const relevant = recipes.filter((recipe) => recipe.identityHint === identity);
      await saveGoogleRecipes(identity, relevant, sender);
      startPassive(provider, identity, relevant.length > 0);
    }
  }).catch(() => {});
}

function unixTime(): number {
  return Math.floor(Date.now() / 1000);
}

async function sessionBearer(identity: string | null, signal: AbortSignal): Promise<{ value: string; key: string } | null> {
  const key = bearerKey(identity);
  const keys = identity ? [key, bearerKey(null)] : [key];
  const stored = await chrome.storage.session.get(keys);
  for (const candidate of keys) {
    const value = bearerHeader(stored[candidate]);
    if (value) return { value, key: candidate };
  }
  if (!(await chrome.cookies.getAll({ url: OPENAI_SESSION })).length) return null;
  const value = await fetchWithTimeout(OPENAI_SESSION, {}, signal, async (response) => {
    if (response.status === 401) return null;
    if (!response.ok) throw new Error("OpenAI session unavailable");
    const text = await readResponseText(response);
    if (!text) return null;
    const data = asRecord(JSON.parse(text));
    return typeof data?.accessToken === "string" ? bearerHeader(`Bearer ${data.accessToken}`) : null;
  });
  if (!value) return null;
  signal.throwIfAborted();
  await updateStorage(() => chrome.storage.session.set({ [key]: value }));
  return { value, key };
}

async function forgetBearer(bearer: { value: string; key: string }): Promise<void> {
  await updateStorage(async () => {
    const stored = await chrome.storage.session.get(bearer.key);
    if (stored[bearer.key] === bearer.value) await chrome.storage.session.remove(bearer.key);
  });
}

async function sharingUrl(identity: string): Promise<string> {
  const keys = [sharingKey(identity), sharingKey(null)];
  const stored = await chrome.storage.local.get(keys);
  for (const key of keys) {
    const recipe = sanitizeRecipe({
      provider: "openai-platform",
      identityHint: identity,
      url: stored[key],
      method: "GET",
      contentType: null,
      requestBody: null,
      authUser: null,
    });
    if (recipe && isOpenAiDataSharingUrl(recipe.url)) return recipe.url;
  }
  return OPENAI_SHARING;
}

interface ReplayResponse {
  authRejected: boolean;
  observed: ObservedResponse | null;
}

type BillingResult =
  | { status: "captured"; identity: string; pageUrl: string; responses: ObservedResponse[] }
  | { status: "not_signed_in" }
  | { status: "error"; message: string };

let billingRules: Promise<void> | undefined;

function ensureBillingRules(): Promise<void> {
  if (!billingRules) {
    const rules = [
      originRule(1, GOOGLE_ORIGIN, "^https://(console\\.cloud\\.google\\.com/m/billing([/?]|$)|cloudbilling\\.clients6\\.google\\.com/)"),
      originRule(2, OPENAI_PAGE_ORIGIN, "^https://api\\.openai\\.com/"),
    ];
    billingRules = chrome.declarativeNetRequest.updateSessionRules({ removeRuleIds: [1, 2], addRules: rules }).catch((error: unknown) => {
      billingRules = undefined;
      throw error;
    });
  }
  return billingRules;
}

function originRule(id: number, origin: string, regexFilter: string): chrome.declarativeNetRequest.Rule {
  return {
    id,
    priority: 1,
    action: {
      type: "modifyHeaders",
      requestHeaders: [
        { header: "Origin", operation: "set", value: origin },
        { header: "Referer", operation: "set", value: `${origin}/` },
      ],
    },
    condition: {
      initiatorDomains: [chrome.runtime.id],
      regexFilter,
      resourceTypes: ["xmlhttprequest"],
    },
  };
}

async function fetchWithTimeout<Value>(
  url: string,
  init: RequestInit,
  signal: AbortSignal,
  read: (response: Response) => Promise<Value>,
): Promise<Value> {
  signal.throwIfAborted();
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), FETCH_TIMEOUT_MS);
  try {
    const response = await fetch(url, {
      ...init,
      credentials: "include",
      cache: "no-store",
      redirect: "manual",
      signal: AbortSignal.any([signal, controller.signal]),
    });
    return await read(response);
  } finally {
    clearTimeout(timer);
  }
}

function fetchBilling(url: string, init: RequestInit, requestOrgHeader: string | null, signal: AbortSignal): Promise<ReplayResponse> {
  return fetchWithTimeout(url, init, signal, async (response) => {
    const redirected = response.redirected || response.type === "opaqueredirect" ||
      (response.status >= 300 && response.status < 400);
    const body = response.ok && !redirected ? await readResponseText(response) : null;
    if (!body) void response.body?.cancel().catch(() => {});
    return {
      authRejected: redirected || response.status === 401,
      observed: body ? sanitizeResponse({ url, status: response.status, requestOrgHeader, body }) : null,
    };
  });
}

function openAiDefaultOrganization(value: unknown): string | null {
  const data = asRecord(value);
  if (!data) return null;
  const direct = normalizeIdentity("openai-platform", data.active_org_id) ??
    normalizeIdentity("openai-platform", data.default_org);
  if (direct) return direct;
  const members = new Set<string>();
  const defaults = new Set<string>();
  for (const organizations of [data.orgs, data.organizations]) {
    const entries = Array.isArray(organizations) ? organizations : asRecord(organizations)?.data;
    if (!Array.isArray(entries)) continue;
    for (const entry of entries) {
      const organization = asRecord(entry);
      const identity = normalizeIdentity("openai-platform", organization?.id ?? organization?.organization_id);
      if (!identity) continue;
      members.add(identity);
      if (organization?.is_default === true) defaults.add(identity);
    }
  }
  const candidates = defaults.size ? defaults : members;
  return candidates.size === 1 ? candidates.values().next().value ?? null : null;
}

async function refreshOpenAi(identity: string | null, signal: AbortSignal): Promise<BillingResult> {
  const bearer = await sessionBearer(identity, signal);
  if (!bearer) return { status: "not_signed_in" };
  await ensureBillingRules();
  if (!identity) {
    identity = await fetchWithTimeout(OPENAI_ME, { headers: { Authorization: bearer.value } }, signal, async (response) => {
      if (!response.ok) {
        void response.body?.cancel().catch(() => {});
        return null;
      }
      const text = await readResponseText(response);
      return text ? openAiDefaultOrganization(JSON.parse(text)) : null;
    });
    if (!identity) return { status: "error", message: "Default OpenAI organization unavailable" };
  }
  const org = identity;
  const headers = { Authorization: bearer.value, "OpenAI-Organization": org };
  const [grantsResult, sharingResult] = await Promise.allSettled([
    fetchBilling(OPENAI_GRANTS, { headers }, org, signal),
    sharingUrl(org).then((url) => fetchBilling(url, { headers }, org, signal)),
  ]);
  const grants = grantsResult.status === "fulfilled" ? grantsResult.value : undefined;
  const controls = sharingResult.status === "fulfilled" ? sharingResult.value.observed : null;
  if (grants?.authRejected) {
    await forgetBearer(bearer).catch(() => {});
    return { status: "not_signed_in" };
  }
  if (!grants?.observed?.body) return { status: "error", message: "Credit grants unavailable" };
  return {
    status: "captured",
    identity: org,
    pageUrl: OPENAI_BILLING,
    responses: controls?.body ? [controls, grants.observed] : [grants.observed],
  };
}

async function refreshGoogle(identity: string, signal: AbortSignal): Promise<BillingResult> {
  const key = googleRecipeKey(identity);
  const headersKey = googleSessionKey(identity);
  const [local, session] = await Promise.all([chrome.storage.local.get(key), chrome.storage.session.get(headersKey)]);
  const recipes = googleRecipes(local[key], identity);
  if (!recipes.length) return { status: "error", message: "Open the Google Cloud Billing page to seed refresh requests" };
  const [sapisid, firstParty, thirdParty] = await Promise.all([
    chrome.cookies.get({ url: GOOGLE_ORIGIN, name: "SAPISID" }),
    chrome.cookies.get({ url: GOOGLE_ORIGIN, name: "__Secure-1PAPISID" }),
    chrome.cookies.get({ url: GOOGLE_ORIGIN, name: "__Secure-3PAPISID" }),
  ]);
  const primary = sapisid?.value || thirdParty?.value || firstParty?.value;
  if (!primary) return { status: "not_signed_in" };
  const authorization = await generateSapisidHash({
    origin: GOOGLE_ORIGIN,
    timestampSec: unixTime(),
    sapisid: primary,
    sapisid1p: firstParty?.value,
    sapisid3p: thirdParty?.value,
  });
  await ensureBillingRules();
  const recipeHeaders = asRecord(session[headersKey]);
  const results = await Promise.allSettled(recipes.map((recipe) => {
    const stored = asRecord(recipeHeaders?.[googleRequestKey(recipe)]);
    const apiKey = googleApiKey(stored?.xGoogApiKey);
    const authUser = googleAuthUser(stored?.xGoogAuthUser);
    const headers = new Headers({ Authorization: authorization });
    if (recipe.contentType) headers.set("Content-Type", recipe.contentType);
    if (apiKey) headers.set("X-Goog-Api-Key", apiKey);
    if (authUser) headers.set("X-Goog-AuthUser", authUser);
    return fetchBilling(recipe.url, { method: recipe.method, headers, body: recipe.requestBody }, null, signal);
  }));
  const replayed = results.flatMap((entry) => entry.status === "fulfilled" ? [entry.value] : []);
  const responses = replayed.flatMap(({ observed }) => observed?.body ? [observed] : []);
  if (responses.length) return { status: "captured", identity, pageUrl: `${GOOGLE_ORIGIN}/billing/${identity}`, responses };
  if (replayed.some(({ authRejected }) => authRejected)) return { status: "not_signed_in" };
  return { status: "error", message: "Billing responses unavailable" };
}

async function waitForSlot(signal: AbortSignal): Promise<void> {
  signal.throwIfAborted();
  if (refreshing < REFRESH_CONCURRENCY) {
    refreshing++;
    return;
  }
  await new Promise<void>((resolve, reject) => {
    const abort = () => {
      waiting.delete(start);
      reject(signal.reason);
    };
    const start = () => {
      waiting.delete(start);
      signal.removeEventListener("abort", abort);
      resolve();
    };
    waiting.add(start);
    signal.addEventListener("abort", abort, { once: true });
  });
}

async function untilAbort<Value>(work: Promise<Value>, signal: AbortSignal): Promise<Value> {
  let abort = () => {};
  const cancellation = new Promise<never>((_, reject) => {
    abort = () => reject(signal.reason);
    if (signal.aborted) abort();
    else signal.addEventListener("abort", abort, { once: true });
  });
  try {
    return await Promise.race([work, cancellation]);
  } finally {
    signal.removeEventListener("abort", abort);
  }
}

async function refreshBilling(provider: Target["provider"], identity: string | null, signal: AbortSignal): Promise<BillingResult> {
  await waitForSlot(signal);
  try {
    await untilAbort(storageQueue, signal);
    signal.throwIfAborted();
    if (provider === "openai-platform") return await untilAbort(refreshOpenAi(identity, signal), signal);
    if (!identity) return { status: "error", message: "Google Cloud Billing account unavailable" };
    return await untilAbort(refreshGoogle(identity, signal), signal);
  } finally {
    const next = waiting.values().next().value;
    if (next) next();
    else refreshing--;
  }
}

function makeReplayCapture(provider: Target["provider"], requestId: string | null, billing: Extract<BillingResult, { status: "captured" }>): CaptureMessage | null {
  const capture = makeCapture({
    requestId,
    provider,
    identity: billing.identity,
    capturedAt: unixTime(),
    page: { url: billing.pageUrl, title: "", text: "" },
    responses: billing.responses,
  });
  return capture?.responses.length ? capture : null;
}

function startPassive(provider: Target["provider"], identity: string | null, updated = false): void {
  const key = `${provider}:${identity ?? ""}`;
  if (passiveRefreshes.has(key)) {
    if (updated) passiveRefreshes.set(key, true);
    return;
  }
  passiveRefreshes.set(key, false);
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), REFRESH_TIMEOUT_MS);
  void refreshBilling(provider, identity, controller.signal).then((billing) => {
    if (billing.status !== "captured") return;
    const capture = makeReplayCapture(provider, null, billing);
    if (capture) publishPassive(capture);
  }).catch(() => {}).finally(() => {
    clearTimeout(timer);
    const changed = passiveRefreshes.get(key);
    passiveRefreshes.delete(key);
    if (changed) startPassive(provider, identity);
  });
}

function result(target: Target, status: RefreshResult["status"], message: string | null = null): RefreshResult {
  return { account_id: target.account_id, status, message };
}

async function refreshTarget(current: Connection, requestId: string, target: Target, signal: AbortSignal): Promise<RefreshResult> {
  const identity = normalizeIdentity(target.provider, target.identity);
  if (!identity) return result(target, "identity_mismatch");
  try {
    const billing = await refreshBilling(target.provider, identity, signal);
    if (billing.status === "error") return result(target, "error", billing.message);
    if (billing.status === "not_signed_in") return result(target, "not_signed_in");
    const capture = makeReplayCapture(target.provider, requestId, billing);
    return capture && post(current, capture) ? result(target, "captured") : result(target, "error", "Capture unavailable");
  } catch {
    return result(target, "error", signal.aborted ? "Billing refresh timed out" : "Billing refresh failed");
  }
}

async function refresh(current: Connection, requestId: string, targets: Target[]): Promise<void> {
  const controller = new AbortController();
  const cancel = () => controller.abort();
  const timer = setTimeout(cancel, REFRESH_TIMEOUT_MS);
  current.closed.signal.addEventListener("abort", cancel, { once: true });
  try {
    const results = await Promise.all(targets.map((target) => refreshTarget(current, requestId, target, controller.signal)));
    post(current, { type: "refresh_done", request_id: requestId, results });
  } finally {
    clearTimeout(timer);
    current.closed.signal.removeEventListener("abort", cancel);
  }
}

const requestFilter = {
  urls: [
    `${OPENAI_API}/*`,
    `${GOOGLE_ORIGIN}/m/billing*`,
    `${GOOGLE_API}/*`,
  ],
};
try {
  chrome.webRequest.onBeforeSendHeaders.addListener(observeRequest, requestFilter, ["requestHeaders", "extraHeaders"]);
} catch {
  chrome.webRequest.onBeforeSendHeaders.addListener(observeRequest, requestFilter, ["requestHeaders"]);
}

chrome.webRequest.onCompleted.addListener(completeRequest, requestFilter);
chrome.webRequest.onBeforeRedirect.addListener(forgetRequest, requestFilter);
chrome.webRequest.onErrorOccurred.addListener(forgetRequest, requestFilter);
chrome.runtime.onMessage.addListener(handlePassive);
chrome.alarms.onAlarm.addListener(({ name }) => {
  if (name === KEEPALIVE_ALARM) connect();
});
void chrome.alarms.get(KEEPALIVE_ALARM).then((alarm) => {
  if (!alarm) return chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 25 / 60 });
}).catch(() => {});
connect();
