// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import {
  BRIDGE_SOURCE,
  EXTENSION_VERSION,
  GOOGLE_API,
  GOOGLE_CONSOLE_API,
  GOOGLE_PAGE as GOOGLE_ORIGIN,
  NATIVE_HOST,
  OPENAI_API,
  OPENAI_PAGE as OPENAI_PAGE_ORIGIN,
  OPENAI_SESSION_QUERY_SOURCE,
  OPENAI_SESSION_SOURCE,
  PROTOCOL_VERSION,
  asRecord,
  bearerHeader,
  billingPageUrl,
  classifyApiUrl,
  classifyPageUrl,
  googleApiKey,
  isGoogleFreeTrialGraphqlEndpoint,
  isOpenAiCreditGrantsUrl,
  makeCapture,
  normalizeIdentity,
  pageIdentity,
  parseHostMessage,
  parseRetryAfterSeconds,
  readResponseText,
  safeOrigin,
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

const OPENAI_ME = `${OPENAI_API}/v1/me`;
const OPENAI_GRANTS = `${OPENAI_API}/dashboard/billing/credit_grants`;
const OPENAI_SHARING = `${OPENAI_API}/dashboard/organization/data_sharing`;
const OPENAI_BILLING = `${OPENAI_PAGE_ORIGIN}/settings/organization/billing/credit-grants`;
const OPEN_AI_IGNORED_COOKIES = new Set(["__cf_bm", "_cfuvid", "__stripe_mid", "__stripe_sid"]);
const KEEPALIVE_ALARM = "jackin-usage-keepalive";
const RECONNECT_DELAYS = [1000, 2000, 5000, 15000, 30000] as const;
const HANDSHAKE_TIMEOUT_MS = 15000;
const REFRESH_TIMEOUT_MS = 15_000;
const FETCH_TIMEOUT_MS = 6_000;
const OPENAI_TAB_QUERY_TIMEOUT_MS = 1_500;
const OPENAI_RELOAD_WAIT_MS = 6_000;
const OPENAI_RETRY_RESERVE_MS = 5_000;
const OPENAI_RELOAD_COOLDOWN_MS = 60_000;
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

type GoogleRecipe = Pick<RequestRecipe, "url" | "method" | "contentType" | "requestBody" | "authUser">;

interface SeenGoogleRequest {
  time: number;
  headers: GoogleHeaders;
  requestId: string;
  generation: number;
}

type ObservedGoogleRequest =
  | {
      kind: "resolved";
      url: string;
      tabId: number;
      frameId: number;
      documentId: string | undefined;
      account: string;
      recipe: GoogleRecipe;
      headers: GoogleHeaders;
      generation: number;
    }
  | {
      kind: "pending-account";
      url: string;
      tabId: number;
      frameId: number;
      documentId: string | undefined;
      method: string;
      contentType: string | undefined;
      requestBody: string | undefined;
      headers: GoogleHeaders;
      generation: number;
      time: number;
      startAccount: Promise<string | null>;
    };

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
  sessionSignal: AbortSignal;
}

class BillingFailure extends Error {
  constructor(
    readonly code: RefreshFailure,
    readonly retryAfterSeconds?: number,
  ) {
    super(code);
  }
}

type BillingResult =
  | { status: "captured"; identity: string; pageUrl: string; observedAtMs: number; responses: ObservedResponse[] }
  | { status: "not_signed_in" | "identity_mismatch" }
  | { status: "error"; code: RefreshFailure; retryAfterSeconds?: number };

type ReplayFailure =
  | { status: "unauthorized" | "redirected" }
  | { status: "error"; code: RefreshFailure; httpStatus?: number; retryAfterSeconds?: number };

type ReplayResult = { status: "observed"; response: ObservedResponse } | ReplayFailure;

interface OpenAiMeResult {
  defaultOrg: string | null;
  memberOrgs: Set<string>;
}

type OpenAiMeOutcome =
  | ({ status: "me" } & OpenAiMeResult)
  | ReplayFailure;

interface OpenAiMeInFlight {
  promise: Promise<OpenAiMeOutcome>;
  callers: Set<AbortController>;
  controller: AbortController;
  sessionSignal: AbortSignal;
}

interface OpenAiReloadInFlight {
  promise: Promise<string | null>;
  callers: Set<AbortController>;
  controller: AbortController;
  sessionSignal: AbortSignal;
  settled: boolean;
}

interface OpenAiBearerWaiter {
  failedBearer: string;
  resolve: (bearer: string) => void;
}

let connection: Connection | undefined;
let reconnectTimer: ReturnType<typeof setTimeout> | undefined;
let reconnectAttempt = 0;
let storageQueue = Promise.resolve();
let pendingStorageWork = 0;
let googleHeaderGeneration = 0;
let discardingGoogleHeaders = false;
let openAiSessionChanges = new AbortController();
let openAiMeCache: { bearer: string; value: OpenAiMeResult } | undefined;
let openAiReloadInFlight: OpenAiReloadInFlight | undefined;
let openAiReloadCooldownUntil = 0;
let refreshing = 0;
const waitingManual = new Set<() => void>();
const waitingPassive = new Set<() => void>();
const pendingCaptures = new Map<string, CaptureMessage>();
const passiveRefreshes = new Map<string, boolean>();
const googleRequests = new Map<string, SeenGoogleRequest>();
const observedGoogleRequests = new Map<string, ObservedGoogleRequest>();
const latestGoogleRequests = new Map<string, number>();
const googleRequestBodies = new Map<string, string>();
const openAiRequests = new Map<string, OpenAiRequest>();
const openAiOrganizations = new Map<string, string>();
const openAiMeInFlight = new Map<string, OpenAiMeInFlight>();
const openAiBearerWaiters = new Set<OpenAiBearerWaiter>();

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

function sharingKey(identity: string | null): string {
  return `usage-v2:openai-sharing:${identity ?? "default"}`;
}

function documentKey(tab: number, document: string): string {
  return `${tab}:${document}`;
}

function googleAuthUser(value: unknown): string | null {
  return typeof value === "string" && /^\d{1,3}$/.test(value) ? value : null;
}

