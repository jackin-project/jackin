// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

export const NATIVE_HOST = "com.tailrocks.jackin";
export const PROTOCOL_VERSION = 2;
export const EXTENSION_VERSION = "0.1.0";
export const MAIN_SOURCE = "jackin-usage-main";
export const BRIDGE_SOURCE = "jackin-usage-bridge";
export const OPENAI_AUTH_STORAGE_KEY = "oai-auth:onboard";
export const OPENAI_SESSION_SOURCE = "jackin-usage-openai-session";
export const OPENAI_SESSION_QUERY_SOURCE = "jackin-usage-openai-session-query";

export const OPENAI_PAGE = "https://platform.openai.com";
export const OPENAI_API = "https://api.openai.com";
export const GOOGLE_PAGE = "https://console.cloud.google.com";
export const GOOGLE_API = "https://cloudbilling.clients6.google.com";
export const GOOGLE_CONSOLE_API = "https://cloudconsole-pa.clients6.google.com";

export const MAX_BODY_BYTES = 2 * 1024 * 1024;
export const MAX_BRIDGE_FRAME_BYTES = 4 * 1024 * 1024;
const MAX_URL_LENGTH = 2048;
const MAX_REQUEST_BODY = 64 * 1024;
const MAX_RESPONSES = 256;
const encoder = new TextEncoder();

export type Provider = "openai-platform" | "google-cloud-billing";

export interface ObservedResponse {
  url: string;
  status: number;
  request_method: string;
  request_org_header: string | null;
  request_billing_account_id: string | null;
  body: string;
}

export interface RequestRecipe {
  provider: Provider;
  identityHint: string | null;
  url: string;
  method: string;
  contentType: string | null;
  requestBody: string | null;
  authUser: string | null;
}

export interface Target {
  account_id: string;
  provider: Provider;
  identity: string;
}

export interface CaptureMessage {
  type: "capture";
  request_id: string | null;
  provider: Provider;
  identity: string;
  observed_at_ms: number;
  page: { url: string };
  responses: ObservedResponse[];
}

export type RefreshFailure = "network" | "timeout" | "service" | "rate_limited" | "parse" | "capture_unavailable" | "queue_full";

export interface RefreshResult {
  account_id: string;
  status: "captured" | "not_signed_in" | "identity_mismatch" | "error";
  code?: RefreshFailure;
  retry_after_seconds?: number;
}

export type ExtensionMessage =
  | { type: "hello"; protocol_version: typeof PROTOCOL_VERSION; extension_version: typeof EXTENSION_VERSION; browser: string }
  | CaptureMessage
  | { type: "refresh_done"; request_id: string; results: RefreshResult[] }
  | { type: "pong"; id: string };

export type HostMessage =
  | { type: "hello_ack"; protocol_version: typeof PROTOCOL_VERSION }
  | { type: "refresh"; request_id: string; targets: Target[] }
  | { type: "cancel"; request_id: string }
  | { type: "ping"; id: string };

export interface RefreshHint {
  source: typeof BRIDGE_SOURCE;
  pageUrl: string;
  recipes: RequestRecipe[];
}

