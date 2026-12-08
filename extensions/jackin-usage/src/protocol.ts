// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

export const NATIVE_HOST = "com.tailrocks.jackin";
export const PROTOCOL_VERSION = 1;
export const EXTENSION_VERSION = "0.1.0";
export const MAIN_SOURCE = "jackin-usage-main";
export const BRIDGE_SOURCE = "jackin-usage-bridge";

export const OPENAI_PAGE = "https://platform.openai.com";
export const OPENAI_API = "https://api.openai.com";
export const GOOGLE_PAGE = "https://console.cloud.google.com";
export const GOOGLE_API = "https://cloudbilling.clients6.google.com";

export const MAX_BODY_BYTES = 2 * 1024 * 1024;
export const MAX_BRIDGE_FRAME_BYTES = 4 * 1024 * 1024;
const MAX_URL_LENGTH = 2048;
const MAX_REQUEST_BODY = 64 * 1024;
const encoder = new TextEncoder();

export type Provider = "openai-platform" | "google-cloud-billing";

export interface PageSnapshot {
  url: string;
  title: string;
  text: string;
}

export interface ObservedResponse {
  url: string;
  status: number;
  requestOrgHeader: string | null;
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
  identity: string | null;
  captured_at: number;
  page: PageSnapshot;
  responses: { url: string; status: number; request_org_header: string | null; body: string }[];
  observed_orgs: string[];
}

export interface RefreshResult {
  account_id: string;
  status: "captured" | "not_signed_in" | "identity_mismatch" | "error";
  message: string | null;
}

export type ExtensionMessage =
  | { type: "hello"; protocol_version: typeof PROTOCOL_VERSION; extension_version: typeof EXTENSION_VERSION; browser: string }
  | CaptureMessage
  | { type: "refresh_done"; request_id: string; results: RefreshResult[] }
  | { type: "pong"; id: string };

export type HostMessage =
  | { type: "hello_ack"; protocol_version: typeof PROTOCOL_VERSION }
  | { type: "refresh"; request_id: string; targets: Target[] }
  | { type: "ping"; id: string };

export interface RefreshHint {
  source: typeof BRIDGE_SOURCE;
  pageUrl: string;
  recipes: RequestRecipe[];
}