function urlApiKey(value: string): string | null {
  try {
    const keys = new URL(value).searchParams.getAll("key");
    return keys.length === 1 ? googleApiKey(keys[0]) : null;
  } catch {
    return null;
  }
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
  if (details.method !== "POST" || details.tabId < 0 || details.frameId < 0 ||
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
  return {
    url: recipe.url,
    method: recipe.method,
    contentType: recipe.contentType,
    requestBody: recipe.requestBody,
    authUser: recipe.authUser,
  };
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

async function googleTabAccount(tabId: number): Promise<string | null> {
  const tab = await chrome.tabs.get(tabId).catch(() => null);
  const pageUrl = billingPageUrl(tab?.url);
  if (!tab || tab.incognito || !pageUrl || classifyPageUrl(pageUrl) !== "google-cloud-billing") return null;
  return pageIdentity(pageUrl);
}

function observeGoogleRequest(details: chrome.webRequest.RequestDetails): void {
  const headers = {
    xGoogApiKey: googleApiKey(header(details, "x-goog-api-key")) ?? urlApiKey(details.url),
    xGoogAuthUser: googleAuthUser(header(details, "x-goog-authuser")),
  };
  const contentType = header(details, "content-type");
  const requestBody = googleRequestBodies.get(details.requestId);
  googleRequestBodies.delete(details.requestId);
  const recipe = sanitizeRecipe({
    provider: "google-cloud-billing",
    method: details.method,
    url: details.url,
    contentType,
    requestBody,
    authUser: headers.xGoogAuthUser,
  });
  if (!recipe?.identityHint) {
    if (!isGoogleFreeTrialGraphqlEndpoint(details.url, details.method)) return;
    const generation = ++googleHeaderGeneration;
    remember(observedGoogleRequests, details.requestId, {
      kind: "pending-account",
      url: details.url,
      tabId: details.tabId,
      frameId: details.frameId,
      documentId: details.documentId,
      method: details.method,
      contentType,
      requestBody,
      headers,
      generation,
      time: performance.now(),
      startAccount: googleTabAccount(details.tabId),
    });
    return;
  }
  const account = recipe.identityHint;
  const saved = googleRecipe(recipe);
  const generation = ++googleHeaderGeneration;
  if (details.documentId) {
    const key = googleObservationKey(details.tabId, details.documentId, account, saved);
    remember(googleRequests, key, { time: performance.now(), headers, requestId: details.requestId, generation });
  }
  remember(latestGoogleRequests, `${account}:${googleRequestKey(saved)}`, generation);
  remember(observedGoogleRequests, details.requestId, {
    kind: "resolved",
    url: details.url,
    tabId: details.tabId,
    frameId: details.frameId,
    documentId: details.documentId,
    account,
    recipe: saved,
    headers,
    generation,
  });
  updateStorage(() => replaceGoogleHeaders(details.tabId, account, saved, headers)).catch(discardGoogleHeaders);
}

function observeRequest(details: chrome.webRequest.RequestDetails): void {
  if (details.tabId < 0 || details.frameId < 0) return;
  if (details.initiator === GOOGLE_ORIGIN) {
    observeGoogleRequest(details);
    return;
  }
  if (details.frameId !== 0 || details.initiator !== OPENAI_PAGE_ORIGIN) return;
  if (safeOrigin(details.url) === OPENAI_API) {
    const bearer = bearerHeader(header(details, "authorization"));
    if (bearer) updateStorage(() => recordObservedOpenAiBearer(details.tabId, bearer)).catch(() => {});
  }
  if (!details.documentId || details.method !== "GET" || !isOpenAiCreditGrantsUrl(details.url)) return;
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
  const tab = await chrome.tabs.get(details.tabId).catch(() => null);
  const pageUrl = billingPageUrl(tab?.url);
  if (!tab || tab.incognito || !pageUrl || classifyPageUrl(pageUrl) !== "openai-platform") return;
  const pageOrg = pageIdentity(pageUrl);
  if (pageOrg && request.identity && pageOrg !== request.identity) return;
  if (request.identity && details.documentId) {
    remember(openAiOrganizations, documentKey(details.tabId, details.documentId), request.identity);
  }
  startPassive("openai-platform", request.identity ?? pageOrg);
}

function recordLatestGoogleGeneration(account: string, saved: GoogleRecipe, generation: number): void {
  const latestKey = `${account}:${googleRequestKey(saved)}`;
  if (generation > (latestGoogleRequests.get(latestKey) ?? 0)) {
    remember(latestGoogleRequests, latestKey, generation);
  }
}

async function completeGoogleRequest(details: chrome.webRequest.CompletedDetails): Promise<void> {
  const observed = observedGoogleRequests.get(details.requestId);
  observedGoogleRequests.delete(details.requestId);
  if (!observed || observed.url !== details.url || observed.tabId !== details.tabId ||
      observed.frameId !== details.frameId || observed.documentId !== details.documentId ||
      details.statusCode < 200 || details.statusCode >= 300) return;
  const tab = await chrome.tabs.get(details.tabId).catch(() => null);
  const pageUrl = billingPageUrl(tab?.url);
  if (!tab || tab.incognito || !pageUrl || classifyPageUrl(pageUrl) !== "google-cloud-billing") return;
  const pageAccount = pageIdentity(pageUrl);
  if (observed.kind === "resolved") {
    if (pageAccount && pageAccount !== observed.account) return;
    await updateStorage(() => persistGoogleObservation(observed.account, observed.recipe, observed.headers, observed.generation));
    return;
  }
  if (!pageAccount) return;
  const startAccount = await observed.startAccount;
  if (startAccount !== pageAccount) return;
  const recipe = sanitizeRecipe({
    provider: "google-cloud-billing",
    identityHint: pageAccount,
    url: observed.url,
    method: observed.method,
    contentType: observed.contentType,
    requestBody: observed.requestBody,
    authUser: observed.headers.xGoogAuthUser,
  });
  if (!recipe?.identityHint) return;
  const saved = googleRecipe(recipe);
  recordLatestGoogleGeneration(pageAccount, saved, observed.generation);
  if (observed.documentId) {
    const obsKey = googleObservationKey(observed.tabId, observed.documentId, pageAccount, saved);
    const current = googleRequests.get(obsKey);
    if (!current || observed.generation > current.generation) {
      remember(googleRequests, obsKey, {
        time: observed.time,
        headers: observed.headers,
        requestId: details.requestId,
        generation: observed.generation,
      });
    }
  }
  await updateStorage(() => persistGoogleObservation(pageAccount, saved, observed.headers, observed.generation));
}

function forgetRequest({ requestId }: chrome.webRequest.RequestDetails): void {
  openAiRequests.delete(requestId);
  googleRequestBodies.delete(requestId);
  observedGoogleRequests.delete(requestId);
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

async function matchingPendingGoogleObservation(
  recipe: RequestRecipe, tab: number, document: string, identity: string, pageAccount: string | null,
): Promise<SeenGoogleRequest | null> {
  if (pageAccount === null || identity !== pageAccount) return null;
  const targetKey = googleRequestKey(recipe);
  const now = performance.now();
  let best: { entry: Extract<ObservedGoogleRequest, { kind: "pending-account" }>; requestId: string } | null = null;
  let maxPendingGeneration = 0;
  for (const [requestId, observed] of observedGoogleRequests) {
    if (observed.kind !== "pending-account" || observed.tabId !== tab || now - observed.time > OBSERVATION_MAX_AGE_MS) continue;
    const sanitized = sanitizeRecipe({
      provider: "google-cloud-billing",
      identityHint: identity,
      url: observed.url,
      method: observed.method,
      contentType: observed.contentType,
      requestBody: observed.requestBody,
      authUser: observed.headers.xGoogAuthUser,
    });
    if (!sanitized || googleRequestKey(sanitized) !== targetKey) continue;
    if ((await observed.startAccount) !== identity) continue;
    if (observed.generation > maxPendingGeneration) maxPendingGeneration = observed.generation;
    if (observed.documentId === document && (!best || observed.generation > best.entry.generation)) {
      best = { entry: observed, requestId };
    }
  }
  if (!best) return null;
  const latest = latestGoogleRequests.get(`${identity}:${targetKey}`) ?? 0;
  if (best.entry.generation < latest || best.entry.generation < maxPendingGeneration) return null;
  return {
    time: best.entry.time,
    headers: best.entry.headers,
    requestId: best.requestId,
    generation: best.entry.generation,
  };
}

async function matchingGoogleObservation(
  recipe: RequestRecipe, tab: number, document: string, verifiedTabAccount: string | null,
): Promise<GoogleHeaders | null> {
  const identity = recipe.identityHint;
  if (!identity) return null;
  const saved = googleRecipe(recipe);
  const latest = latestGoogleRequests.get(`${identity}:${googleRequestKey(saved)}`);
  const recorded = googleRequests.get(googleObservationKey(tab, document, identity, saved));
  const observed = recorded
    ? (recorded.generation === latest && performance.now() - recorded.time <= OBSERVATION_MAX_AGE_MS ? recorded : null)
    : await matchingPendingGoogleObservation(recipe, tab, document, identity, verifiedTabAccount);
  if (!observed) return null;
  const allowedAuthUser = observed.headers.xGoogAuthUser ?? new URL(recipe.url).searchParams.get("authuser");
  if (recipe.authUser && recipe.authUser !== allowedAuthUser) return null;
  if (!recorded) recordLatestGoogleGeneration(identity, saved, observed.generation);
  return observed.headers;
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

async function commitGoogleUpdates(
  accounts: Map<string, Map<string, [GoogleRecipe, GoogleHeaders]>>,
  existingState?: GoogleReplayState,
): Promise<void> {
  const state = existingState ?? await googleReplayState();
  for (const [identity, updates] of accounts) mergeGoogleRecipes(state, identity, updates);
  const retained = [...state.recipes.entries()].slice(-GOOGLE_ACCOUNT_LIMIT);
  await chrome.storage.session.set({ [GOOGLE_HEADERS_KEY]: Object.fromEntries(retained.map(([identity]) => [identity, state.headers[identity]])) });
  await chrome.storage.local.set({ [GOOGLE_RECIPES_KEY]: Object.fromEntries(retained) });
  for (const identity of accounts.keys()) startPassive("google-cloud-billing", identity, true);
}

async function persistGoogleObservation(
  account: string, recipe: GoogleRecipe, headers: GoogleHeaders, generation: number,
): Promise<void> {
  const state = await googleReplayState();
  const key = googleRequestKey(recipe);
  const latest = latestGoogleRequests.get(`${account}:${key}`);
  const existingRecipe = state.recipes.get(account)?.find((retained) => googleRequestKey(retained) === key);
  if (latest !== undefined && latest !== generation && existingRecipe) return;
  const existing = asRecord(asRecord(state.headers[account])?.[key]);
  const effectiveHeaders: GoogleHeaders = latest === undefined || latest === generation
    ? headers
    : existing
      ? { xGoogApiKey: googleApiKey(existing.xGoogApiKey), xGoogAuthUser: googleAuthUser(existing.xGoogAuthUser) }
      : { xGoogApiKey: null, xGoogAuthUser: null };
  const accounts = new Map<string, Map<string, [GoogleRecipe, GoogleHeaders]>>([
    [account, new Map<string, [GoogleRecipe, GoogleHeaders]>([[key, [recipe, effectiveHeaders]]])],
  ]);
  await commitGoogleUpdates(accounts, state);
}

async function saveGoogleRecipes(
  recipes: RequestRecipe[], pageAccount: string | null, verifiedTabAccount: string | null, tab: number, document: string,
): Promise<void> {
  const liveTab = await chrome.tabs.get(tab).catch(() => null);
  const livePage = billingPageUrl(liveTab?.url);
  if (!liveTab || liveTab.incognito || !livePage || classifyPageUrl(livePage) !== "google-cloud-billing") return;
  const liveTabAccount = pageIdentity(livePage);
  if (verifiedTabAccount && liveTabAccount && verifiedTabAccount !== liveTabAccount) return;
  const trustedTabAccount = verifiedTabAccount !== null && liveTabAccount === verifiedTabAccount ? verifiedTabAccount : null;

  const accounts = new Map<string, Map<string, [GoogleRecipe, GoogleHeaders]>>();
  for (const recipe of recipes) {
    const account = recipe.identityHint;
    if (!account || pageAccount && pageAccount !== account) continue;
    if (isGoogleFreeTrialGraphqlEndpoint(recipe.url, recipe.method) &&
        (trustedTabAccount === null || account !== trustedTabAccount)) continue;
    const observed = await matchingGoogleObservation(recipe, tab, document, trustedTabAccount);
    if (!observed) continue;
    const updates = accounts.get(account) ?? new Map<string, [GoogleRecipe, GoogleHeaders]>();
    const saved = { ...googleRecipe(recipe), authUser: recipe.authUser ?? observed.xGoogAuthUser };
    updates.set(googleRequestKey(saved), [saved, observed]);
    accounts.set(account, updates);
  }
  if (!accounts.size) return;
  await commitGoogleUpdates(accounts);
}

async function handleOpenAiHint(recipes: RequestRecipe[], pageAccount: string | null, tab: number, document: string): Promise<void> {
  const identity = pageAccount ?? openAiOrganizations.get(documentKey(tab, document)) ?? null;
  recipes.reverse();
  const sharing = recipes.find((recipe) => !recipe.identityHint || recipe.identityHint === identity);
  if (sharing) await chrome.storage.local.set({ [sharingKey(identity)]: sharing.url });
  startPassive("openai-platform", identity, Boolean(sharing));
}

function handlePassive(message: Record<string, unknown>, sender: chrome.runtime.MessageSender): void {
  const tab = sender.tab?.id;
  const document = sender.documentId;
  if (sender.id !== chrome.runtime.id || sender.frameId === undefined || sender.frameId < 0 ||
      tab === undefined || tab < 0 || sender.tab?.incognito || !document) return;
  const pageUrl = billingPageUrl(message.pageUrl);
  if (!pageUrl || billingPageUrl(sender.url) !== pageUrl || !Array.isArray(message.recipes)) return;
  const provider = classifyPageUrl(pageUrl);
  if (!provider) return;
  if (provider === "openai-platform" && sender.frameId !== 0) return;
  const verifiedTabPage = sender.tab?.url !== undefined ? billingPageUrl(sender.tab.url) : (sender.frameId === 0 ? pageUrl : null);
  if (provider === "google-cloud-billing" && (!verifiedTabPage || classifyPageUrl(verifiedTabPage) !== "google-cloud-billing")) return;
  const verifiedTabAccount = verifiedTabPage ? pageIdentity(verifiedTabPage) : null;
  const frameAccount = pageIdentity(pageUrl);
  if (provider === "google-cloud-billing" && sender.frameId !== 0 &&
      verifiedTabAccount && frameAccount && verifiedTabAccount !== frameAccount) return;
  const recipes = message.recipes.slice(-32).flatMap((entry: unknown) => {
    const recipe = sanitizeRecipe(entry);
    return recipe?.provider === provider ? [recipe] : [];
  });
  const account = frameAccount ?? verifiedTabAccount;
  updateStorage(() => provider === "openai-platform"
    ? handleOpenAiHint(recipes, account, tab, document)
    : saveGoogleRecipes(recipes, account, verifiedTabAccount, tab, document)).catch(() => {});
}

function handleOpenAiSession(message: Record<string, unknown>, sender: chrome.runtime.MessageSender): void {
  const tab = sender.tab?.id;
  if (sender.id !== chrome.runtime.id || sender.frameId !== 0 || tab === undefined || tab < 0 ||
      sender.tab?.incognito || safeOrigin(sender.url) !== OPENAI_PAGE_ORIGIN) return;
  if (message.accessToken === null) {
    updateStorage(() => clearOpenAiBearer()).catch(() => {});
    return;
  }
  if (typeof message.accessToken !== "string") return;
  const bearer = bearerHeader(`Bearer ${message.accessToken}`);
  if (!bearer) return;
  updateStorage(() => storeOpenAiBearerWithCookies(bearer)).catch(() => {});
}

function handleRuntimeMessage(value: unknown, sender: chrome.runtime.MessageSender): void {
  const message = asRecord(value);
  if (!message) return;
  if (message.source === OPENAI_SESSION_SOURCE) {
    handleOpenAiSession(message, sender);
    return;
  }
  if (message.source === BRIDGE_SOURCE) handlePassive(message, sender);
}

function isIgnoredOpenAiCookie(name: string): boolean {
  return OPEN_AI_IGNORED_COOKIES.has(name);
}

function invalidateOpenAiSession(): void {
  openAiMeCache = undefined;
  openAiMeInFlight.clear();
  openAiReloadInFlight = undefined;
  openAiReloadCooldownUntil = 0;
  const previous = openAiSessionChanges;
  openAiSessionChanges = new AbortController();
  previous.abort(new BillingFailure("capture_unavailable"));
}

function observeCookieChange({ cookie }: { cookie: chrome.cookies.Cookie }): void {
  if (isIgnoredOpenAiCookie(cookie.name)) return;
  const domain = cookie.domain?.replace(/^\./, "");
  const page = new URL(OPENAI_PAGE_ORIGIN);
  if (!domain || page.hostname !== domain && !page.hostname.endsWith("." + domain)) return;
  const path = cookie.path ?? "/";
  if (page.pathname !== path && !page.pathname.startsWith(path.endsWith("/") ? path : path + "/")) return;
  invalidateOpenAiSession();
}

async function openAiCookieFingerprint(): Promise<string> {
  const cookies = (await chrome.cookies.getAll({ url: OPENAI_PAGE_ORIGIN }))
    .filter((cookie) => !isIgnoredOpenAiCookie(cookie.name));
  if (!cookies.length) return "";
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

function notifyOpenAiBearerWaiters(bearer: string): void {
  for (const waiter of openAiBearerWaiters) {
    if (bearer !== waiter.failedBearer) {
      openAiBearerWaiters.delete(waiter);
      waiter.resolve(bearer);
    }
  }
}

async function storeOpenAiBearer(value: string, cookies: string, invalidateOnChange: boolean): Promise<void> {
  const stored = storedBearer((await chrome.storage.session.get(OPENAI_BEARER_KEY))[OPENAI_BEARER_KEY]);
  if (stored?.value === value && stored.cookies === cookies) {
    notifyOpenAiBearerWaiters(value);
    return;
  }
  if (invalidateOnChange && stored && stored.cookies !== cookies) invalidateOpenAiSession();
  else if (openAiMeCache && (stored?.value !== value || openAiMeCache.bearer !== value)) openAiMeCache = undefined;
  await chrome.storage.session.set({ [OPENAI_BEARER_KEY]: { value, cookies } });
  notifyOpenAiBearerWaiters(value);
}

async function storeOpenAiBearerWithCookies(value: string): Promise<void> {
  const cookies = await openAiCookieFingerprint();
  await storeOpenAiBearer(value, cookies, true);
}

async function recordObservedOpenAiBearer(tabId: number, bearer: string): Promise<void> {
  const tab = await chrome.tabs.get(tabId).catch(() => null);
  if (!tab || tab.incognito || safeOrigin(tab.url) !== OPENAI_PAGE_ORIGIN) return;
  await storeOpenAiBearerWithCookies(bearer);
}

async function clearOpenAiBearer(): Promise<void> {
  invalidateOpenAiSession();
  await chrome.storage.session.remove(OPENAI_BEARER_KEY);
}

async function forgetBearer(bearer: CachedBearer): Promise<void> {
  if (openAiMeCache?.bearer === bearer.value) openAiMeCache = undefined;
  await updateStorage(async () => {
    const stored = storedBearer((await chrome.storage.session.get(OPENAI_BEARER_KEY))[OPENAI_BEARER_KEY]);
    if (stored?.value === bearer.value && stored.cookies === bearer.cookies) {
      await chrome.storage.session.remove(OPENAI_BEARER_KEY);
    }
  });
}

function readOpenAiOnboardTokenFromPage(): string | null {
  try {
    if (window !== window.top || window.location.origin !== "https://platform.openai.com") return null;
    const raw = window.localStorage.getItem("oai-auth:onboard");
    if (!raw) return null;
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return null;
    if ("tokenType" in parsed && parsed.tokenType !== undefined &&
        (typeof parsed.tokenType !== "string" || parsed.tokenType.toLowerCase() !== "bearer")) {
      return null;
    }
    return "accessToken" in parsed && typeof parsed.accessToken === "string" ? parsed.accessToken : null;
  } catch {
    return null;
  }
}

function tabQueryBudgetMs(deadlineAt: number): number {
  return Math.min(OPENAI_TAB_QUERY_TIMEOUT_MS, Math.max(0, Math.floor(deadlineAt - performance.now())));
}

function openAiReloadBudgetMs(deadlineAt: number): number {
  return Math.min(OPENAI_RELOAD_WAIT_MS, Math.max(0, Math.floor(deadlineAt - performance.now() - OPENAI_RETRY_RESERVE_MS)));
}

async function sendOpenAiQuery(
  tabId: number,
  signal: AbortSignal,
  deadlineAt: number,
): Promise<{ replied: boolean; bearer: string | null }> {
  const send = chrome.tabs?.sendMessage;
  const budgetMs = tabQueryBudgetMs(deadlineAt);
  if (!send || budgetMs <= 0) return { replied: false, bearer: null };
  const timeout = AbortSignal.timeout(budgetMs);
  try {
    const reply = await untilAbort(
      send(tabId, { source: OPENAI_SESSION_QUERY_SOURCE }, { frameId: 0 }),
      AbortSignal.any([signal, timeout]),
    );
    const record = asRecord(reply);
    if (record?.source !== OPENAI_SESSION_SOURCE) return { replied: false, bearer: null };
    if (typeof record.accessToken !== "string") return { replied: true, bearer: null };
    return { replied: true, bearer: bearerHeader(`Bearer ${record.accessToken}`) };
  } catch {
    signal.throwIfAborted();
    return { replied: false, bearer: null };
  }
}

async function executeOpenAiRead(tabId: number, signal: AbortSignal, deadlineAt: number): Promise<string | null> {
  const execute = chrome.scripting?.executeScript;
  const budgetMs = tabQueryBudgetMs(deadlineAt);
  if (!execute || budgetMs <= 0) return null;
  const timeout = AbortSignal.timeout(budgetMs);
  try {
    const results = await untilAbort(
      execute({ target: { tabId, frameIds: [0] }, func: readOpenAiOnboardTokenFromPage }),
      AbortSignal.any([signal, timeout]),
    );
    const token = results?.[0]?.result;
    return typeof token === "string" ? bearerHeader(`Bearer ${token}`) : null;
  } catch {
    signal.throwIfAborted();
    return null;
  }
}

function isOpenAiBillingTab(tab: chrome.tabs.Tab): tab is chrome.tabs.Tab & { id: number } {
  return typeof tab.id === "number" && tab.id >= 0 && !tab.incognito &&
    classifyPageUrl(billingPageUrl(tab.url) ?? "") === "openai-platform";
}

async function readStoredFreshOpenAiBearer(failedBearer: string): Promise<string | null> {
  const stored = storedBearer((await chrome.storage.session.get(OPENAI_BEARER_KEY))[OPENAI_BEARER_KEY]);
  if (!stored || stored.value === failedBearer) return null;
  const cookies = await openAiCookieFingerprint();
  return stored.cookies === cookies ? stored.value : null;
}

function waitForFreshOpenAiBearer(failedBearer: string, signal: AbortSignal, waitBudgetMs: number): Promise<string | null> {
  if (signal.aborted) return Promise.reject(signal.reason);
  if (waitBudgetMs <= 0) return Promise.resolve(null);
  return new Promise<string | null>((resolve, reject) => {
    const cleanup = () => {
      clearTimeout(timer);
      signal.removeEventListener("abort", onAbort);
      openAiBearerWaiters.delete(waiter);
    };
    const waiter: OpenAiBearerWaiter = {
      failedBearer,
      resolve(bearer) {
        cleanup();
        resolve(bearer);
      },
    };
    const onAbort = () => {
      cleanup();
      reject(signal.reason);
    };
    const timer = setTimeout(() => {
      cleanup();
      resolve(null);
    }, waitBudgetMs);
    openAiBearerWaiters.add(waiter);
    signal.addEventListener("abort", onAbort, { once: true });
  });
}

async function queryOpenAiTabBearer(tabId: number, signal: AbortSignal, deadlineAt: number): Promise<string | null> {
  const sent = await sendOpenAiQuery(tabId, signal, deadlineAt);
  if (sent.bearer) return sent.bearer;
  return sent.replied ? null : executeOpenAiRead(tabId, signal, deadlineAt);
}

async function performOpenAiReload(
  failedBearer: string,
  billingTabs: Array<chrome.tabs.Tab & { id: number }>,
  reload: (tabId: number) => Promise<void>,
  signal: AbortSignal,
  waitBudgetMs: number,
  deadlineAt: number,
): Promise<string | null> {
  const billingTab = billingTabs[0];
  if (!billingTab || waitBudgetMs <= 0) return null;
  let reloadThrew = false;
  const reloadController = new AbortController();
  const reloadSignal = AbortSignal.any([signal, reloadController.signal]);
  const waiterPromise = waitForFreshOpenAiBearer(failedBearer, reloadSignal, waitBudgetMs);
  const abortOnReloadError = (error: unknown) => {
    reloadThrew = true;
    reloadController.abort(error);
  };
  void (async () => {
    await reload(billingTab.id);
  })().catch(abortOnReloadError);
  const waited = await waiterPromise.catch((error: unknown) => {
    signal.throwIfAborted();
    if (reloadThrew) return null;
    throw error;
  });
  if (waited) return waited;
  if (reloadThrew) return null;
  await untilAbort(storageQueue, signal);
  signal.throwIfAborted();
  const fromStorage = await readStoredFreshOpenAiBearer(failedBearer);
  if (fromStorage) return fromStorage;
  for (const tab of billingTabs) {
    signal.throwIfAborted();
    if (tabQueryBudgetMs(deadlineAt) <= 0) break;
    const bearer = await queryOpenAiTabBearer(tab.id, signal, deadlineAt);
    if (bearer && bearer !== failedBearer) return bearer;
  }
  return null;
}

function activeOpenAiReload(): OpenAiReloadInFlight | undefined {
  if (!openAiReloadInFlight) return undefined;
  if (
    openAiReloadInFlight.controller.signal.aborted ||
    openAiReloadInFlight.sessionSignal.aborted ||
    openAiReloadInFlight.sessionSignal !== openAiSessionChanges.signal
  ) {
    openAiReloadInFlight = undefined;
    return undefined;
  }
  return openAiReloadInFlight;
}

async function reloadOpenAiBillingTabForBearer(
  failedBearer: string,
  candidates: Array<chrome.tabs.Tab & { id: number }>,
  signal: AbortSignal,
  deadlineAt = performance.now() + REFRESH_TIMEOUT_MS,
): Promise<string | null> {
  signal.throwIfAborted();
  const billingTabs = candidates.filter(isOpenAiBillingTab);
  const reload = chrome.tabs?.reload;
  let entry = activeOpenAiReload();
  if (!entry) {
    await untilAbort(storageQueue, signal);
    signal.throwIfAborted();
    const stored = await readStoredFreshOpenAiBearer(failedBearer);
    if (stored) return stored;
    signal.throwIfAborted();
    entry = activeOpenAiReload();
  }
  if (!entry) {
    if (!billingTabs.length || !reload) return null;
    if (performance.now() < openAiReloadCooldownUntil) {
      await untilAbort(storageQueue, signal);
      signal.throwIfAborted();
      return await readStoredFreshOpenAiBearer(failedBearer);
    }
    const waitBudgetMs = openAiReloadBudgetMs(deadlineAt);
    if (waitBudgetMs <= 0) return null;
    openAiReloadCooldownUntil = performance.now() + OPENAI_RELOAD_COOLDOWN_MS;
    const controller = new AbortController();
    const callers = new Set<AbortController>();
    const sessionSignal = openAiSessionChanges.signal;
    let createdEntry: OpenAiReloadInFlight | undefined;
    const promise = performOpenAiReload(
      failedBearer,
      billingTabs,
      reload,
      AbortSignal.any([sessionSignal, controller.signal]),
      waitBudgetMs,
      deadlineAt,
    ).then(
      (value) => {
        if (createdEntry) createdEntry.settled = true;
        return value;
      },
      (error: unknown) => {
        if (createdEntry) createdEntry.settled = true;
        throw error;
      },
    ).finally(() => {
      if (createdEntry && openAiReloadInFlight === createdEntry) {
        openAiReloadInFlight = undefined;
      }
    });
    promise.catch(() => {});
    createdEntry = { promise, callers, controller, sessionSignal, settled: false };
    entry = createdEntry;
    openAiReloadInFlight = entry;
  }
  const caller = new AbortController();
  entry.callers.add(caller);
  const currentEntry = entry;
  const onCallerAbort = () => {
    caller.abort(signal.reason);
    currentEntry.callers.delete(caller);
    if (!currentEntry.callers.size && !currentEntry.settled) {
      if (openAiReloadInFlight === currentEntry) openAiReloadInFlight = undefined;
      openAiReloadCooldownUntil = 0;
      currentEntry.controller.abort(signal.reason);
    }
  };
  if (signal.aborted) onCallerAbort();
  else signal.addEventListener("abort", onCallerAbort, { once: true });
  try {
    const resolved = await untilAbort(currentEntry.promise, caller.signal);
    return resolved && resolved !== failedBearer ? resolved : null;
  } finally {
    signal.removeEventListener("abort", onCallerAbort);
    currentEntry.callers.delete(caller);
  }
}

async function discoverOpenAiTabBearer(
  signal: AbortSignal,
  failedBearer?: string,
  deadlineAt = performance.now() + REFRESH_TIMEOUT_MS,
): Promise<string | null> {
  const query = chrome.tabs?.query;
  const budgetMs = tabQueryBudgetMs(deadlineAt);
  if (!query || budgetMs <= 0) return null;
  const timeout = AbortSignal.timeout(budgetMs);
  let tabs: chrome.tabs.Tab[];
  try {
    tabs = await untilAbort(query({ url: `${OPENAI_PAGE_ORIGIN}/*` }), AbortSignal.any([signal, timeout]));
  } catch {
    signal.throwIfAborted();
    return null;
  }
  const candidates = tabs
    .filter((tab): tab is chrome.tabs.Tab & { id: number } =>
      typeof tab.id === "number" && tab.id >= 0 && !tab.incognito && safeOrigin(tab.url) === OPENAI_PAGE_ORIGIN)
    .sort((a, b) => Number(Boolean(b.active)) - Number(Boolean(a.active)));
  for (const tab of candidates) {
    signal.throwIfAborted();
    const bearer = await queryOpenAiTabBearer(tab.id, signal, deadlineAt);
    if (bearer && (failedBearer === undefined || bearer !== failedBearer)) return bearer;
  }
  if (failedBearer !== undefined) {
    return await reloadOpenAiBillingTabForBearer(failedBearer, candidates, signal, deadlineAt);
  }
  return null;
}

async function sessionBearer(
  signal: AbortSignal,
  renew = false,
  failedBearer?: string,
  deadlineAt = performance.now() + REFRESH_TIMEOUT_MS,
): Promise<SessionBearer | null> {
  const sessionSignal = openAiSessionChanges.signal;
  const combined = AbortSignal.any([signal, sessionSignal]);
  const cached = storedBearer((await chrome.storage.session.get(OPENAI_BEARER_KEY))[OPENAI_BEARER_KEY]);
  const cookies = await openAiCookieFingerprint();
  combined.throwIfAborted();
  if (cached && cached.cookies === cookies && (!renew || (failedBearer !== undefined && cached.value !== failedBearer))) {
    return { ...cached, sessionSignal };
  }
  if (cached && cached.cookies !== cookies) await forgetBearer(cached);
  const value = await discoverOpenAiTabBearer(combined, failedBearer, deadlineAt);
  if (!value) return null;
  const after = await openAiCookieFingerprint();
  combined.throwIfAborted();
  if (after !== cookies) throw new BillingFailure("capture_unavailable");
  const bearer = { value, cookies };
  await updateStorage(async () => {
    combined.throwIfAborted();
    if (renew) {
      const current = storedBearer((await chrome.storage.session.get(OPENAI_BEARER_KEY))[OPENAI_BEARER_KEY]);
      if (current?.cookies === cookies && failedBearer !== undefined && current.value !== failedBearer && current.value !== value) {
        bearer.value = current.value;
        return;
      }
    }
    await storeOpenAiBearer(value, cookies, false);
  });
  combined.throwIfAborted();
  return { ...bearer, sessionSignal };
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
      originRule(1, GOOGLE_ORIGIN, String.raw`^https://(console\.cloud\.google\.com/m/billing/|cloudbilling\.clients6\.google\.com/|cloudconsole-pa\.clients6\.google\.com/)`),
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
  if (response.ok) return null;
  const code = httpErrorCode(response.status);
  const retryAfterSeconds = response.status === 429
    ? parseRetryAfterSeconds(response.headers.get("Retry-After"))
    : undefined;
  return {
    status: "error",
    code,
    httpStatus: response.status,
    ...(retryAfterSeconds !== undefined ? { retryAfterSeconds } : {}),
  };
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

function parseOpenAiMeOrganizations(data: Record<string, unknown>): OpenAiMeResult {
  const members = new Set<string>();
  const defaults = new Set<string>();
  const activeOrg = normalizeIdentity("openai-platform", data.active_org_id);
  const defaultOrgField = normalizeIdentity("openai-platform", data.default_org);
  if (activeOrg) members.add(activeOrg);
  if (defaultOrgField) members.add(defaultOrgField);
  for (const entry of openAiOrganizationEntries(data)) {
    const organization = asRecord(entry);
    const identity = normalizeIdentity("openai-platform", organization?.id ?? organization?.organization_id);
    if (!identity) continue;
    members.add(identity);
    if (organization?.is_default === true) defaults.add(identity);
  }
  const direct = activeOrg ?? defaultOrgField;
  const candidates = defaults.size ? defaults : members;
  const defaultOrg = direct ?? (candidates.size === 1 ? candidates.values().next().value ?? null : null);
  return { defaultOrg, memberOrgs: members };
}

async function fetchOpenAiMe(bearer: SessionBearer, signal: AbortSignal): Promise<OpenAiMeOutcome> {
  signal.throwIfAborted();
  if (openAiMeCache?.bearer === bearer.value) {
    return { status: "me", ...openAiMeCache.value };
  }
  let entry = openAiMeInFlight.get(bearer.value);
  if (entry && (entry.controller.signal.aborted || entry.sessionSignal.aborted || entry.sessionSignal !== bearer.sessionSignal)) {
    openAiMeInFlight.delete(bearer.value);
    entry = undefined;
  }
  if (!entry) {
    const controller = new AbortController();
    const callers = new Set<AbortController>();
    const sessionSignal = bearer.sessionSignal;
    let createdEntry: OpenAiMeInFlight | undefined;
    const promise = fetchWithTimeout(
      OPENAI_ME,
      { headers: { Authorization: bearer.value } },
      AbortSignal.any([sessionSignal, controller.signal]),
      async (response): Promise<OpenAiMeOutcome> => {
        const failure = httpFailure(response);
        if (failure) {
          response.body?.cancel().catch(() => {});
          return failure;
        }
        const text = await readResponseText(response);
        const data = text && readJsonObject(text);
        const parsed = data ? parseOpenAiMeOrganizations(data) : null;
        if (!parsed || !parsed.memberOrgs.size) return { status: "error", code: "parse" };
        if (!sessionSignal.aborted) openAiMeCache = { bearer: bearer.value, value: parsed };
        return { status: "me", ...parsed };
      },
    ).finally(() => {
      if (createdEntry && openAiMeInFlight.get(bearer.value) === createdEntry) {
        openAiMeInFlight.delete(bearer.value);
      }
    });
    createdEntry = { promise, callers, controller, sessionSignal };
    entry = createdEntry;
    openAiMeInFlight.set(bearer.value, entry);
  }
  const caller = new AbortController();
  entry.callers.add(caller);
  const currentEntry = entry;
  const onCallerAbort = () => {
    caller.abort(signal.reason);
    currentEntry.callers.delete(caller);
    if (!currentEntry.callers.size) {
      if (openAiMeInFlight.get(bearer.value) === currentEntry) openAiMeInFlight.delete(bearer.value);
      currentEntry.controller.abort(signal.reason);
    }
  };
  if (signal.aborted) onCallerAbort();
  else signal.addEventListener("abort", onCallerAbort, { once: true });
  try {
    return await untilAbort(currentEntry.promise, caller.signal);
  } finally {
    signal.removeEventListener("abort", onCallerAbort);
    currentEntry.callers.delete(caller);
  }
}

async function resolveOpenAiOrganization(bearer: SessionBearer, signal: AbortSignal) {
  const me = await fetchOpenAiMe(bearer, signal);
  if (me.status !== "me") return me;
  return me.defaultOrg ? { status: "identity" as const, identity: me.defaultOrg } : { status: "error" as const, code: "parse" as const };
}

interface BillingCapture {
  status: "captured";
  identity: string;
  pageUrl: string;
  responses: ObservedResponse[];
}

type OpenAiAttempt = BillingCapture | ReplayFailure | { status: "identity_mismatch" };

async function openAiAttempt(input: string | null, bearer: SessionBearer, signal: AbortSignal): Promise<OpenAiAttempt> {
  let identity = input;
  if (!identity) {
    const organization = await resolveOpenAiOrganization(bearer, signal);
    if (organization.status !== "identity") return organization;
    identity = organization.identity;
  }
  const headers = { Authorization: bearer.value, "OpenAI-Organization": identity };
  const optional = new AbortController();
  const sharingSignal = AbortSignal.any([signal, optional.signal]);
  const sharing = sharingUrl(identity)
    .then((url) => fetchBilling(url, { headers }, "openai-platform", identity, sharingSignal))
    .catch(() => null);
  try {
    const grants = await fetchBilling(OPENAI_GRANTS, { headers }, "openai-platform", identity, signal);
    if (grants.status !== "observed") {
      if (input && grants.status === "error" && (grants.httpStatus === 403 || grants.httpStatus === 404)) {
        let me: OpenAiMeOutcome;
        try {
          me = await fetchOpenAiMe(bearer, signal);
        } catch {
          signal.throwIfAborted();
          return { status: "error", code: grants.code };
        }
        if (me.status === "me") {
          return me.memberOrgs.size > 0 && !me.memberOrgs.has(identity)
            ? { status: "identity_mismatch" }
            : { status: "error", code: grants.code };
        }
        if (me.status === "unauthorized" || me.status === "redirected") return me;
      }
      return grants;
    }
    const offer = await sharing;
    const responses = offer?.status === "observed" ? [offer.response, grants.response] : [grants.response];
    return { status: "captured", identity, pageUrl: OPENAI_BILLING, responses };
  } finally {
    optional.abort();
  }
}

async function refreshOpenAi(
  identity: string | null,
  observedAtMs: number,
  signal: AbortSignal,
  deadlineAt = performance.now() + REFRESH_TIMEOUT_MS,
): Promise<BillingResult> {
  await ensureBillingRules();
  let bearer = await sessionBearer(signal, false, undefined, deadlineAt);
  if (!bearer) return { status: "not_signed_in" };
  let replay = await openAiAttempt(identity, bearer, AbortSignal.any([signal, bearer.sessionSignal]));
  if (replay.status === "unauthorized") {
    const failedValue = bearer.value;
    await forgetBearer(bearer);
    bearer = await sessionBearer(signal, true, failedValue, deadlineAt);
    if (!bearer) return { status: "not_signed_in" };
    replay = await openAiAttempt(identity, bearer, AbortSignal.any([signal, bearer.sessionSignal]));
    if (replay.status === "unauthorized") await forgetBearer(bearer);
  }
  if (replay.status !== "captured") {
    if (replay.status === "error") {
      return {
        status: "error",
        code: replay.code,
        ...(replay.retryAfterSeconds !== undefined ? { retryAfterSeconds: replay.retryAfterSeconds } : {}),
      };
    }
    if (replay.status === "identity_mismatch") return { status: "identity_mismatch" };
    return { status: "not_signed_in" };
  }
  const cookies = await openAiCookieFingerprint();
  signal.throwIfAborted();
  bearer.sessionSignal.throwIfAborted();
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

async function replayGoogleRecipe(
  recipe: GoogleRecipe, identity: string, authorization: string, storedHeaders: Record<string, unknown> | null, signal: AbortSignal,
): Promise<ReplayResult> {
  const stored = asRecord(storedHeaders?.[googleRequestKey(recipe)]);
  const apiKey = googleApiKey(stored?.xGoogApiKey);
  const authUser = googleAuthUser(stored?.xGoogAuthUser) ?? googleAuthUser(recipe.authUser);
  const headers = new Headers({ Authorization: authorization });
  if (recipe.contentType) headers.set("Content-Type", recipe.contentType);
  if (apiKey) headers.set("X-Goog-Api-Key", apiKey);
  if (authUser) headers.set("X-Goog-AuthUser", authUser);
  let requestUrl = recipe.url;
  const origin = safeOrigin(recipe.url);
  if (apiKey && origin === GOOGLE_CONSOLE_API) {
    const replayUrl = new URL(recipe.url);
    replayUrl.searchParams.set("key", apiKey);
    requestUrl = replayUrl.href;
  }
  const replay = await fetchBilling(requestUrl, { method: recipe.method, headers, body: recipe.requestBody }, "google-cloud-billing", identity, signal);
  if (!apiKey && (origin === GOOGLE_API || origin === GOOGLE_CONSOLE_API) &&
      (replay.status === "unauthorized" || (replay.status === "error" && replay.httpStatus === 403))) {
    return { status: "unauthorized" };
  }
  return replay;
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
      .catch((error: unknown): ReplayResult => ({
        status: "error",
        code: failureCode(error),
        ...(error instanceof BillingFailure && error.retryAfterSeconds !== undefined
          ? { retryAfterSeconds: error.retryAfterSeconds }
          : {}),
      }))));
  const responses = results.flatMap((entry) => entry.status === "observed" ? [entry.response] : []);
  if (responses.length) return { status: "captured", identity, observedAtMs, pageUrl: `${GOOGLE_ORIGIN}/billing/${identity}`, responses };
  if (results.every((entry) => entry.status === "unauthorized" || entry.status === "redirected")) return { status: "not_signed_in" };
  const firstError = results.find((entry) => entry.status === "error");
  return {
    status: "error",
    code: firstError?.code ?? "capture_unavailable",
    ...(firstError?.retryAfterSeconds !== undefined ? { retryAfterSeconds: firstError.retryAfterSeconds } : {}),
  };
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
  const deadlineAt = performance.now() + REFRESH_TIMEOUT_MS;
  const deadline = AbortSignal.timeout(REFRESH_TIMEOUT_MS);
  const signal = AbortSignal.any([deadline, batchSignal]);
  try {
    await untilAbort(storageQueue, signal);
    signal.throwIfAborted();
    if (provider === "openai-platform") return await untilAbort(refreshOpenAi(identity, observedAtMs, signal, deadlineAt), signal);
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

function result(
  target: Target,
  status: RefreshResult["status"],
  code?: RefreshFailure,
  retryAfterSeconds?: number,
): RefreshResult {
  return {
    account_id: target.account_id,
    status,
    ...(code ? { code } : {}),
    ...(status === "error" && code === "rate_limited" && retryAfterSeconds !== undefined
      ? { retry_after_seconds: retryAfterSeconds }
      : {}),
  };
}

async function refreshTarget(current: Connection, requestId: string, target: Target, signal: AbortSignal): Promise<RefreshResult> {
  const identity = normalizeIdentity(target.provider, target.identity);
  if (!identity) return result(target, "identity_mismatch");
  try {
    const billing = await refreshBilling(target.provider, identity, signal, true);
    if (billing.status === "error") return result(target, "error", billing.code, billing.retryAfterSeconds);
    if (billing.status !== "captured") return result(target, billing.status);
    signal.throwIfAborted();
    const capture = makeReplayCapture(target.provider, requestId, billing);
    return capture && post(current, capture) ? result(target, "captured") : result(target, "error", "capture_unavailable");
  } catch (error) {
    return result(
      target,
      "error",
      failureCode(error),
      error instanceof BillingFailure ? error.retryAfterSeconds : undefined,
    );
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
  urls: [`${OPENAI_API}/*`, `${GOOGLE_ORIGIN}/m/billing/*`, `${GOOGLE_API}/*`, `${GOOGLE_CONSOLE_API}/*`],
};
const googleRequestFilter = { urls: [`${GOOGLE_ORIGIN}/m/billing/*`, `${GOOGLE_API}/*`, `${GOOGLE_CONSOLE_API}/*`] };
chrome.webRequest.onBeforeRequest.addListener(observeRequestBody, googleRequestFilter, ["requestBody"]);
chrome.webRequest.onBeforeSendHeaders.addListener(observeRequest, requestFilter, ["requestHeaders", "extraHeaders"]);
chrome.webRequest.onCompleted.addListener((details) => {
  if (openAiRequests.has(details.requestId)) completeOpenAiRequest(details).catch(() => {});
  if (observedGoogleRequests.has(details.requestId)) completeGoogleRequest(details).catch(() => {});
}, requestFilter);
chrome.webRequest.onBeforeRedirect.addListener(forgetRequest, requestFilter);
chrome.webRequest.onErrorOccurred.addListener(forgetRequest, requestFilter);
chrome.runtime.onMessage.addListener(handleRuntimeMessage);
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