const sharingEndpoints = new Set(["data_sharing", "data_controls", "complimentary_tokens", "sharing"]);
const sharingPrefixes = new Set(["", "dashboard", "dashboard/organization", "dashboard/billing"]);
const sharingSuffixes = new Set(["status", "settings", "eligibility", "configuration", "offers", "limits"]);
const organizationQuery = ["organization", "organization_id", "org", "org_id"];
const authPagePaths = [
  "/signin/challenge", "/onboarding/login", "/cdn-cgi/challenge-platform",
  "/login", "/signin", "/sign-in", "/auth", "/servicelogin",
];
const openAiBillingPages = ["/settings/organization/billing", "/settings/organization/data-controls"];
const openAiAuthPaths = ["/v1/me", "/v1/onboarding/login", "/onboarding/login"];
const sensitivePathSegments = new Set([
  "apikey", "apikeys", "accesstoken", "accesstokens", "secret", "secrets",
  "credential", "credentials", "password", "passwords",
]);
const googleVersions = new Set(["v1", "v1alpha", "v1beta"]);
const googleCreditResources = new Set(["credit", "credits"]);
const googleCreditRpcs = new Set([
  "GetBillingAccountCredit", "GetBillingAccountCredits", "GetBillingAccountCreditBalance",
  "GetCreditBalance", "GetCredits", "ListBillingAccountCredits", "ListCredits",
]);
const googleRpcServices = new Set([
  "google.internal.cloudbilling.v1.CloudBilling", "google.cloud.billing.v1.CloudBilling",
]);
export const googleAccountFields = new Set([
  "billingAccount", "billingAccountId", "billingAccountName", "billing_account", "billing_account_id",
  "billing_account_name", "name", "accountId", "account_id",
]);
const googleQueryFields = new Map<string, RegExp>([
  ["alt", /^(?:json|proto)$/],
  ["authuser", /^\d{1,3}$/],
  ["hl", /^[a-z]{2,3}(?:-[A-Z]{2})?$/],
  ["prettyPrint", /^(?:true|false)$/],
  ["pageSize", /^\d{1,4}$/],
]);
const freeTrialOperationName = "GetUserFreeTrialStatus";
const freeTrialTopLevelKeys = new Set(["operationName", "querySignature", "requestContext", "variables"]);
const forbiddenObjectKeys = new Set(["__proto__", "constructor", "prototype"]);
const sensitiveContextWords = new Set([
  "token", "tokens", "cookie", "cookies", "secret", "secrets",
  "password", "passwords", "authorization", "authorizations",
  "key", "keys", "credential", "credentials",
]);
const sensitiveContextTokens = [
  "token", "cookie", "secret", "password", "authorization", "credential", "apikey",
];
const MAX_GRAPHQL_CONTEXT_DEPTH = 8;
const MAX_GRAPHQL_CONTEXT_NODES = 256;

export function googleApiKey(value: unknown): string | null {
  return typeof value === "string" && /^AIza[\w-]{35}$/.test(value) ? value : null;
}

export function parseRetryAfterSeconds(value: string | null, nowMs = Date.now()): number | undefined {
  if (value === null) return undefined;
  const trimmed = value.trim();
  if (!trimmed) return undefined;
  if (/^\d+$/.test(trimmed)) {
    const seconds = Number(trimmed);
    return Number.isSafeInteger(seconds) && seconds > 0 ? seconds : undefined;
  }
  if (/^[+-]?\d+(?:\.\d+)?$/.test(trimmed)) return undefined;
  const atMs = Date.parse(trimmed);
  if (!Number.isFinite(atMs) || !Number.isFinite(nowMs)) return undefined;
  const delta = Math.floor((atMs - nowMs) / 1000);
  return delta > 0 ? delta : undefined;
}

export function asRecord(value: unknown): Record<string, unknown> | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  return value as Record<string, unknown>;
}

export function byteLength(value: string): number {
  return encoder.encode(value).byteLength;
}

export function safeOrigin(value: unknown): string | null {
  if (typeof value !== "string") return null;
  try {
    return new URL(value).origin;
  } catch {
    return null;
  }
}

export function bearerHeader(value: unknown): string | null {
  if (typeof value !== "string" || value.length > 8192) return null;
  const match = /^Bearer +([\w.~+/-]+=*)$/i.exec(value);
  return match ? `Bearer ${match[1]}` : null;
}

export function extractOpenAiAccessToken(raw: unknown): string | null {
  if (typeof raw !== "string" || !raw || raw.length > MAX_BODY_BYTES) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  const record = asRecord(parsed);
  if (!record) return null;
  if (record.tokenType !== undefined && (typeof record.tokenType !== "string" || record.tokenType.toLowerCase() !== "bearer")) {
    return null;
  }
  if (typeof record.accessToken !== "string") return null;
  const header = bearerHeader(`Bearer ${record.accessToken}`);
  return header ? header.slice("Bearer ".length) : null;
}

