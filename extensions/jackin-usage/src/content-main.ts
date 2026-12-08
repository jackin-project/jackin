// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import {
  classifyApiUrl,
  isTextContentType,
  MAIN_SOURCE,
  normalizeIdentity,
  pageIdentity,
  readResponseText,
  sanitizePage,
  sanitizeRecipe,
  sanitizeResponse,
  type Provider,
} from "./protocol";

const MAX_REQUEST_BYTES = 64 * 1024;
const encoder = new TextEncoder();
const observedHeaders = new Set(["content-type", "openai-organization", "x-goog-authuser"]);

interface ObservedRequest {
  url: string;
  pageUrl: string | null;
  provider: Provider;
  identityHint: string | null;
  method: string;
  contentType: string | null;
  hasOrgHeader: boolean;
  requestOrgHeader: string | null;
  authUser: string | null;
}

function requestUrl(value: string | URL): string {
  const url = new URL(value, document.baseURI);
  url.hash = "";
  return url.href;
}

function observePage(provider: Provider): Pick<ObservedRequest, "pageUrl" | "identityHint"> {
  const pageUrl = sanitizePage({ url: window.location.href })?.url ?? null;
  const identityHint = pageUrl ? normalizeIdentity(provider, pageIdentity(pageUrl)) : null;
  return { pageUrl, identityHint };
}

function observeRequest(value: string | URL, method: string): ObservedRequest | null {
  const url = requestUrl(value);
  const provider = classifyApiUrl(url);
  if (!provider) return null;
  return {
    url,
    provider,
    ...observePage(provider),
    method: method.toUpperCase(),
    contentType: null,
    hasOrgHeader: false,
    requestOrgHeader: null,
    authUser: null,
  };
}

function observeHeader(request: ObservedRequest, name: string, value: string): void {
  value = value.trim();
  switch (name.toLowerCase()) {
    case "content-type":
      request.contentType = request.contentType ? `${request.contentType}, ${value}` : value;
      break;
    case "openai-organization":
      if (request.provider === "openai-platform") {
        request.requestOrgHeader = request.hasOrgHeader ? null : normalizeIdentity(request.provider, value);
        request.hasOrgHeader = true;
      }
      break;
    case "x-goog-authuser":
      if (request.provider === "google-cloud-billing") {
        request.authUser = request.authUser ? `${request.authUser}, ${value}` : value;
      }
      break;
  }
}

function observeFetchHeaders(request: ObservedRequest, headers: HeadersInit | undefined): void {
  if (headers instanceof Headers) {
    for (const name of observedHeaders) {
      const value = headers.get(name);
      if (value !== null) observeHeader(request, name, value);
    }
  } else if (Array.isArray(headers)) {
    for (const header of headers) {
      const name = header[0];
      if (name !== undefined && observedHeaders.has(name.toLowerCase()) && header[1] !== undefined) {
        observeHeader(request, name, header[1]);
      }
    }
  } else if (headers) {
    for (const name of Object.keys(headers)) {
      if (!observedHeaders.has(name.toLowerCase())) continue;
      const value = headers[name];
      if (value !== undefined) observeHeader(request, name, value);
    }
  }
}

function bounded(value: string): string | undefined {
  if (value.length <= MAX_REQUEST_BYTES && encoder.encode(value).byteLength <= MAX_REQUEST_BYTES) {
    return value;
  }
  return undefined;
}

async function readRequestBody(
  request: ObservedRequest,
  body: BodyInit | Document | null,
): Promise<string | null | undefined> {
  if (request.provider !== "google-cloud-billing" || body === null) return null;
  if (typeof body === "string") {
    request.contentType ??= "text/plain;charset=UTF-8";
    return bounded(body);
  }
  if (body instanceof URLSearchParams) {
    request.contentType ??= "application/x-www-form-urlencoded;charset=UTF-8";
    return bounded(body.toString());
  }
  if (body instanceof Blob && body.size <= MAX_REQUEST_BYTES) {
    request.contentType ??= body.type || null;
    return isTextContentType(request.contentType) ? bounded(await body.text()) : undefined;
  }
  if (!(body instanceof ReadableStream) || !isTextContentType(request.contentType)) return undefined;

  const reader = body.getReader();
  const decoder = new TextDecoder();
  let text = "";
  let bytes = 0;
  try {
    for (;;) {
      const chunk = await reader.read();
      if (chunk.done) return text + decoder.decode();
      bytes += chunk.value.byteLength;
      if (bytes > MAX_REQUEST_BYTES) return undefined;
      text += decoder.decode(chunk.value, { stream: true });
    }
  } finally {
    void reader.cancel().catch(() => undefined);
    reader.releaseLock();
  }
}

function publish(
  request: ObservedRequest,
  responseUrl: string,
  status: number,
  body: string | null,
  requestBody: string | null | undefined,
  redirected = false,
): void {
  const url = responseUrl ? requestUrl(responseUrl) : request.url;
  if (classifyApiUrl(url) !== request.provider || status === 0) return;
  const response = body === null && status !== 401 && status !== 403
    ? null
    : sanitizeResponse({ url, status, requestOrgHeader: request.requestOrgHeader, body: body ?? "" });
  const recipe = !redirected && url === request.url && status >= 200 && status < 300 &&
      requestBody !== undefined
    ? sanitizeRecipe({
      provider: request.provider,
      identityHint: request.requestOrgHeader ?? request.identityHint,
      url: request.url,
      method: request.method,
      contentType: request.contentType,
      requestBody,
      authUser: request.authUser,
    })
    : null;
  if (response || recipe || request.requestOrgHeader) {
    window.postMessage({
      source: MAIN_SOURCE,
      pageUrl: request.pageUrl,
      response,
      recipe,
      requestOrgHeader: request.requestOrgHeader,
    }, window.location.origin);
  }
}