const openAiSharingSegments = new Set([
  "data_sharing", "data_controls", "complimentary_tokens", "sharing",
]);
const openAiBillingSegments = new Set(["credit_grants", "organization", "organizations"]);
const organizationQuery = ["organization", "organization_id", "org", "org_id"];
const sharingReadSuffix = /^(?:status|settings|eligibility|configuration|offers|limits)$/;
const authPagePath = /^(\/(?:login|signin\/challenge|signin|sign-in|auth|ServiceLogin|onboarding\/login|cdn-cgi\/challenge-platform))(?:\/|$)/i;
const openAiAuthApiPath = /^(\/(?:v1\/me|(?:v1\/)?onboarding\/login))(?:\/|$)/;
const sensitivePath = /(?:^|\/)(?:api[-_]?keys?|access[-_]?tokens?|secrets?|credentials?|passwords?)(?:\/|$)/i;
const credentialKey = /authorization|cookie|password|passwd|secret|bearer|credential|session|csrf|xsrf|privatekey|apikey|accesstoken|refreshtoken|idtoken|oauthtoken|authtoken|clienttoken|connectiontoken|paymentmethod|cardnumber|^key$|^token$|^(?:(?:secure|host)[13]?)?(?:p?apisid|sapisid|p?sid(?:cc|ts)?|hsid|ssid|lsid|gaps|osid)$/i;
const credentialValue = /\b(?:Bearer\s+[\w./+~=-]+|(?:SAPISIDHASH|SAPISID[13]PHASH)\s+\d+_[a-f\d]+|(?:sk|sess)-[\w-]{8,}|(?:ya29\.|eyJ)[\w.-]{8,}|AIza[\w-]{20,}|(?:1\/\/)[\w-]{8,})/gi;
const credentialAssignment = /(^|[\s?&#"'])\b(?:authorization|(?:set[-_ ]?)?cookie|password|passwd|(?:[\w-]*[-_])?secret|(?:__(?:secure|host)-[13]?)?(?:p?apisid|sapisid|p?sid(?:cc|ts)?|hsid|ssid|lsid|gaps|osid)|(?:access|refresh|id|auth|csrf|api)[-_ ]?(?:token|key)|session[-_ ]?(?:id|token)|token)["']?[ \t]*[:=][ \t]*\S[^\r\n]*/gim;

export function asRecord(value: unknown): Record<string, unknown> | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  return value as Record<string, unknown>;
}

export function byteLength(value: string): number {
  return encoder.encode(value).byteLength;
}

function safeHttpsUrl(value: unknown): URL | null {
  if (typeof value !== "string" || value.length > MAX_URL_LENGTH) return null;
  try {
    const url = new URL(value);
    const path = decodeURIComponent(url.pathname);
    if (
      url.protocol !== "https:" || url.username || url.password || url.port ||
      /[%\\?#\u0000-\u001f\u007f]/.test(path) || sensitivePath.test(path) || redact(path) !== path
    ) return null;
    return url;
  } catch {
    return null;
  }
}

function pathWithin(path: string, prefix: string): boolean {
  return path === prefix || path.startsWith(prefix + "/");
}

export function classifyApiUrl(value: string): Provider | null {
  const url = safeHttpsUrl(value);
  if (!url) return null;
  const path = decodeURIComponent(url.pathname);
  if (url.origin === OPENAI_API) {
    if (
      path.split("/").some((segment) => openAiBillingSegments.has(segment) || openAiSharingSegments.has(segment)) ||
      openAiAuthApiPath.test(path) || pathWithin(path, "/dashboard/billing") || pathWithin(path, "/v1/dashboard/billing")
    ) return "openai-platform";
  }
  if (url.origin === GOOGLE_API || (url.origin === GOOGLE_PAGE && path.startsWith("/m/billing"))) {
    return "google-cloud-billing";
  }
  return null;
}

export function isOpenAiCreditGrantsUrl(value: string): boolean {
  const url = safeHttpsUrl(value);
  return url?.origin === OPENAI_API && /^\/(?:v1\/)?dashboard\/billing\/credit_grants\/?$/.test(decodeURIComponent(url.pathname));
}

export function isOpenAiDataSharingUrl(value: string): boolean {
  const url = safeHttpsUrl(value);
  if (!url || url.origin !== OPENAI_API) return false;
  const segments = decodeURIComponent(url.pathname).split("/").filter(Boolean);
  const endpoint = segments.findIndex((segment) => openAiSharingSegments.has(segment));
  if (endpoint === -1 || !segments.slice(endpoint + 1).every((segment) => sharingReadSuffix.test(segment))) return false;
  const prefix = segments.slice(0, endpoint).join("/").replace(/^v1(?:\/|$)/, "");
  return /^(?:|dashboard(?:\/(?:organization|billing))?|organizations?(?:\/org-[A-Za-z0-9][A-Za-z0-9_-]*)?)$/.test(prefix);
}

export function classifyPageUrl(value: string): Provider | null {
  const url = safeHttpsUrl(value);
  if (!url) return null;
  const path = decodeURIComponent(url.pathname);
  if (
    url.origin === OPENAI_PAGE &&
    (path === "/settings/organization" || path === "/settings/organization/" ||
      pathWithin(path, "/settings/organization/billing") ||
      pathWithin(path, "/settings/organization/data-controls") ||
      authPagePath.test(path))
  ) return "openai-platform";
  if (url.origin === GOOGLE_PAGE && (pathWithin(path, "/billing") || authPagePath.test(path))) {
    return "google-cloud-billing";
  }
  return null;
}

export function normalizeIdentity(provider: Provider, value: unknown): string | null {
  if (typeof value !== "string" || value.length > 128) return null;
  if (provider === "openai-platform") return /^org-[A-Za-z0-9][A-Za-z0-9_-]*$/.test(value) ? value : null;
  const id = value.replace(/^billingAccounts\//i, "");
  return /^[a-f\d]{6}(?:-[a-f\d]{6}){2}$/i.test(id) ? id.toUpperCase() : null;
}

export function pageIdentity(value: string): string | null {
  const provider = classifyPageUrl(value);
  if (!provider) return null;
  const url = new URL(value);
  if (provider === "google-cloud-billing") {
    return normalizeIdentity(provider, decodeURIComponent(url.pathname).split("/")[2]);
  }
  for (const key of organizationQuery) {
    const identity = normalizeIdentity(provider, url.searchParams.get(key));
    if (identity) return identity;
  }
  return null;
}

export function billingPageUrl(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const page = sanitizePage({ url: value });
  return page && !authPagePath.test(decodeURIComponent(new URL(page.url).pathname)) ? page.url : null;
}

function redact(value: string): string {
  return value.replace(credentialAssignment, "$1[redacted]").replace(credentialValue, "[redacted]");
}

function sanitizeUrl(url: URL): string {
  return url.origin + url.pathname;
}

export function sanitizeApiUrl(value: string): string | null {
  const provider = classifyApiUrl(value);
  if (!provider) return null;
  const url = new URL(value);
  const authPath = provider === "openai-platform" ? openAiAuthApiPath.exec(decodeURIComponent(url.pathname))?.[1] : undefined;
  return authPath ? url.origin + authPath : sanitizeUrl(url);
}

export function sanitizePage(value: unknown): PageSnapshot | null {
  const record = asRecord(value);
  if (typeof record?.url !== "string" || !classifyPageUrl(record.url)) return null;
  const url = new URL(record.url);
  let title = typeof record.title === "string" ? record.title.slice(0, 512) : "";
  let text = typeof record.text === "string" ? record.text.slice(0, 256 * 1024) : "";
  const authPath = authPagePath.exec(decodeURIComponent(url.pathname))?.[1];
  if (authPath) {
    const challenge = /just a moment|verify you are human|checking your browser|cf-turnstile|recaptcha|verify it's you|2-step verification/gi;
    title = title.match(challenge)?.join(" ") ?? "";
    text = text.match(challenge)?.join("\n") ?? "";
  }
  const identity = !authPath && url.origin === OPENAI_PAGE ? pageIdentity(record.url) : null;
  const query = identity ? "?organization=" + identity : "";
  return { url: url.origin + (authPath ?? url.pathname) + query, title: redact(title), text: redact(text) };
}

function cleanJson(value: unknown, depth = 0): unknown {
  if (depth > 64) return null;
  if (typeof value === "string") return redact(value);
  if (Array.isArray(value)) return value.map((item: unknown) => cleanJson(item, depth + 1));
  const record = asRecord(value);
  if (!record) return value;
  return Object.fromEntries(Object.entries(record).flatMap(([key, item]) => {
    if (credentialKey.test(key.replace(/[^a-z\d]/gi, "")) || redact(key) !== key) return [];
    return [[key, cleanJson(item, depth + 1)]];
  }));
}

const orgIdFields = new Set(["id", "active_org_id", "default_org", "org_id", "organization_id"]);
const orgContainers = new Set(["organization", "organizations", "orgs", "data", "items", "user"]);

function cleanOrgEvidence(value: unknown, depth = 0): unknown {
  if (depth > 16) return null;
  if (Array.isArray(value)) return value.map((item: unknown) => cleanOrgEvidence(item, depth + 1));
  const record = asRecord(value);
  if (!record) return normalizeIdentity("openai-platform", value);
  return Object.fromEntries(Object.entries(record).flatMap(([key, item]) => {
    if (orgIdFields.has(key)) {
      const identity = normalizeIdentity("openai-platform", item);
      return identity ? [[key, identity]] : [];
    }
    if (key === "is_default" && typeof item === "boolean") return [[key, item]];
    return orgContainers.has(key) ? [[key, cleanOrgEvidence(item, depth + 1)]] : [];
  }));
}

function cleanResponseBody(body: string, orgEvidenceOnly: boolean): string {
  if (body.length > MAX_BODY_BYTES || byteLength(body) > MAX_BODY_BYTES) return "";
  if (!body.trim()) return "";
  const trimmed = body.trimStart();
  const json = trimmed.replace(/^\)\]\}'(?:\r?\n)?/, "");
  try {
    const value: unknown = JSON.parse(json);
    const result = JSON.stringify(orgEvidenceOnly ? cleanOrgEvidence(value) : cleanJson(value));
    return byteLength(result) <= MAX_BODY_BYTES ? result : "";
  } catch {
    return orgEvidenceOnly || /^[{[<]/.test(json) ? "" : redact(body);
  }
}

export function sanitizeResponse(value: unknown): ObservedResponse | null {
  const record = asRecord(value);
  if (typeof record?.url !== "string" || typeof record.status !== "number" || typeof record.body !== "string") return null;
  const provider = classifyApiUrl(record.url);
  if (!provider || !Number.isInteger(record.status) || record.status < 100 || record.status > 599) return null;
  const url = new URL(record.url);
  const path = decodeURIComponent(url.pathname);
  const segments = path.split("/");
  const authPath = provider === "openai-platform" ? openAiAuthApiPath.exec(path)?.[1] : undefined;
  const orgEvidenceOnly = provider === "openai-platform" &&
    (authPath !== undefined || !segments.includes("credit_grants") &&
      !segments.some((segment) => openAiSharingSegments.has(segment)) &&
      segments.some((segment) => segment === "organization" || segment === "organizations"));
  return {
    url: url.origin + (authPath ?? url.pathname),
    status: record.status,
    requestOrgHeader: record.status >= 200 && record.status < 300 &&
      (isOpenAiCreditGrantsUrl(record.url) || isOpenAiDataSharingUrl(record.url))
      ? normalizeIdentity("openai-platform", record.requestOrgHeader) : null,
    body: cleanResponseBody(record.body, orgEvidenceOnly),
  };
}

export function isTextContentType(value: string | null): boolean {
  const type = value?.split(";", 1)[0]?.trim().toLowerCase();
  return !!type && (/^text\//.test(type) || /(?:\/|\+)json$/.test(type) ||
    type === "application/json+protobuf" || /^(?:application\/)(?:x-)?javascript$/.test(type));
}

export async function readResponseText(response: Response): Promise<string | null> {
  if (!response.body || !isTextContentType(response.headers.get("content-type"))) return null;
  const declaredSize = Number(response.headers.get("content-length"));
  if (declaredSize > MAX_BODY_BYTES) {
    void response.body.cancel().catch(() => {});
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
        void reader.cancel().catch(() => {});
        return null;
      }
      parts.push(decoder.decode(value, { stream: true }));
    }
  } catch {
    void reader.cancel().catch(() => {});
    return null;
  } finally {
    reader.releaseLock();
  }
}

const googleReadResource = /^(?:account|overview|credits?|transactions|alerts|budgets|costs?|reports?|free[-_]?trial|info|summary|subscriptions|paymentoverview|paymentsettings)$/i;
const googleReadRpc = /^(?:GetBillingAccount|GetBillingAccountCredit(?:s|Balance)?|GetBillingAccountSummary|GetBillingAccountTrial|GetCreditBalance|GetCredits|GetFreeTrial|ListBillingAccountCredits|ListCredits|ListTransactions)$/i;
const googleAccountField = /^(?:billingAccount(?:Id|Name)?|billing_account(?:_id|_name)?|name|accountId|account_id)$/;
const googleQueryFields = new Map<string, RegExp>([
  ["alt", /^(?:json|proto)$/],
  ["authuser", /^\d{1,3}$/],
  ["hl", /^[a-z]{2,3}(?:-[A-Z]{2})?$/],
  ["prettyPrint", /^(?:true|false)$/],
  ["pageSize", /^\d{1,4}$/],
]);

function googleRecipeUrl(url: URL): { pathIdentity: string | null; readResource: boolean; readRpc: boolean } {
  const path = decodeURIComponent(url.pathname);
  const match = url.origin === GOOGLE_PAGE
    ? /^\/m\/billing\/([^/]+)(?:\/([^/]+))?\/?$/.exec(path)
    : /^\/(?:v[\w.]+\/)?billingAccounts\/([^/:]+)(?:(?:\/|:)([^/]+))?\/?$/.exec(path);
  const operation = match?.[2];
  const pathIdentity = normalizeIdentity("google-cloud-billing", match?.[1]);
  const rpc = path.split(/[/:]/).at(-1) ?? "";
  return {
    pathIdentity,
    readResource: !!pathIdentity && (!operation || googleReadResource.test(operation)),
    readRpc: googleReadRpc.test(rpc),
  };
}

function googleRecipeBody(value: string, identity: string): string | null {
  if (value.length > MAX_REQUEST_BODY || byteLength(value) > MAX_REQUEST_BODY) return null;
  try {
    const record = asRecord(JSON.parse(value));
    if (!record) return null;
    let accountSeen = false;
    for (const [key, item] of Object.entries(record)) {
      if (googleAccountField.test(key)) {
        if (normalizeIdentity("google-cloud-billing", item) !== identity) return null;
        accountSeen = true;
      } else if (key === "pageSize" || key === "page_size") {
        if (typeof item !== "number" || !Number.isInteger(item) || item < 1 || item > 1000) return null;
      } else {
        return null;
      }
    }
    return accountSeen ? JSON.stringify(record) : null;
  } catch {
    return null;
  }
}

export function sanitizeRecipe(value: unknown): RequestRecipe | null {
  const record = asRecord(value);
  if (typeof record?.url !== "string" || typeof record.method !== "string") return null;
  const provider = classifyApiUrl(record.url);
  if (!provider || record.provider !== provider) return null;
  const url = new URL(record.url);
  url.hash = "";
  const method = record.method.toUpperCase();
  const identityHint = normalizeIdentity(provider, record.identityHint);
  if (record.identityHint != null && !identityHint) return null;
  if (provider === "openai-platform") {
    if (method !== "GET" || !isOpenAiDataSharingUrl(record.url)) return null;
    const pathIdentity = decodeURIComponent(url.pathname).split("/")
      .map((segment) => normalizeIdentity(provider, segment)).find((identity) => identity !== null) ?? null;
    if (identityHint && pathIdentity && identityHint !== pathIdentity) return null;
    return { provider, identityHint: pathIdentity ?? identityHint, url: sanitizeUrl(url), method, contentType: null, requestBody: null, authUser: null };
  }

  for (const [key, param] of url.searchParams) {
    if (!googleQueryFields.get(key)?.test(param) || url.searchParams.getAll(key).length !== 1) return null;
  }
  const authUser = typeof record.authUser === "string" && /^\d{1,3}$/.test(record.authUser)
    ? record.authUser : url.searchParams.get("authuser");
  if (url.searchParams.has("authuser") && authUser !== url.searchParams.get("authuser")) return null;
  const { pathIdentity, readResource, readRpc } = googleRecipeUrl(url);
  if (pathIdentity && identityHint && pathIdentity !== identityHint) return null;
  const identity = pathIdentity ?? identityHint;
  if (!identity) return null;
  if ((method === "GET" || method === "HEAD") && readResource) {
    return { provider, identityHint: identity, url: url.href, method, contentType: null, requestBody: null, authUser };
  }
  if (
    method === "POST" && readRpc && typeof record.requestBody === "string" &&
    typeof record.contentType === "string" && /^application\/json(?:\+protobuf)?(?:\s*;\s*charset=utf-8)?$/i.test(record.contentType)
  ) {
    const requestBody = googleRecipeBody(record.requestBody, identity);
    const contentType = record.contentType.split(";", 1)[0]?.trim().toLowerCase() ?? null;
    if (requestBody) return { provider, identityHint: identity, url: url.href, method, contentType, requestBody, authUser };
  }
  return null;
}

export function makeCapture(input: {
  requestId: string | null;
  provider: Provider;
  identity: string | null;
  capturedAt: number;
  page: unknown;
  responses: unknown[];
}): CaptureMessage | null {
  const page = sanitizePage(input.page);
  if (!page || classifyPageUrl(page.url) !== input.provider || !Number.isSafeInteger(input.capturedAt) || input.capturedAt < 0) return null;
  const inUrl = pageIdentity(page.url);
  const requested = normalizeIdentity(input.provider, input.identity);
  if (input.identity !== null && !requested) return null;
  if (requested && inUrl && requested !== inUrl) return null;

  const knownIdentity = requested ?? inUrl;
  const responses: CaptureMessage["responses"] = [];
  let bytes = 0;
  for (const value of input.responses.slice(-256).reverse()) {
    const response = sanitizeResponse(value);
    if (!response || classifyApiUrl(response.url) !== input.provider ||
        (knownIdentity && response.requestOrgHeader && response.requestOrgHeader !== knownIdentity)) continue;
    const wire = {
      url: response.url,
      status: response.status,
      request_org_header: response.requestOrgHeader,
      body: response.body,
    };
    bytes += byteLength(JSON.stringify(wire)) + 1;
    if (bytes > MAX_BRIDGE_FRAME_BYTES) break;
    responses.push(wire);
  }
  responses.reverse();

  for (;;) {
    const orgs = new Set(responses.flatMap(({ url, request_org_header }) =>
      request_org_header && isOpenAiCreditGrantsUrl(url) ? [request_org_header] : []));
    const capture: CaptureMessage = {
      type: "capture",
      request_id: input.requestId,
      provider: input.provider,
      identity: knownIdentity ?? (orgs.size === 1 ? [...orgs][0] ?? null : null),
      captured_at: input.capturedAt,
      page,
      responses,
      observed_orgs: [...orgs],
    };
    if (byteLength(JSON.stringify(capture)) <= MAX_BRIDGE_FRAME_BYTES) return capture;
    if (!responses.length) return null;
    responses.shift();
  }
}

function messageId(value: unknown): value is string {
  return typeof value === "string" && /^[a-z\d._:-]{1,128}$/i.test(value);
}

export function parseHostMessage(value: unknown): HostMessage | null {
  const record = asRecord(value);
  if (!record) return null;
  if (record.type === "ping" && messageId(record.id)) return { type: "ping", id: record.id };
  if (record.type === "hello_ack" && record.protocol_version === PROTOCOL_VERSION) {
    return { type: "hello_ack", protocol_version: PROTOCOL_VERSION };
  }
  if (record.type !== "refresh" || !messageId(record.request_id)) return null;
  if (!Array.isArray(record.targets) || record.targets.length > 256) return null;
  const targets: Target[] = [];
  for (const item of record.targets) {
    const target = asRecord(item);
    if (
      !target || !messageId(target.account_id) ||
      (target.provider !== "openai-platform" && target.provider !== "google-cloud-billing") ||
      typeof target.identity !== "string" || target.identity.length > 128
    ) return null;
    targets.push({ account_id: target.account_id, provider: target.provider, identity: target.identity });
  }
  return { type: "refresh", request_id: record.request_id, targets };
}
