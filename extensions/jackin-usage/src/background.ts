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
  makeCapture,
  normalizeIdentity,
  pageIdentity,
  parseHostMessage,
  readResponseText,
  sanitizeRecipe,
  type CaptureMessage,
  type ExtensionMessage,
  type ObservedResponse,
  type Provider,
  type RefreshFailure,
  type RefreshResult,
  type RequestRecipe,
  type Target,
} from "./protocol";
import { generateSapisidHash } from "./sapisidhash";
import { projectResponse, readJsonObject } from "./snapshots";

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
const MAX_MANUAL_BATCHES = 4;
const MAX_WAITING_MANUAL = 256;
const MAX_PASSIVE_REFRESHES = 32;
const MAX_STORAGE_WORK = 128;
const OBSERVATION_MAX_AGE_MS = 60000;
const OBSERVATION_LIMIT = 128;
const GOOGLE_RECIPE_LIMIT = 8;
const GOOGLE_ACCOUNT_LIMIT = 32;
const PASSIVE_CAPTURE_LIMIT = 4;
const OPENAI_BEARER_KEY = "usage-v2:openai-bearer";
const GOOGLE_RECIPES_KEY = "usage-v2:google-recipes";
const GOOGLE_HEADERS_KEY = "usage-v2:google-headers";
const MAX_REQUEST_BODY_BYTES = 64 * 1024;

interface Connection {
  port: chrome.runtime.Port;
  ready: boolean;
  handshakeTimeout: ReturnType<typeof setTimeout>;
  closed: AbortController;
  batches: Map<string, AbortController>;
}

interface GoogleHeaders {
  xGoogApiKey: string | null;
  xGoogAuthUser: string | null;
}

type GoogleRecipe = Pick<RequestRecipe, "url" | "method" | "contentType" | "requestBody">;

interface SeenGoogleRequest {
  time: number;
  headers: GoogleHeaders;
  requestId: string;
  generation: number;
}

interface OpenAiRequest {
  url: string;
  tabId: number;
  documentId: string | undefined;
  identity: string | null;
}

interface CachedBearer {
  value: string;
  cookies: string;
}

interface SessionBearer extends CachedBearer {
  cookieSignal: AbortSignal;
}

class BillingFailure extends Error {
  constructor(readonly code: RefreshFailure) {
    super(code);
  }
}

type BillingResult =
  | { status: "captured"; identity: string; pageUrl: string; observedAtMs: number; responses: ObservedResponse[] }
  | { status: "not_signed_in" | "identity_mismatch" }
  | { status: "error"; code: RefreshFailure };

type ReplayFailure =
  | { status: "unauthorized" | "redirected" }
  | { status: "error"; code: RefreshFailure };

type ReplayResult = { status: "observed"; response: ObservedResponse } | ReplayFailure;

let connection: Connection | undefined;
let reconnectTimer: ReturnType<typeof setTimeout> | undefined;
let reconnectAttempt = 0;
let storageQueue = Promise.resolve();
let pendingStorageWork = 0;
let googleHeaderGeneration = 0;
let discardingGoogleHeaders = false;
let openAiCookieChanges = new AbortController();
let refreshing = 0;
const waitingManual = new Set<() => void>();
const waitingPassive = new Set<() => void>();
const pendingCaptures = new Map<string, CaptureMessage>();
const passiveRefreshes = new Map<string, boolean>();
const googleRequests = new Map<string, SeenGoogleRequest>();
const latestGoogleRequests = new Map<string, number>();
const googleRequestBodies = new Map<string, string>();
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
      batches: new Map(),
      handshakeTimeout: setTimeout(() => closeConnection(current), HANDSHAKE_TIMEOUT_MS),
    };
    connection = current;
    port.onDisconnect.addListener(() => {
      Reflect.get(chrome.runtime, "lastError");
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
  } else if (current.ready && message.type === "cancel") {
    current.batches.get(message.request_id)?.abort();
  } else if (current.ready && message.type === "refresh") {
    refresh(current, message.request_id, message.targets).catch(() => {});
  }
}

function publishPassive(capture: CaptureMessage): void {
  if (connection?.ready && post(connection, capture)) return;
  const key = `${capture.provider}:${capture.identity}`;
  const previous = pendingCaptures.get(key);
  if (previous && previous.observed_at_ms >= capture.observed_at_ms) return;
  remember(pendingCaptures, key, capture, PASSIVE_CAPTURE_LIMIT);
  connect();
}

function header(details: chrome.webRequest.RequestDetails, name: string): string | undefined {
  const values = details.requestHeaders?.filter((value) => value.name.toLowerCase() === name);
  return values?.length === 1 ? values[0]?.value : undefined;
}