async function captureFetch(
  result: Promise<Response>,
  request: ObservedRequest,
  requestBody: Promise<string | null | undefined>,
): Promise<void> {
  const response = await result;
  if (response.url && classifyApiUrl(response.url) !== request.provider) return;
  const body = isTextContentType(response.headers.get("Content-Type"))
    ? await readResponseText(response.clone())
    : null;
  publish(request, response.url, response.status, body, await requestBody, response.redirected);
}

const nativeFetch = window.fetch;
window.fetch = function (this: Window, ...args: [RequestInfo | URL, RequestInit?]): Promise<Response> {
  let request: ObservedRequest | null = null;
  let requestBody: Promise<string | null | undefined> = Promise.resolve(undefined);
  try {
    const [input, init] = args;
    const original = input instanceof Request ? input : null;
    const url = input instanceof Request ? input.url : input;
    request = observeRequest(url, init?.method ?? original?.method ?? "GET");
    if (request) {
      observeFetchHeaders(request, init?.headers ?? original?.headers);
      if (request.provider !== "google-cloud-billing" || request.method === "GET" || request.method === "HEAD") {
        requestBody = Promise.resolve(null);
      } else if (init?.body != null) {
        if (!(init.body instanceof ReadableStream)) {
          requestBody = readRequestBody(request, init.body).catch(() => undefined);
        }
      } else if (!original?.body) {
        requestBody = Promise.resolve(null);
      } else if (isTextContentType(request.contentType)) {
        requestBody = readRequestBody(request, original.clone().body).catch(() => undefined);
      }
    }
  } catch {
    request = null;
  }
  const result: Promise<Response> = Reflect.apply(nativeFetch, this, args);
  if (request) void captureFetch(result, request, requestBody).catch(() => undefined);
  return result;
};

const requests = new WeakMap<XMLHttpRequest, { request: ObservedRequest; onEnd?: EventListener }>();
const xhr = XMLHttpRequest.prototype;
const nativeOpen = xhr.open;
const nativeSetRequestHeader = xhr.setRequestHeader;
const nativeSend = xhr.send;
const addListener = EventTarget.prototype.addEventListener;
const removeListener = EventTarget.prototype.removeEventListener;

xhr.open = function (
  this: XMLHttpRequest,
  ...args: [string, string | URL, boolean?, (string | null)?, (string | null)?]
): void {
  const previous = requests.get(this);
  let request: ObservedRequest | null = null;
  if (args[3] == null && args[4] == null) {
    try {
      request = observeRequest(args[1], args[0]);
    } catch {
      request = null;
    }
  }
  if (request) requests.set(this, { request });
  else requests.delete(this);
  try {
    Reflect.apply(nativeOpen, this, args);
  } catch (error) {
    if (previous) requests.set(this, previous);
    else requests.delete(this);
    throw error;
  }
  if (previous?.onEnd) removeListener.call(this, "loadend", previous.onEnd, true);
};

xhr.setRequestHeader = function (this: XMLHttpRequest, ...args: [string, string]): void {
  Reflect.apply(nativeSetRequestHeader, this, args);
  const request = requests.get(this)?.request;
  if (request) {
    try {
      if (observedHeaders.has(args[0].toLowerCase())) observeHeader(request, args[0], args[1]);
    } catch {
      return;
    }
  }
};

function xhrResponseText(result: XMLHttpRequest): string | null {
  if (!isTextContentType(result.getResponseHeader("Content-Type"))) return null;
  switch (result.responseType) {
    case "":
    case "text":
      return result.responseText;
    case "json":
      return result.response === null ? null : JSON.stringify(result.response) ?? null;
    default:
      return null;
  }
}

xhr.send = function (this: XMLHttpRequest, ...args: [(Document | XMLHttpRequestBodyInit | null)?]): void {
  const observed = requests.get(this);
  if (!observed || observed.onEnd) {
    Reflect.apply(nativeSend, this, args);
    return;
  }
  const sentRequest = { ...observed.request, ...observePage(observed.request.provider) };
  const body = sentRequest.method === "GET" || sentRequest.method === "HEAD" ? null : args[0] ?? null;
  const requestBody = readRequestBody(sentRequest, body).catch(() => undefined);
  const onEnd = (event: Event) => {
    if (!event.isTrusted) return;
    removeListener.call(this, "loadend", onEnd, true);
    observed.onEnd = undefined;
    if (requests.get(this) !== observed) return;
    try {
      const { responseURL, status } = this;
      const responseBody = xhrResponseText(this);
      void requestBody.then((sentBody) => {
        publish(sentRequest, responseURL, status, responseBody, sentBody);
      }).catch(() => undefined);
    } catch {
      return;
    }
  };
  addListener.call(this, "loadend", onEnd, true);
  observed.onEnd = onEnd;
  try {
    Reflect.apply(nativeSend, this, args);
  } catch (error) {
    removeListener.call(this, "loadend", onEnd, true);
    observed.onEnd = undefined;
    throw error;
  }
};