function hasSensitivePath(path: string): boolean {
  return path.toLowerCase().split("/").some((part) => sensitivePathSegments.has(part.replaceAll(/[-_]/g, "")));
}

function safeHttpsUrl(value: string): URL | null {
  if (value.length > MAX_URL_LENGTH) return null;
  try {
    const url = new URL(value);
    if (url.protocol !== "https:" || url.username || url.password || url.port ||
        !/^\/[A-Za-z0-9/._$:-]*$/.test(url.pathname) || hasSensitivePath(url.pathname)) return null;
    return url;
  } catch {
    return null;
  }
}

function pathWithin(path: string, prefix: string): boolean {
  return path === prefix || path.startsWith(prefix + "/");
}

function pathname(url: URL): string {
  return url.pathname.endsWith("/") ? url.pathname.slice(0, -1) : url.pathname;
}

function sharingPrefix(segments: string[]): boolean {
  if (segments[0] === "v1") segments.shift();
  if (sharingPrefixes.has(segments.join("/"))) return true;
  const organization = segments[0];
  return (organization === "organization" || organization === "organizations") &&
    (segments.length === 1 || segments.length === 2 && normalizeIdentity("openai-platform", segments[1]) !== null);
}

export function isOpenAiCreditGrantsUrl(value: string): boolean {
  const url = safeHttpsUrl(value);
  return url?.origin === OPENAI_API &&
    (pathname(url) === "/dashboard/billing/credit_grants" || pathname(url) === "/v1/dashboard/billing/credit_grants");
}

export function isOpenAiDataSharingUrl(value: string): boolean {
  const url = safeHttpsUrl(value);
  if (url?.origin !== OPENAI_API) return false;
  const segments = pathname(url).slice(1).split("/");
  const endpoint = segments.findIndex((segment) => sharingEndpoints.has(segment));
  return endpoint >= 0 && sharingPrefix(segments.slice(0, endpoint)) &&
    segments.slice(endpoint + 1).every((segment) => sharingSuffixes.has(segment));
}

interface GoogleEndpoint {
  identity: string | null;
  get: boolean;
  post: boolean;
  freeTrialGraphql: boolean;
}

function googleRestEndpoint(resource: string, operation: string | undefined): GoogleEndpoint | null {
  const [account, action, ...rest] = resource.split(":");
  const identity = normalizeIdentity("google-cloud-billing", account);
  if (!identity || rest.length) return null;
  if (action === undefined && operation && googleCreditResources.has(operation)) {
    return { identity, get: true, post: false, freeTrialGraphql: false };
  }
  if (action === "getCreditBalance" && operation === undefined) {
    return { identity, get: true, post: true, freeTrialGraphql: false };
  }
  return null;
}

function googleCreditEndpoint(url: URL): GoogleEndpoint | null {
  const segments = pathname(url).slice(1).split("/");
  const [prefix, service, resource, operation] = segments;
  if (url.origin === GOOGLE_PAGE && prefix === "m" && service === "billing" && segments.length === 4) {
    const identity = normalizeIdentity("google-cloud-billing", resource);
    return identity && operation && googleCreditResources.has(operation)
      ? { identity, get: true, post: false, freeTrialGraphql: false }
      : null;
  }
  if (url.origin === GOOGLE_CONSOLE_API) {
    return segments.length === 5 &&
      segments[0] === "v3" &&
      segments[1] === "entityServices" &&
      segments[2] === "FreetrialEntityService" &&
      segments[3] === "schemas" &&
      segments[4] === "FREETRIAL_GRAPHQL:batchGraphql"
      ? { identity: null, get: false, post: true, freeTrialGraphql: true }
      : null;
  }
  if (url.origin !== GOOGLE_API || !prefix || !service || !resource) return null;
  if (googleVersions.has(prefix) && service === "billingAccounts" && segments.length <= 4) {
    return googleRestEndpoint(resource, operation);
  }
  if (segments.length !== 3 || !googleCreditRpcs.has(resource)) return null;
  const rpc = prefix === "$rpc" && googleRpcServices.has(service) || googleVersions.has(prefix) && service === "CloudBilling";
  return rpc ? { identity: null, get: false, post: true, freeTrialGraphql: false } : null;
}