function bearerHeader(value: unknown): string | null {
  if (typeof value !== "string" || value.length > 8192) return null;
  const match = /^Bearer +([\w.~+/-]+=*)$/i.exec(value);
  return match ? `Bearer ${match[1]}` : null;
}

function sharingKey(identity: string | null): string {
  return `usage-v2:openai-sharing:${identity ?? "default"}`;
}

function documentKey(tab: number, document: string): string {
  return `${tab}:${document}`;
}

function googleAuthUser(value: unknown): string | null {
  return typeof value === "string" && /^\d{1,3}$/.test(value) ? value : null;
}

function googleApiKey(value: unknown): string | null {
  return typeof value === "string" && /^AIza[\w-]{35}$/.test(value) ? value : null;
}

function updateStorage(operation: () => Promise<void>): Promise<void> {
  if (pendingStorageWork >= MAX_STORAGE_WORK) return Promise.reject(new BillingFailure("queue_full"));
  pendingStorageWork++;
  const next = storageQueue.then(operation).finally(() => { pendingStorageWork--; });
  storageQueue = next.catch(() => {});
  return next;
}

function remember<Value>(map: Map<string, Value>, key: string, value: Value, limit = OBSERVATION_LIMIT): void {
  map.delete(key);
  map.set(key, value);
  if (map.size > limit) {
    const earliest = map.keys().next().value;
    if (earliest !== undefined) map.delete(earliest);
  }
}

function googleRequestKey(recipe: GoogleRecipe): string {
  return JSON.stringify([recipe.method, recipe.url, recipe.contentType, recipe.requestBody]);
}

function googleObservationKey(tab: number, document: string, account: string, recipe: GoogleRecipe): string {
  return JSON.stringify([documentKey(tab, document), account, googleRequestKey(recipe)]);
}

