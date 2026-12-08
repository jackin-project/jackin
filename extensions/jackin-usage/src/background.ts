// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import {
  BACKGROUND_SOURCE,
  BRIDGE_SOURCE,
  EXTENSION_VERSION,
  GOOGLE_API,
  GOOGLE_PAGE as GOOGLE_ORIGIN,
  NATIVE_HOST,
  OPENAI_API,
  OPENAI_PAGE as OPENAI_PAGE_ORIGIN,
  PROTOCOL_VERSION,
  asRecord,
  classifyApiUrl,
  classifyPageUrl,
  isOpenAiDataSharingUrl,
  makeCapture,
  normalizeIdentity,
  pageIdentity,
  parseHostMessage,
  readResponseText,
  sanitizeApiUrl,
  sanitizePage,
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
const OPENAI_GRANTS = `${OPENAI_API}/dashboard/billing/credit_grants`;
const OPENAI_SHARING = `${OPENAI_API}/dashboard/organization/data_sharing`;
const OPENAI_BILLING = `${OPENAI_PAGE_ORIGIN}/settings/organization/billing/credit-grants`;
const GOOGLE_RULE_ID = 1;
const KEEPALIVE_ALARM = "jackin-usage-keepalive";
const RECONNECT_DELAYS = [1000, 2000, 5000, 15000, 30000] as const;
const FETCH_TIMEOUT_MS = 15000;
const GOOGLE_HEADER_MAX_AGE_MS = 60000;
const GOOGLE_HEADER_LIMIT = 128;
const GOOGLE_RECIPE_LIMIT = 8;
const PASSIVE_CAPTURE_LIMIT = 4;
const GOOGLE_AUTH_GATE = /just a moment|verify you are human|checking your browser|cf-turnstile|recaptcha|verify it['’]s you|2-step verification|(?:don['’]t|do not) have (?:permission|access)|sign in to continue/i;
const GOOGLE_BILLING_TEXT = /\b(?:free trial|credits? balance|remaining credits?|available credits?|credits? remaining|promotional credits?)\b/i;

interface Connection {
  port: chrome.runtime.Port;
  ready: boolean;
  handshakeTimeout: ReturnType<typeof setTimeout>;
}

interface Snapshot {
  page: Record<string, unknown> & { url: string };
  responses: unknown[];
  recipes: unknown[];
  observedOrgs: unknown[];
}

interface GoogleHeaders {
  xGoogApiKey: string | null;
  xGoogAuthUser: string | null;
}

interface GoogleRequest extends GoogleHeaders {
  url: string;
  method: string;
  contentType: string | null;
  body: string | null;
}

interface SeenGoogleHeaders extends GoogleHeaders {
  time: number;
}

let connection: Connection | undefined;
let reconnectTimer: ReturnType<typeof setTimeout> | undefined;
let reconnectAttempt = 0;
let refreshQueue = Promise.resolve();
let storageQueue = Promise.resolve();
const pendingCaptures = new Map<string, CaptureMessage>();
const googleHeaders = new Map<string, SeenGoogleHeaders>();

function snapshot(value: unknown): Snapshot | null {
  const message = asRecord(value);
  const page = asRecord(message?.page);
  if (
    message?.source !== BRIDGE_SOURCE ||
    !page || typeof page.url !== "string" ||
    !Array.isArray(message.responses) ||
    !Array.isArray(message.recipes) ||
    !Array.isArray(message.observedOrgs)
  ) {
    return null;
  }
  return {
    page: { ...page, url: page.url },
    responses: message.responses,
    recipes: message.recipes,
    observedOrgs: message.observedOrgs,
  };
}