export function isGoogleFreeTrialGraphqlEndpoint(value: string, method: string): boolean {
  const url = safeHttpsUrl(value);
  const endpoint = url && googleCreditEndpoint(url);
  return Boolean(endpoint?.freeTrialGraphql && method === "POST" && endpoint.post);
}

export function isGoogleCreditEndpoint(value: string, method: string, account: string): boolean {
  const url = safeHttpsUrl(value);
  const endpoint = url && googleCreditEndpoint(url);
  if (!endpoint || endpoint.identity && endpoint.identity !== account) return false;
  return method === "GET" && endpoint.get || method === "POST" && endpoint.post;
}

export function classifyApiUrl(value: string): Provider | null {
  const url = safeHttpsUrl(value);
  if (url?.origin === OPENAI_API && (
    isOpenAiCreditGrantsUrl(value) || isOpenAiDataSharingUrl(value) ||
    openAiAuthPaths.some((path) => pathWithin(url.pathname, path)) || /^\/(?:v1\/)?organizations?\/?$/.test(url.pathname)
  )) return "openai-platform";
  if (url && googleCreditEndpoint(url)) return "google-cloud-billing";
  return null;
}

function authPagePath(path: string): string | undefined {
  const lower = path.toLowerCase();
  return authPagePaths.find((prefix) => pathWithin(lower, prefix));
}

export function classifyPageUrl(value: string): Provider | null {
  const url = safeHttpsUrl(value);
  if (!url) return null;
  const path = url.pathname;
  if (url.origin === OPENAI_PAGE &&
      (path === "/settings/organization" || path === "/settings/organization/" ||
        openAiBillingPages.some((prefix) => pathWithin(path, prefix)) || authPagePath(path))) return "openai-platform";
  if (url.origin === GOOGLE_PAGE && (pathWithin(path, "/billing") || authPagePath(path))) return "google-cloud-billing";
  return null;
}

export function normalizeIdentity(provider: Provider, value: unknown): string | null {
  if (typeof value !== "string" || value.length > 128) return null;
  if (provider === "openai-platform") return /^org-[A-Za-z0-9][A-Za-z0-9_-]*$/.test(value) ? value : null;
  const prefix = "billingaccounts/";
  const id = value.toLowerCase().startsWith(prefix) ? value.slice(prefix.length) : value;
  return /^[a-f\d]{6}(?:-[a-f\d]{6}){2}$/i.test(id) ? id.toUpperCase() : null;
}

export function pageIdentity(value: string): string | null {
  const provider = classifyPageUrl(value);
  if (!provider) return null;
  const url = new URL(value);
  if (provider === "google-cloud-billing") return normalizeIdentity(provider, url.pathname.split("/")[2]);
  for (const key of organizationQuery) {
    const identity = normalizeIdentity(provider, url.searchParams.get(key));
    if (identity) return identity;
  }
  return null;
}

export function billingPageUrl(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const provider = classifyPageUrl(value);
  if (!provider) return null;
  const url = new URL(value);
  if (authPagePath(url.pathname)) return null;
  const identity = provider === "openai-platform" && pageIdentity(value);
  return url.origin + url.pathname + (identity ? "?organization=" + identity : "");
}

export function isTextContentType(value: string | null): boolean {
  const type = value?.split(";", 1)[0]?.trim().toLowerCase();
  return !!type && (type.startsWith("text/") || /[/+]json$/.test(type) ||
    type === "application/json+protobuf" || /^application\/(?:x-)?javascript$/.test(type));
}