function observeRequestBody(details: chrome.webRequest.RequestBodyDetails): void {
  if (details.method !== "POST" || details.tabId < 0 || details.frameId !== 0 || !details.documentId ||
      details.initiator !== GOOGLE_ORIGIN || classifyApiUrl(details.url) !== "google-cloud-billing") return;
  const chunks = details.requestBody?.raw;
  if (!chunks?.length || chunks.some((chunk) => !chunk.bytes || chunk.file)) return;
  if (chunks.reduce((bytes, chunk) => bytes + (chunk.bytes?.byteLength ?? 0), 0) > MAX_REQUEST_BODY_BYTES) return;
  const decoder = new TextDecoder("utf-8", { fatal: true });
  try {
    const body = chunks.map((chunk) => decoder.decode(chunk.bytes, { stream: true })).join("") + decoder.decode();
    remember(googleRequestBodies, details.requestId, body);
  } catch {
    googleRequestBodies.delete(details.requestId);
  }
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

async function replaceGoogleHeaders(tabId: number, identity: string, recipe: GoogleRecipe, observed: GoogleHeaders): Promise<void> {
  const tab = await chrome.tabs.get(tabId).catch(() => null);
  const page = billingPageUrl(tab?.url);
  const pageAccount = page && pageIdentity(page);
  const verified = !tab?.incognito && page && classifyPageUrl(page) === "google-cloud-billing" &&
    (!pageAccount || pageAccount === identity);
  const state = await googleReplayState();
  const key = googleRequestKey(recipe);
  if (!state.recipes.get(identity)?.some((retained) => googleRequestKey(retained) === key)) return;
  const headers = asRecord(state.headers[identity]) ?? {};
  if (verified && (observed.xGoogApiKey || observed.xGoogAuthUser)) headers[key] = observed;
  else delete headers[key];
  state.headers[identity] = headers;
  await chrome.storage.session.set({ [GOOGLE_HEADERS_KEY]: state.headers });
}

function discardGoogleHeaders(): void {
  if (discardingGoogleHeaders) return;
  discardingGoogleHeaders = true;
  const reset = storageQueue.then(() => chrome.storage.session.remove(GOOGLE_HEADERS_KEY));
  storageQueue = reset.then(() => { discardingGoogleHeaders = false; }, () => {});
}

function observeGoogleRequest(details: chrome.webRequest.RequestDetails, document: string): void {
  const headers = {
    xGoogApiKey: googleApiKey(header(details, "x-goog-api-key")),
    xGoogAuthUser: googleAuthUser(header(details, "x-goog-authuser")),
  };
  const recipe = sanitizeRecipe({
    provider: "google-cloud-billing",
    method: details.method,
    url: details.url,
    contentType: header(details, "content-type"),
    requestBody: googleRequestBodies.get(details.requestId),
    authUser: headers.xGoogAuthUser,
  });
  googleRequestBodies.delete(details.requestId);
  if (!recipe?.identityHint) return;
  const account = recipe.identityHint;
  const key = googleObservationKey(details.tabId, document, account, recipe);
  const generation = ++googleHeaderGeneration;
  remember(googleRequests, key, { time: performance.now(), headers, requestId: details.requestId, generation });
  remember(latestGoogleRequests, `${account}:${googleRequestKey(recipe)}`, generation);
  updateStorage(() => replaceGoogleHeaders(details.tabId, account, recipe, headers)).catch(discardGoogleHeaders);
}

function observeRequest(details: chrome.webRequest.RequestDetails): void {
  if (details.tabId < 0 || details.frameId !== 0 || !details.documentId) return;
  if (details.initiator === GOOGLE_ORIGIN) {
    observeGoogleRequest(details, details.documentId);
    return;
  }
  if (details.initiator !== OPENAI_PAGE_ORIGIN || details.method !== "GET" || !isOpenAiCreditGrantsUrl(details.url)) return;
  const organization = details.requestHeaders?.filter(({ name }) => name.toLowerCase() === "openai-organization");
  const identity = normalizeIdentity("openai-platform", organization?.[0]?.value);
  if (organization?.length && (organization.length !== 1 || !identity)) return;
  remember(openAiRequests, details.requestId, {
    url: details.url, tabId: details.tabId, documentId: details.documentId, identity,
  });
}

async function completeOpenAiRequest(details: chrome.webRequest.CompletedDetails): Promise<void> {
  const request = openAiRequests.get(details.requestId);
  openAiRequests.delete(details.requestId);
  if (request?.url !== details.url || request.tabId !== details.tabId ||
      request.documentId !== details.documentId || details.statusCode < 200 || details.statusCode >= 300) return;
  const tab = await chrome.tabs.get(details.tabId);
  const pageUrl = billingPageUrl(tab.url);
  if (tab.incognito || !pageUrl || classifyPageUrl(pageUrl) !== "openai-platform") return;
  const pageOrg = pageIdentity(pageUrl);
  if (pageOrg && request.identity && pageOrg !== request.identity) return;
  if (request.identity && details.documentId) {
    remember(openAiOrganizations, documentKey(details.tabId, details.documentId), request.identity);
  }
  startPassive("openai-platform", request.identity ?? pageOrg);
}

function forgetRequest({ requestId }: chrome.webRequest.RequestDetails): void {
  openAiRequests.delete(requestId);
  googleRequestBodies.delete(requestId);
  for (const [key, observed] of googleRequests) {
    if (observed.requestId === requestId) googleRequests.delete(key);
  }
}

interface GoogleReplayState {
  recipes: Map<string, GoogleRecipe[]>;
  headers: Record<string, unknown>;
}

async function googleReplayState(): Promise<GoogleReplayState> {
  const [local, session] = await Promise.all([
    chrome.storage.local.get(GOOGLE_RECIPES_KEY), chrome.storage.session.get(GOOGLE_HEADERS_KEY),
  ]);
  const entries = Object.entries(asRecord(local[GOOGLE_RECIPES_KEY]) ?? {}).slice(-GOOGLE_ACCOUNT_LIMIT);
  const recipes = new Map(entries.map(([identity, value]) => [identity, googleRecipes(value, identity)]));
  return { recipes, headers: asRecord(session[GOOGLE_HEADERS_KEY]) ?? {} };
}

function matchingGoogleObservation(recipe: RequestRecipe, tab: number, document: string): GoogleHeaders | null {
  const identity = recipe.identityHint;
  if (!identity) return null;
  const observed = googleRequests.get(googleObservationKey(tab, document, identity, recipe));
  const latest = latestGoogleRequests.get(`${identity}:${googleRequestKey(recipe)}`);
  if (!observed || observed.generation !== latest || performance.now() - observed.time > OBSERVATION_MAX_AGE_MS) return null;
  const allowedAuthUser = observed.headers.xGoogAuthUser ?? new URL(recipe.url).searchParams.get("authuser");
  return recipe.authUser && recipe.authUser !== allowedAuthUser ? null : observed.headers;
}

function mergeGoogleRecipes(state: GoogleReplayState, identity: string, updates: Map<string, [GoogleRecipe, GoogleHeaders]>): void {
  const byRequest = new Map(state.recipes.get(identity)?.map((recipe) => [googleRequestKey(recipe), recipe]));
  const headers = new Map(Object.entries(asRecord(state.headers[identity]) ?? {}));
  for (const [key, [recipe, observed]] of updates) {
    byRequest.delete(key);
    byRequest.set(key, recipe);
    if (observed.xGoogApiKey || observed.xGoogAuthUser) headers.set(key, observed);
    else headers.delete(key);
  }
  const retained = [...byRequest.entries()].slice(-GOOGLE_RECIPE_LIMIT);
  state.recipes.delete(identity);
  state.recipes.set(identity, retained.map(([, recipe]) => recipe));
  state.headers[identity] = Object.fromEntries(retained.flatMap(([key]) => headers.has(key) ? [[key, headers.get(key)]] : []));
}

async function saveGoogleRecipes(recipes: RequestRecipe[], pageAccount: string | null, tab: number, document: string): Promise<void> {
  const accounts = new Map<string, Map<string, [GoogleRecipe, GoogleHeaders]>>();
  for (const recipe of recipes) {
    const account = recipe.identityHint;
    if (!account || pageAccount && pageAccount !== account) continue;
    const observed = matchingGoogleObservation(recipe, tab, document);
    if (!observed) continue;
    const updates = accounts.get(account) ?? new Map<string, [GoogleRecipe, GoogleHeaders]>();
    updates.set(googleRequestKey(recipe), [googleRecipe(recipe), observed]);
    accounts.set(account, updates);
  }
  if (!accounts.size) return;
  const state = await googleReplayState();
  for (const [identity, updates] of accounts) mergeGoogleRecipes(state, identity, updates);
  const retained = [...state.recipes.entries()].slice(-GOOGLE_ACCOUNT_LIMIT);
  await chrome.storage.session.set({ [GOOGLE_HEADERS_KEY]: Object.fromEntries(retained.map(([identity]) => [identity, state.headers[identity]])) });
  await chrome.storage.local.set({ [GOOGLE_RECIPES_KEY]: Object.fromEntries(retained) });
  for (const identity of accounts.keys()) startPassive("google-cloud-billing", identity, true);
}

async function handleOpenAiHint(recipes: RequestRecipe[], pageAccount: string | null, tab: number, document: string): Promise<void> {
  const identity = pageAccount ?? openAiOrganizations.get(documentKey(tab, document)) ?? null;
  recipes.reverse();
  const sharing = recipes.find((recipe) => !recipe.identityHint || recipe.identityHint === identity);
  if (sharing) await chrome.storage.local.set({ [sharingKey(identity)]: sharing.url });
  startPassive("openai-platform", identity, Boolean(sharing));
}

function handlePassive(value: unknown, sender: chrome.runtime.MessageSender): void {
  const message = asRecord(value);
  const tab = sender.tab?.id;
  const document = sender.documentId;
  if (message?.source !== BRIDGE_SOURCE || sender.id !== chrome.runtime.id ||
      sender.frameId !== 0 || tab === undefined || tab < 0 || sender.tab?.incognito || !document) return;
  const pageUrl = billingPageUrl(message.pageUrl);
  if (!pageUrl || billingPageUrl(sender.url) !== pageUrl || !Array.isArray(message.recipes)) return;
  const provider = classifyPageUrl(pageUrl);
  if (!provider) return;
  const recipes = message.recipes.slice(-32).flatMap((entry: unknown) => {
    const recipe = sanitizeRecipe(entry);
    return recipe?.provider === provider ? [recipe] : [];
  });
  const account = pageIdentity(pageUrl);
  updateStorage(() => provider === "openai-platform"
    ? handleOpenAiHint(recipes, account, tab, document)
    : saveGoogleRecipes(recipes, account, tab, document)).catch(() => {});
}

function observeCookieChange({ cookie }: { cookie: chrome.cookies.Cookie }): void {
  const domain = cookie.domain?.replace(/^\./, "");
  const session = new URL(OPENAI_SESSION);
  if (!domain || session.hostname !== domain && !session.hostname.endsWith("." + domain)) return;
  const path = cookie.path ?? "/";
  if (session.pathname !== path && !session.pathname.startsWith(path.endsWith("/") ? path : path + "/")) return;
  const previous = openAiCookieChanges;
  openAiCookieChanges = new AbortController();
  previous.abort(new BillingFailure("capture_unavailable"));
}

async function openAiCookieFingerprint(): Promise<string | null> {
  const cookies = await chrome.cookies.getAll({ url: OPENAI_SESSION });
  if (!cookies.length) return null;
  const entries = cookies.map(({ name, value, domain, path, storeId, partitionKey }) =>
    JSON.stringify([name, value, domain, path, storeId, partitionKey])).sort((a, b) => a.localeCompare(b));
  const bytes = new TextEncoder().encode(JSON.stringify(entries));
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
  return Array.from(digest, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

function storedBearer(value: unknown): CachedBearer | null {
  const record = asRecord(value);
  const bearer = bearerHeader(record?.value);
  return bearer && typeof record?.cookies === "string" ? { value: bearer, cookies: record.cookies } : null;
}

async function forgetBearer(bearer: CachedBearer): Promise<void> {
  await updateStorage(async () => {
    const stored = storedBearer((await chrome.storage.session.get(OPENAI_BEARER_KEY))[OPENAI_BEARER_KEY]);
    if (stored?.value === bearer.value && stored.cookies === bearer.cookies) {
      await chrome.storage.session.remove(OPENAI_BEARER_KEY);
    }
  });
}

async function sessionBearer(signal: AbortSignal, renew = false): Promise<SessionBearer | null> {
  const cached = storedBearer((await chrome.storage.session.get(OPENAI_BEARER_KEY))[OPENAI_BEARER_KEY]);
  const cookieSignal = openAiCookieChanges.signal;
  const cookies = await openAiCookieFingerprint();
  cookieSignal.throwIfAborted();
  if (cached?.cookies === cookies && !renew) return { ...cached, cookieSignal };
  if (cached && cached.cookies !== cookies) await forgetBearer(cached);
  if (!cookies) return null;
  const value = await fetchWithTimeout(OPENAI_SESSION, {}, signal, readOpenAiSession);
  if (!value) return null;
  const after = await openAiCookieFingerprint();
  signal.throwIfAborted();
  cookieSignal.throwIfAborted();
  if (after !== cookies) throw new BillingFailure("capture_unavailable");
  const bearer = { value, cookies };
  await updateStorage(() => chrome.storage.session.set({ [OPENAI_BEARER_KEY]: bearer }));
  cookieSignal.throwIfAborted();
  return { ...bearer, cookieSignal };
}

async function readOpenAiSession(response: Response): Promise<string | null> {
  if (response.status === 401 || redirected(response)) return null;
  if (!response.ok) throw new BillingFailure(httpErrorCode(response.status));
  const text = await readResponseText(response);
  const value = text && readJsonObject(text);
  if (!value) throw new BillingFailure("parse");
  return typeof value.accessToken === "string" ? bearerHeader(`Bearer ${value.accessToken}`) : null;
}

async function sharingUrl(identity: string): Promise<string> {
  const keys = [sharingKey(identity), sharingKey(null)];
  const stored = await chrome.storage.local.get(keys);
  for (const key of keys) {
    const recipe = sanitizeRecipe({ provider: "openai-platform", identityHint: identity, url: stored[key], method: "GET" });
    if (recipe) return recipe.url;
  }
  return OPENAI_SHARING;
}

let billingRules: Promise<void> | undefined;

function ensureBillingRules(): Promise<void> {
  if (!billingRules) {
    const rules = [
      originRule(1, GOOGLE_ORIGIN, String.raw`^https://(console\.cloud\.google\.com/m/billing/|cloudbilling\.clients6\.google\.com/)`),
      originRule(2, OPENAI_PAGE_ORIGIN, String.raw`^https://api\.openai\.com/`),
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

function redirected(response: Response): boolean {
  return response.redirected || response.type === "opaqueredirect" || (response.status >= 300 && response.status < 400);
}

async function fetchWithTimeout<Value>(
  url: string,
  init: RequestInit,
  signal: AbortSignal,
  read: (response: Response) => Promise<Value>,
): Promise<Value> {
  signal.throwIfAborted();
  const timeout = AbortSignal.timeout(FETCH_TIMEOUT_MS);
  try {
    const response = await fetch(url, {
      ...init, credentials: url.startsWith(OPENAI_API + "/") ? "omit" : "include", cache: "no-store", redirect: "manual", signal: AbortSignal.any([signal, timeout]),
    });
    const value = await read(response);
    if (timeout.aborted) throw new BillingFailure("timeout");
    signal.throwIfAborted();
    return value;
  } catch (error) {
    signal.throwIfAborted();
    if (error instanceof BillingFailure) throw error;
    throw new BillingFailure(timeout.aborted ? "timeout" : "network");
  }
}

function httpErrorCode(status: number): RefreshFailure {
  if (status === 429) return "rate_limited";
  if (status === 408 || status === 504) return "timeout";
  return "service";
}

function httpFailure(response: Response): ReplayFailure | null {
  if (redirected(response)) return { status: "redirected" };
  if (response.status === 401) return { status: "unauthorized" };
  return response.ok ? null : { status: "error", code: httpErrorCode(response.status) };
}

function fetchBilling(
  url: string, init: RequestInit, provider: Provider, identity: string, signal: AbortSignal,
): Promise<ReplayResult> {
  return fetchWithTimeout(url, init, signal, async (response) => {
    const failure = httpFailure(response);
    if (failure) {
      response.body?.cancel().catch(() => {});
      return failure;
    }
    const body = await readResponseText(response);
    const observed = body && projectResponse({ url, status: response.status, provider, method: init.method ?? "GET", identity, body });
    return observed ? { status: "observed", response: observed } : { status: "error", code: "parse" };
  });
}

function openAiOrganizationEntries(data: Record<string, unknown>): unknown[] {
  return [data.orgs, data.organizations].flatMap((organizations) => {
    const entries = Array.isArray(organizations) ? organizations : asRecord(organizations)?.data;
    return Array.isArray(entries) ? entries : [];
  });
}

function openAiDefaultOrganization(data: Record<string, unknown>): string | null {
  const direct = normalizeIdentity("openai-platform", data.active_org_id) ??
    normalizeIdentity("openai-platform", data.default_org);
  if (direct) return direct;
  const members = new Set<string>();
  const defaults = new Set<string>();
  for (const entry of openAiOrganizationEntries(data)) {
    const organization = asRecord(entry);
    const identity = normalizeIdentity("openai-platform", organization?.id ?? organization?.organization_id);
    if (!identity) continue;
    members.add(identity);
    if (organization?.is_default === true) defaults.add(identity);
  }
  const candidates = defaults.size ? defaults : members;
  return candidates.size === 1 ? candidates.values().next().value ?? null : null;
}

async function resolveOpenAiOrganization(bearer: SessionBearer, signal: AbortSignal) {
  return fetchWithTimeout(OPENAI_ME, { headers: { Authorization: bearer.value } }, signal, async (response) => {
    const failure = httpFailure(response);
    if (failure) {
      response.body?.cancel().catch(() => {});
      return failure;
    }
    const text = await readResponseText(response);
    const data = text && readJsonObject(text);
    const identity = data ? openAiDefaultOrganization(data) : null;
    return identity ? { status: "identity" as const, identity } : { status: "error" as const, code: "parse" as const };
  });
}

interface BillingCapture {
  status: "captured";
  identity: string;
  pageUrl: string;
  responses: ObservedResponse[];
}

type OpenAiAttempt = BillingCapture | ReplayFailure;

async function openAiAttempt(input: string | null, bearer: SessionBearer, signal: AbortSignal): Promise<OpenAiAttempt> {
  const organization = input ? { status: "identity" as const, identity: input } : await resolveOpenAiOrganization(bearer, signal);
  if (organization.status !== "identity") return organization;
  const identity = organization.identity;
  const headers = { Authorization: bearer.value, "OpenAI-Organization": identity };
  const optional = new AbortController();
  const sharingSignal = AbortSignal.any([signal, optional.signal]);
  const sharing = sharingUrl(identity)
    .then((url) => fetchBilling(url, { headers }, "openai-platform", identity, sharingSignal))
    .catch(() => null);
  try {
    const grants = await fetchBilling(OPENAI_GRANTS, { headers }, "openai-platform", identity, signal);
    if (grants.status !== "observed") return grants;
    const offer = await sharing;
    const responses = offer?.status === "observed" ? [offer.response, grants.response] : [grants.response];
    return { status: "captured", identity, pageUrl: OPENAI_BILLING, responses };
  } finally {
    optional.abort();
  }
}

async function refreshOpenAi(identity: string | null, observedAtMs: number, signal: AbortSignal): Promise<BillingResult> {
  await ensureBillingRules();
  let bearer = await sessionBearer(signal);
  if (!bearer) return { status: "not_signed_in" };
  let replay = await openAiAttempt(identity, bearer, AbortSignal.any([signal, bearer.cookieSignal]));
  if (replay.status === "unauthorized") {
    await forgetBearer(bearer);
    bearer = await sessionBearer(signal, true);
    if (!bearer) return { status: "not_signed_in" };
    replay = await openAiAttempt(identity, bearer, AbortSignal.any([signal, bearer.cookieSignal]));
    if (replay.status === "unauthorized") await forgetBearer(bearer);
  }
  if (replay.status !== "captured") return replay.status === "error" ? replay : { status: "not_signed_in" };
  const cookies = await openAiCookieFingerprint();
  signal.throwIfAborted();
  bearer.cookieSignal.throwIfAborted();
  if (bearer.cookies !== cookies) {
    await forgetBearer(bearer);
    return cookies ? { status: "error", code: "capture_unavailable" } : { status: "not_signed_in" };
  }
  return { ...replay, observedAtMs };
}

async function googleAuthorization(): Promise<string | null> {
  const [sapisid, firstParty, thirdParty] = await Promise.all([
    chrome.cookies.get({ url: GOOGLE_ORIGIN, name: "SAPISID" }),
    chrome.cookies.get({ url: GOOGLE_ORIGIN, name: "__Secure-1PAPISID" }),
    chrome.cookies.get({ url: GOOGLE_ORIGIN, name: "__Secure-3PAPISID" }),
  ]);
  if (!sapisid?.value && !thirdParty?.value) return null;
  return generateSapisidHash({
    origin: GOOGLE_ORIGIN,
    timestampSec: Math.floor(Date.now() / 1000),
    sapisid: sapisid?.value ?? "",
    sapisid1p: firstParty?.value,
    sapisid3p: thirdParty?.value,
  });
}

function replayGoogleRecipe(
  recipe: GoogleRecipe, identity: string, authorization: string, storedHeaders: Record<string, unknown> | null, signal: AbortSignal,
): Promise<ReplayResult> {
  const stored = asRecord(storedHeaders?.[googleRequestKey(recipe)]);
  const apiKey = googleApiKey(stored?.xGoogApiKey);
  const authUser = googleAuthUser(stored?.xGoogAuthUser);
  const headers = new Headers({ Authorization: authorization });
  if (recipe.contentType) headers.set("Content-Type", recipe.contentType);
  if (apiKey) headers.set("X-Goog-Api-Key", apiKey);
  if (authUser) headers.set("X-Goog-AuthUser", authUser);
  return fetchBilling(recipe.url, { method: recipe.method, headers, body: recipe.requestBody }, "google-cloud-billing", identity, signal);
}

function failureCode(error: unknown): RefreshFailure {
  return error instanceof BillingFailure ? error.code : "service";
}

async function refreshGoogle(identity: string, observedAtMs: number, signal: AbortSignal): Promise<BillingResult> {
  const state = await googleReplayState();
  const recipes = state.recipes.get(identity);
  if (!recipes?.length) return { status: "error", code: "capture_unavailable" };
  const authorization = await googleAuthorization();
  if (!authorization) return { status: "not_signed_in" };
  await ensureBillingRules();
  const generation = googleHeaderGeneration;
  await untilAbort(storageQueue, signal);
  const session = await chrome.storage.session.get(GOOGLE_HEADERS_KEY);
  const headers = generation === googleHeaderGeneration && !discardingGoogleHeaders
    ? asRecord(asRecord(session[GOOGLE_HEADERS_KEY])?.[identity]) : null;
  const results = await Promise.all(recipes.map((recipe) =>
    replayGoogleRecipe(recipe, identity, authorization, headers, signal)
      .catch((error: unknown): ReplayResult => ({ status: "error", code: failureCode(error) }))));
  const responses = results.flatMap((entry) => entry.status === "observed" ? [entry.response] : []);
  if (responses.length) return { status: "captured", identity, observedAtMs, pageUrl: `${GOOGLE_ORIGIN}/billing/${identity}`, responses };
  if (results.every((entry) => entry.status === "unauthorized" || entry.status === "redirected")) return { status: "not_signed_in" };
  return { status: "error", code: results.find((entry) => entry.status === "error")?.code ?? "capture_unavailable" };
}

async function waitForSlot(signal: AbortSignal, manual: boolean): Promise<void> {
  signal.throwIfAborted();
  if (refreshing < REFRESH_CONCURRENCY) {
    refreshing++;
    return;
  }
  const waiting = manual ? waitingManual : waitingPassive;
  if (manual && waiting.size >= MAX_WAITING_MANUAL) throw new BillingFailure("queue_full");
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

async function refreshBilling(provider: Provider, identity: string | null, batchSignal: AbortSignal, manual: boolean): Promise<BillingResult> {
  await waitForSlot(batchSignal, manual);
  const observedAtMs = Date.now();
  const deadline = AbortSignal.timeout(REFRESH_TIMEOUT_MS);
  const signal = AbortSignal.any([deadline, batchSignal]);
  try {
    await untilAbort(storageQueue, signal);
    signal.throwIfAborted();
    if (provider === "openai-platform") return await untilAbort(refreshOpenAi(identity, observedAtMs, signal), signal);
    if (!identity) return { status: "identity_mismatch" };
    return await untilAbort(refreshGoogle(identity, observedAtMs, signal), signal);
  } catch (error) {
    if (deadline.aborted) throw new BillingFailure("timeout");
    throw error;
  } finally {
    const next = waitingManual.values().next().value ?? waitingPassive.values().next().value;
    if (next) next();
    else refreshing--;
  }
}

function makeReplayCapture(provider: Provider, requestId: string | null, billing: Extract<BillingResult, { status: "captured" }>): CaptureMessage | null {
  return makeCapture({ ...billing, provider, requestId });
}

function startPassive(provider: Provider, identity: string | null, updated = false): void {
  const key = `${provider}:${identity ?? ""}`;
  if (passiveRefreshes.has(key)) {
    if (updated) passiveRefreshes.set(key, true);
    return;
  }
  if (passiveRefreshes.size >= MAX_PASSIVE_REFRESHES) return;
  passiveRefreshes.set(key, false);
  const signal = connection?.closed.signal ?? new AbortController().signal;
  refreshBilling(provider, identity, signal, false).then((billing) => {
    if (billing.status !== "captured" || signal.aborted) return;
    const capture = makeReplayCapture(provider, null, billing);
    if (capture) publishPassive(capture);
  }).catch(() => {}).finally(() => {
    const changed = passiveRefreshes.get(key);
    passiveRefreshes.delete(key);
    if (changed && !signal.aborted) startPassive(provider, identity);
  });
}

function result(target: Target, status: RefreshResult["status"], code?: RefreshFailure): RefreshResult {
  return { account_id: target.account_id, status, ...(code ? { code } : {}) };
}

async function refreshTarget(current: Connection, requestId: string, target: Target, signal: AbortSignal): Promise<RefreshResult> {
  const identity = normalizeIdentity(target.provider, target.identity);
  if (!identity) return result(target, "identity_mismatch");
  try {
    const billing = await refreshBilling(target.provider, identity, signal, true);
    if (billing.status === "error") return result(target, "error", billing.code);
    if (billing.status !== "captured") return result(target, billing.status);
    signal.throwIfAborted();
    const capture = makeReplayCapture(target.provider, requestId, billing);
    return capture && post(current, capture) ? result(target, "captured") : result(target, "error", "capture_unavailable");
  } catch (error) {
    return result(target, "error", failureCode(error));
  }
}

async function refresh(current: Connection, requestId: string, targets: Target[]): Promise<void> {
  if (current.batches.has(requestId)) return;
  if (current.batches.size >= MAX_MANUAL_BATCHES) {
    post(current, { type: "refresh_done", request_id: requestId, results: targets.map((target) => result(target, "error", "queue_full")) });
    return;
  }
  const controller = new AbortController();
  const signal = AbortSignal.any([current.closed.signal, controller.signal]);
  current.batches.set(requestId, controller);
  try {
    const results = await Promise.all(targets.map((target) => refreshTarget(current, requestId, target, signal)));
    if (!signal.aborted) post(current, { type: "refresh_done", request_id: requestId, results });
  } finally {
    current.batches.delete(requestId);
  }
}

const requestFilter = {
  urls: [`${OPENAI_API}/*`, `${GOOGLE_ORIGIN}/m/billing/*`, `${GOOGLE_API}/*`],
};
const googleRequestFilter = { urls: [`${GOOGLE_ORIGIN}/m/billing/*`, `${GOOGLE_API}/*`] };
chrome.webRequest.onBeforeRequest.addListener(observeRequestBody, googleRequestFilter, ["requestBody"]);
chrome.webRequest.onBeforeSendHeaders.addListener(observeRequest, requestFilter, ["requestHeaders", "extraHeaders"]);
chrome.webRequest.onCompleted.addListener((details) => {
  completeOpenAiRequest(details).catch(() => {});
}, requestFilter);
chrome.webRequest.onBeforeRedirect.addListener(forgetRequest, requestFilter);
chrome.webRequest.onErrorOccurred.addListener(forgetRequest, requestFilter);
chrome.runtime.onMessage.addListener(handlePassive);
chrome.cookies.onChanged.addListener(observeCookieChange);
chrome.alarms.onAlarm.addListener(({ name }) => {
  if (name === KEEPALIVE_ALARM) connect();
});

async function startup(): Promise<void> {
  connect();
  try {
    const alarm = await chrome.alarms.get(KEEPALIVE_ALARM);
    if (!alarm) await chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 25 / 60 });
  } catch {
    return;
  }
}

queueMicrotask(() => { void startup(); });