function browserName(): string {
  const userAgent = navigator.userAgent;
  if (userAgent.includes("Firefox/")) return "firefox";
  if (userAgent.includes("Edg/")) return "edge";
  return "chrome";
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
      handshakeTimeout: setTimeout(() => closeConnection(current), FETCH_TIMEOUT_MS),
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
    refreshQueue = refreshQueue
      .then(() => refresh(current, message.request_id, message.targets))
      .catch(() => {});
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

function origin(value: string | undefined): string | null {
  if (!value) return null;
  try {
    return new URL(value).origin;
  } catch {
    return null;
  }
}

function header(details: chrome.webRequest.RequestDetails, name: string): string | undefined {
  return details.requestHeaders?.find((value) => value.name.toLowerCase() === name)?.value;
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

function googleHeaderKey(tab: number, document: string | undefined, method: string, url: string): string {
  return `${tab}:${document ?? ""}:${method}:${url}`;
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

function observeRequest(details: chrome.webRequest.RequestDetails): void {
  if (details.tabId < 0) return;
  const from = origin(details.initiator ?? details.originUrl);
  const provider = classifyApiUrl(details.url);
  if (provider === "openai-platform" && from === OPENAI_PAGE_ORIGIN) {
    const bearer = bearerHeader(header(details, "authorization"));
    if (!bearer) return;
    const organization = header(details, "openai-organization");
    const identity = normalizeIdentity(provider, organization);
    if (organization && !identity) return;
    void updateStorage(async () => {
      const tab = await chrome.tabs.get(details.tabId);
      if (!tab.incognito) await chrome.storage.session.set({ [bearerKey(identity)]: bearer });
    }).catch(() => {});
  } else if (provider === "google-cloud-billing" && from === GOOGLE_ORIGIN) {
    const url = new URL(details.url);
    url.hash = "";
    const key = googleHeaderKey(details.tabId, details.documentId, details.method, url.href);
    googleHeaders.delete(key);
    googleHeaders.set(key, {
      time: Date.now(),
      xGoogApiKey: googleApiKey(header(details, "x-goog-api-key")),
      xGoogAuthUser: googleAuthUser(header(details, "x-goog-authuser")),
    });
    if (googleHeaders.size > GOOGLE_HEADER_LIMIT) {
      const earliest = googleHeaders.keys().next().value;
      if (earliest !== undefined) googleHeaders.delete(earliest);
    }
  }
}

function storedGoogleRequest(value: unknown, identity: string): GoogleRequest | null {
  const stored = asRecord(value);
  if (!stored) return null;
  const checked = sanitizeRecipe({
    provider: "google-cloud-billing",
    identityHint: identity,
    url: stored.url,
    method: stored.method,
    contentType: stored.contentType,
    requestBody: stored.body,
    authUser: stored.xGoogAuthUser,
  });
  if (!checked || checked.identityHint !== identity) return null;
  return {
    url: checked.url,
    method: checked.method,
    contentType: checked.contentType,
    body: checked.requestBody,
    xGoogApiKey: googleApiKey(stored.xGoogApiKey),
    xGoogAuthUser: googleAuthUser(checked.authUser),
  };
}

function googleRequests(value: unknown, identity: string): GoogleRequest[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap((entry: unknown) => {
    const recipe = storedGoogleRequest(entry, identity);
    return recipe ? [recipe] : [];
  }).slice(-GOOGLE_RECIPE_LIMIT);
}

function observedGoogleRequest(recipe: RequestRecipe, sender: chrome.runtime.MessageSender): GoogleRequest | null {
  const tabId = sender.tab?.id ?? -1;
  const key = googleHeaderKey(tabId, sender.documentId, recipe.method, recipe.url);
  const observed = googleHeaders.get(key);
  const recent = observed && Date.now() - observed.time <= GOOGLE_HEADER_MAX_AGE_MS ? observed : undefined;
  const authUser = googleAuthUser(recipe.authUser);
  if (authUser && recent?.xGoogAuthUser && authUser !== recent.xGoogAuthUser) return null;
  return {
    url: recipe.url,
    method: recipe.method,
    contentType: recipe.contentType,
    body: recipe.requestBody,
    xGoogApiKey: recent?.xGoogApiKey ?? null,
    xGoogAuthUser: recent?.xGoogAuthUser ?? authUser,
  };
}

function googleRequestKey(recipe: GoogleRequest): string {
  return JSON.stringify([recipe.method, recipe.url, recipe.body]);
}

async function saveRecipes(
  captured: Snapshot,
  sender: chrome.runtime.MessageSender,
  provider: CaptureMessage["provider"],
  identity: string | null,
): Promise<void> {
  const updates: Record<string, unknown> = {};
  const google = new Map<string, GoogleRequest>();
  for (const value of captured.recipes.slice(-256).reverse()) {
    const recipe = sanitizeRecipe(value);
    if (!recipe || recipe.provider !== provider) continue;
    if (provider === "openai-platform" && isOpenAiDataSharingUrl(recipe.url)) {
      const recipeIdentity = recipe.identityHint ?? identity;
      const key = sharingKey(recipeIdentity);
      if (!Object.hasOwn(updates, key)) updates[key] = recipe.url;
    } else if (provider === "google-cloud-billing" && identity && recipe.identityHint === identity) {
      const request = observedGoogleRequest(recipe, sender);
      if (!request) continue;
      const key = googleRequestKey(request);
      if (!google.has(key)) google.set(key, request);
    }
  }
  if (identity && google.size) {
    const key = googleRecipeKey(identity);
    const existing = await chrome.storage.local.get(key);
    for (const request of googleRequests(existing[key], identity).reverse()) {
      const requestKey = googleRequestKey(request);
      if (!google.has(requestKey)) google.set(requestKey, request);
    }
    updates[key] = [...google.values()].slice(0, GOOGLE_RECIPE_LIMIT).reverse();
  }
  if (Object.keys(updates).length) await chrome.storage.local.set(updates);
}

function handlePassive(value: unknown, sender: chrome.runtime.MessageSender): void {
  const data = snapshot(value);
  if (!data || sender.id !== chrome.runtime.id || sender.frameId !== 0 || !sender.tab || sender.tab.incognito) return;
  const provider = classifyPageUrl(data.page.url);
  if (!provider || origin(sender.url) !== origin(data.page.url)) return;
  const capture = makeCapture({
    requestId: null,
    provider,
    identity: pageIdentity(data.page.url),
    capturedAt: unixTime(),
    page: data.page,
    responses: data.responses,
    observedOrgs: data.observedOrgs,
  });
  if (!capture) return;
  void updateStorage(() => saveRecipes(data, sender, provider, capture.identity)).catch(() => {});
  publishPassive(capture);
}

function unixTime(): number {
  return Math.floor(Date.now() / 1000);
}

async function sessionBearer(identity: string): Promise<{ value: string; key: string } | null> {
  const key = bearerKey(identity);
  const shared = bearerKey(null);
  const stored = await chrome.storage.session.get([key, shared]);
  for (const candidate of [key, shared]) {
    const value = bearerHeader(stored[candidate]);
    if (value) return { value, key: candidate };
  }
  if (!(await chrome.cookies.getAll({ url: OPENAI_SESSION })).length) return null;
  const response = await fetch(OPENAI_SESSION, {
    credentials: "include",
    cache: "no-store",
    redirect: "manual",
    signal: AbortSignal.timeout(FETCH_TIMEOUT_MS),
  });
  if (!response.ok) return null;
  const text = await readResponseText(response);
  if (!text) return null;
  let data: Record<string, unknown> | null;
  try {
    data = asRecord(JSON.parse(text));
  } catch {
    return null;
  }
  const value = typeof data?.accessToken === "string" ? bearerHeader(`Bearer ${data.accessToken}`) : null;
  if (!value) return null;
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
  status: number;
  redirected: boolean;
  observed: ObservedResponse | null;
}

async function fetchBilling(url: string, init: RequestInit, requestOrgHeader: string | null): Promise<ReplayResponse> {
  const response = await fetch(url, {
    ...init,
    credentials: "include",
    cache: "no-store",
    redirect: "manual",
    signal: AbortSignal.timeout(FETCH_TIMEOUT_MS),
  });
  const redirected = response.redirected || response.type === "opaqueredirect" ||
    (response.status >= 300 && response.status < 400);
  const unauthorized = redirected || response.status === 401 || response.status === 403;
  const body = unauthorized ? "" : await readResponseText(response) ?? "";
  return {
    status: response.status,
    redirected,
    observed: unauthorized ? null : sanitizeResponse({ url, status: response.status, requestOrgHeader, body }),
  };
}

function rejectsSignIn(response: ReplayResponse | undefined): boolean {
  return response?.status === 401 || response?.status === 403 || response?.redirected === true;
}

function captureReplay(
  current: Connection,
  requestId: string,
  target: Target,
  page: unknown,
  responses: unknown[],
): boolean {
  const capture = makeCapture({
    requestId,
    provider: target.provider,
    identity: target.identity,
    capturedAt: unixTime(),
    page,
    responses,
    observedOrgs: target.provider === "openai-platform" ? [target.identity] : [],
  });
  return capture !== null && post(current, capture);
}

function result(target: Target, status: RefreshResult["status"], message: string | null = null): RefreshResult {
  return { account_id: target.account_id, status, message };
}

async function refreshOpenAi(current: Connection, requestId: string, target: Target): Promise<RefreshResult> {
  const bearer = await sessionBearer(target.identity);
  if (!bearer) return result(target, "not_signed_in");
  const sharing = await sharingUrl(target.identity);
  const headers = { Authorization: bearer.value, "OpenAI-Organization": target.identity };
  const [grantsResult, sharingResult] = await Promise.allSettled([
    fetchBilling(OPENAI_GRANTS, { headers }, target.identity),
    fetchBilling(sharing, { headers }, target.identity),
  ]);
  const grants = grantsResult.status === "fulfilled" ? grantsResult.value : undefined;
  const controls = sharingResult.status === "fulfilled" ? sharingResult.value : undefined;
  if (rejectsSignIn(grants) || rejectsSignIn(controls)) {
    if (bearer.key !== bearerKey(null) || grants?.status === 401 || controls?.status === 401 || grants?.redirected || controls?.redirected) {
      await forgetBearer(bearer).catch(() => {});
    }
    return result(target, "not_signed_in");
  }
  if (grants?.status !== 200 || !grants.observed) return result(target, "error", "Credit grants unavailable");
  const responses = controls?.observed ? [controls.observed, grants.observed] : [grants.observed];
  const sent = captureReplay(current, requestId, target, { url: OPENAI_BILLING, title: "", text: "" }, responses);
  return sent ? result(target, "captured") : result(target, "error", "Capture unavailable");
}

function googlePage(identity: string): string {
  return `${GOOGLE_ORIGIN}/billing/${identity}`;
}

async function captureGoogleTab(current: Connection, requestId: string, target: Target): Promise<RefreshResult> {
  const tabs = await chrome.tabs.query({ url: `${GOOGLE_ORIGIN}/billing/*` });
  for (const tab of tabs) {
    if (tab.incognito || tab.id === undefined || !tab.url || pageIdentity(tab.url) !== target.identity) continue;
    const data = snapshot(await chrome.tabs.sendMessage(tab.id, {
      source: BACKGROUND_SOURCE,
      type: "snapshot",
    }, { frameId: 0 }).catch(() => null));
    if (!data || classifyPageUrl(data.page.url) !== target.provider || pageIdentity(data.page.url) !== target.identity) continue;
    const allowedResponses = new Set<string>();
    for (const value of data.recipes) {
      const recipe = sanitizeRecipe(value);
      if (recipe?.provider === target.provider && recipe.identityHint === target.identity) {
        const url = sanitizeApiUrl(recipe.url);
        if (url) allowedResponses.add(url);
      }
    }
    const observed = data.responses.flatMap((value) => {
      const response = sanitizeResponse(value);
      return response && classifyApiUrl(response.url) === target.provider ? [response] : [];
    });
    if (observed.some(({ status }) => status === 401 || status === 403)) continue;
    const responses = observed.filter(({ url }) => allowedResponses.has(url));
    const page = sanitizePage({ ...data.page, url: googlePage(target.identity) });
    if (!page || /^\s*(?:sign in|log in)\b/i.test(page.title) || GOOGLE_AUTH_GATE.test(`${page.title}\n${page.text}`)) continue;
    if (!GOOGLE_BILLING_TEXT.test(page.text) && !responses.some(({ body, status }) => body && status >= 200 && status < 300)) continue;
    if (captureReplay(current, requestId, target, page, responses)) return result(target, "captured");
  }
  return result(target, "not_signed_in");
}

function googleRule(): chrome.declarativeNetRequest.Rule {
  return {
    id: GOOGLE_RULE_ID,
    priority: 1,
    action: {
      type: "modifyHeaders",
      requestHeaders: [
        { header: "Origin", operation: "set", value: GOOGLE_ORIGIN },
        { header: "Referer", operation: "set", value: `${GOOGLE_ORIGIN}/` },
      ],
    },
    condition: {
      initiatorDomains: [chrome.runtime.id],
      regexFilter: "^https://(console\\.cloud\\.google\\.com/m/billing([/?]|$)|cloudbilling\\.clients6\\.google\\.com/)",
      resourceTypes: ["xmlhttprequest"],
    },
  };
}

function clearGoogleRule(): Promise<void> {
  return chrome.declarativeNetRequest.updateSessionRules({ removeRuleIds: [GOOGLE_RULE_ID] });
}

async function replayGoogle(recipes: GoogleRequest[], authorization: string): Promise<PromiseSettledResult<ReplayResponse>[]> {
  await clearStaleRule;
  try {
    await chrome.declarativeNetRequest.updateSessionRules({ removeRuleIds: [GOOGLE_RULE_ID], addRules: [googleRule()] });
    return await Promise.allSettled(recipes.map((recipe) => {
      const headers = new Headers({ Authorization: authorization });
      if (recipe.contentType) headers.set("Content-Type", recipe.contentType);
      if (recipe.xGoogApiKey) headers.set("X-Goog-Api-Key", recipe.xGoogApiKey);
      if (recipe.xGoogAuthUser) headers.set("X-Goog-AuthUser", recipe.xGoogAuthUser);
      return fetchBilling(recipe.url, { method: recipe.method, headers, body: recipe.body }, null);
    }));
  } finally {
    await clearGoogleRule();
  }
}

async function refreshGoogle(current: Connection, requestId: string, target: Target): Promise<RefreshResult> {
  const key = googleRecipeKey(target.identity);
  const stored = await chrome.storage.local.get(key);
  const recipes = googleRequests(stored[key], target.identity);
  if (!recipes.length) return captureGoogleTab(current, requestId, target);
  const [sapisid, firstParty, thirdParty] = await Promise.all([
    chrome.cookies.get({ url: GOOGLE_ORIGIN, name: "SAPISID" }),
    chrome.cookies.get({ url: GOOGLE_ORIGIN, name: "__Secure-1PAPISID" }),
    chrome.cookies.get({ url: GOOGLE_ORIGIN, name: "__Secure-3PAPISID" }),
  ]);
  const primary = sapisid?.value || thirdParty?.value;
  if (!primary) return captureGoogleTab(current, requestId, target);
  const authorization = await generateSapisidHash({
    origin: GOOGLE_ORIGIN,
    timestampSec: unixTime(),
    sapisid: primary,
    sapisid1p: firstParty?.value,
    sapisid3p: thirdParty?.value,
  });
  const results = await replayGoogle(recipes, authorization);
  const responses = results.flatMap((entry) => entry.status === "fulfilled" ? [entry.value] : []);
  if (responses.some(rejectsSignIn)) return result(target, "not_signed_in");
  const observed = responses.flatMap((response) => response.observed?.body && response.status >= 200 && response.status < 300 ? [response.observed] : []);
  if (!observed.length) return result(target, "error", "Billing responses unavailable");
  const sent = captureReplay(current, requestId, target, { url: googlePage(target.identity), title: "", text: "" }, observed);
  return sent ? result(target, "captured") : result(target, "error", "Capture unavailable");
}

async function refresh(current: Connection, requestId: string, targets: Target[]): Promise<void> {
  await storageQueue;
  const results: RefreshResult[] = [];
  for (const target of targets) {
    if (connection !== current) return;
    const identity = normalizeIdentity(target.provider, target.identity);
    if (!identity) {
      results.push(result(target, "identity_mismatch"));
      continue;
    }
    const normalizedTarget = { ...target, identity };
    try {
      results.push(target.provider === "openai-platform"
        ? await refreshOpenAi(current, requestId, normalizedTarget)
        : await refreshGoogle(current, requestId, normalizedTarget));
    } catch {
      results.push(result(target, "error", "Billing refresh failed"));
    }
  }
  post(current, { type: "refresh_done", request_id: requestId, results });
}

const clearStaleRule = Promise.resolve().then(clearGoogleRule).catch(() => {});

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

chrome.runtime.onMessage.addListener(handlePassive);
chrome.alarms.onAlarm.addListener(({ name }) => {
  if (name === KEEPALIVE_ALARM) connect();
});
void chrome.alarms.get(KEEPALIVE_ALARM).then((alarm) => {
  if (!alarm) return chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 25 / 60 });
}).catch(() => {});
connect();