export async function readResponseText(response: Response): Promise<string | null> {
  if (!response.body || !isTextContentType(response.headers.get("content-type"))) return null;
  const declaredSize = Number(response.headers.get("content-length"));
  if (declaredSize > MAX_BODY_BYTES) {
    response.body.cancel().catch(() => {});
    return null;
  }
  const reader = response.body.getReader();
  const decoder = new TextDecoder("utf-8", { fatal: true });
  const parts: string[] = [];
  let bytes = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return parts.join("") + decoder.decode();
      bytes += value.byteLength;
      if (bytes > MAX_BODY_BYTES) {
        reader.cancel().catch(() => {});
        return null;
      }
      parts.push(decoder.decode(value, { stream: true }));
    }
  } catch {
    reader.cancel().catch(() => {});
    return null;
  } finally {
    reader.releaseLock();
  }
}

function parseGoogleRecipeBody(value: unknown): { body: string; identity: string } | null {
  if (typeof value !== "string" || value.length > MAX_REQUEST_BODY || byteLength(value) > MAX_REQUEST_BODY) return null;
  try {
    const record = asRecord(JSON.parse(value));
    if (!record) return null;
    const identities = new Set<string>();
    const entries = Object.keys(record).sort((a, b) => a.localeCompare(b)).map((key) => [key, record[key]] as const);
    for (const [key, item] of entries) {
      if (googleAccountFields.has(key)) {
        const identity = normalizeIdentity("google-cloud-billing", item);
        if (!identity) return null;
        identities.add(identity);
      } else if (!validGooglePageSize(key, item)) {
        return null;
      }
    }
    const identity = identities.values().next().value;
    return identity && identities.size === 1 ? { body: JSON.stringify(Object.fromEntries(entries)), identity } : null;
  } catch {
    return null;
  }
}

function validGooglePageSize(key: string, value: unknown): boolean {
  return (key === "pageSize" || key === "page_size") &&
    typeof value === "number" && Number.isInteger(value) && value >= 1 && value <= 1000;
}

function openAiRecipe(url: URL, method: string, identity: string | null): RequestRecipe | null {
  if (method !== "GET" || !isOpenAiDataSharingUrl(url.href)) return null;
  const pathIdentity = url.pathname.split("/").map((segment) => normalizeIdentity("openai-platform", segment)).find(Boolean);
  if (identity && pathIdentity && identity !== pathIdentity) return null;
  return {
    provider: "openai-platform", identityHint: pathIdentity ?? identity, url: url.origin + pathname(url),
    method, contentType: null, requestBody: null, authUser: null,
  };
}

function isSensitiveContextKey(key: string): boolean {
  if (forbiddenObjectKeys.has(key)) return true;
  const words = key
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .toLowerCase()
    .split(/[^a-z0-9]+/)
    .filter(Boolean);
  if (words.some((word) => sensitiveContextWords.has(word))) return true;
  const compact = key.toLowerCase().replaceAll(/[^a-z0-9]/g, "");
  return sensitiveContextTokens.some((token) =>
    compact === token || compact === `${token}s` || compact.startsWith(token) || compact.endsWith(token),
  );
}

function normalizeGraphqlValue(value: unknown, depth: number, budget: { remaining: number }): unknown {
  if (depth > MAX_GRAPHQL_CONTEXT_DEPTH || --budget.remaining < 0) return undefined;
  if (value === null || typeof value === "boolean" || typeof value === "string") return value;
  if (typeof value === "number") return Number.isFinite(value) ? value : undefined;
  if (Array.isArray(value)) {
    const normalized: unknown[] = [];
    for (const item of value) {
      const next = normalizeGraphqlValue(item, depth + 1, budget);
      if (next === undefined) return undefined;
      normalized.push(next);
    }
    return normalized;
  }
  const record = asRecord(value);
  if (!record) return undefined;
  const keys = Object.keys(record).sort((a, b) => a.localeCompare(b));
  const entries: Array<[string, unknown]> = [];
  for (const key of keys) {
    if (isSensitiveContextKey(key)) return undefined;
    const next = normalizeGraphqlValue(record[key], depth + 1, budget);
    if (next === undefined) return undefined;
    entries.push([key, next]);
  }
  return Object.fromEntries(entries);
}

function parseGoogleFreeTrialGraphqlBody(value: unknown): string | null {
  if (typeof value !== "string" || value.length > MAX_REQUEST_BODY || byteLength(value) > MAX_REQUEST_BODY) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(value);
  } catch {
    return null;
  }
  const isArray = Array.isArray(parsed);
  let target: unknown = parsed;
  if (Array.isArray(parsed)) {
    if (parsed.length !== 1) return null;
    target = parsed[0];
  }
  const entry = asRecord(target);
  if (!entry) return null;
  const keys = Object.keys(entry);
  if (keys.some((key) => !freeTrialTopLevelKeys.has(key))) return null;
  if (entry.operationName !== freeTrialOperationName) return null;
  if (typeof entry.querySignature !== "string" || entry.querySignature.length < 1 ||
      entry.querySignature.length > 256 || /[\s\p{C}]/u.test(entry.querySignature)) {
    return null;
  }
  const normalized: Record<string, unknown> = {};
  for (const key of keys.sort((a, b) => a.localeCompare(b))) {
    if (key === "operationName" || key === "querySignature") {
      normalized[key] = entry[key];
    } else if (key === "variables") {
      const variables = entry.variables;
      if (variables === null) {
        normalized.variables = null;
      } else {
        const record = asRecord(variables);
        if (!record || Object.keys(record).length !== 0) return null;
        normalized.variables = {};
      }
    } else if (key === "requestContext") {
      const context = asRecord(entry.requestContext);
      if (!context) return null;
      const normalizedContext = normalizeGraphqlValue(context, 0, { remaining: MAX_GRAPHQL_CONTEXT_NODES });
      if (normalizedContext === undefined) return null;
      normalized.requestContext = normalizedContext;
    }
  }
  const serialized = JSON.stringify(isArray ? [normalized] : normalized);
  return serialized.length <= MAX_REQUEST_BODY && byteLength(serialized) <= MAX_REQUEST_BODY ? serialized : null;
}

function googleRecipeIdentity(
  endpoint: GoogleEndpoint, method: string, hint: string | null, record: Record<string, unknown>,
) {
  if (method === "GET" && endpoint.get) return { identity: endpoint.identity, contentType: null, requestBody: null };
  if (method !== "POST" || !endpoint.post || typeof record.contentType !== "string") return null;
  const [rawType, charset, ...rest] = record.contentType.toLowerCase().split(";").map((part) => part.trim());
  if (rest.length || (charset !== undefined && charset !== "charset=utf-8")) return null;
  if (endpoint.freeTrialGraphql) {
    if (rawType !== "application/json" && rawType !== "application/json+protobuf" && rawType !== "text/plain") return null;
    if (!hint) return null;
    const requestBody = parseGoogleFreeTrialGraphqlBody(record.requestBody);
    return requestBody ? { identity: hint, contentType: rawType, requestBody } : null;
  }
  if (rawType !== "application/json" && rawType !== "application/json+protobuf") return null;
  const request = parseGoogleRecipeBody(record.requestBody);
  if (!request || endpoint.identity && endpoint.identity !== request.identity) return null;
  return { identity: request.identity, contentType: rawType, requestBody: request.body };
}

function googleCreditRecipe(url: URL, method: string, hint: string | null, record: Record<string, unknown>): RequestRecipe | null {
  const endpoint = googleCreditEndpoint(url);
  if (!endpoint) return null;
  if (url.searchParams.has("key")) {
    const keys = url.searchParams.getAll("key");
    if (keys.length !== 1 || !googleApiKey(keys[0])) return null;
    url.searchParams.delete("key");
  }
  for (const [key, param] of url.searchParams) {
    if (!googleQueryFields.get(key)?.test(param) || url.searchParams.getAll(key).length !== 1) return null;
  }
  const authUser = typeof record.authUser === "string" && /^\d{1,3}$/.test(record.authUser) ? record.authUser : null;
  const queryUser = url.searchParams.get("authuser");
  if (authUser && queryUser && authUser !== queryUser) return null;
  const request = googleRecipeIdentity(endpoint, method, hint, record);
  if (!request?.identity || hint && hint !== request.identity) return null;
  const { identity: identityHint, contentType, requestBody } = request;
  return { provider: "google-cloud-billing", identityHint, url: url.href, method, contentType, requestBody, authUser: authUser ?? queryUser };
}

export function sanitizeRecipe(value: unknown): RequestRecipe | null {
  const record = asRecord(value);
  if (typeof record?.url !== "string" || typeof record.method !== "string") return null;
  const url = safeHttpsUrl(record.url);
  const provider = record.provider;
  if (!url || provider !== "openai-platform" && provider !== "google-cloud-billing") return null;
  url.hash = "";
  const identityHint = normalizeIdentity(provider, record.identityHint);
  if (record.identityHint != null && !identityHint) return null;
  const method = record.method.toUpperCase();
  return provider === "openai-platform"
    ? openAiRecipe(url, method, identityHint)
    : googleCreditRecipe(url, method, identityHint, record);
}

function captureResponseMatches(response: ObservedResponse, provider: Provider, identity: string): boolean {
  if (classifyApiUrl(response.url) !== provider) return false;
  return provider === "openai-platform"
    ? response.request_org_header === identity
    : response.request_billing_account_id === identity;
}

export function makeCapture(input: {
  requestId: string | null;
  provider: Provider;
  identity: string;
  observedAtMs: number;
  pageUrl: string;
  responses: ObservedResponse[];
}): CaptureMessage | null {
  const { provider, observedAtMs, requestId } = input;
  const url = billingPageUrl(input.pageUrl);
  const identity = normalizeIdentity(provider, input.identity);
  if (!url || classifyPageUrl(url) !== provider || !identity || !Number.isSafeInteger(observedAtMs) ||
      observedAtMs < 1_000_000_000_000) return null;
  const inUrl = pageIdentity(url);
  if (inUrl && inUrl !== identity) return null;
  const responses = input.responses.slice(-MAX_RESPONSES).filter((response) => captureResponseMatches(response, provider, identity));
  while (responses.length) {
    const capture: CaptureMessage = {
      type: "capture", request_id: requestId, provider, identity, observed_at_ms: observedAtMs, page: { url }, responses,
    };
    if (byteLength(JSON.stringify(capture)) <= MAX_BRIDGE_FRAME_BYTES) return capture;
    responses.shift();
  }
  return null;
}

function messageId(value: unknown): value is string {
  return typeof value === "string" && /^[a-z\d._:-]{1,128}$/i.test(value);
}

function parseTarget(value: unknown): Target | null {
  const target = asRecord(value);
  if (!target || !messageId(target.account_id) ||
      (target.provider !== "openai-platform" && target.provider !== "google-cloud-billing") ||
      typeof target.identity !== "string" || target.identity.length > 128) return null;
  return { account_id: target.account_id, provider: target.provider, identity: target.identity };
}

export function parseHostMessage(value: unknown): HostMessage | null {
  const record = asRecord(value);
  if (!record) return null;
  if (record.type === "ping" && messageId(record.id)) return { type: "ping", id: record.id };
  if (record.type === "hello_ack" && record.protocol_version === PROTOCOL_VERSION) {
    return { type: "hello_ack", protocol_version: PROTOCOL_VERSION };
  }
  if (!messageId(record.request_id)) return null;
  if (record.type === "cancel") return { type: "cancel", request_id: record.request_id };
  if (record.type !== "refresh" || !Array.isArray(record.targets) || record.targets.length > MAX_RESPONSES) return null;
  const targets: Target[] = [];
  for (const item of record.targets) {
    const target = parseTarget(item);
    if (!target) return null;
    targets.push(target);
  }
  return { type: "refresh", request_id: record.request_id, targets };
}
