// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import {
  BRIDGE_SOURCE,
  MAIN_SOURCE,
  OPENAI_AUTH_STORAGE_KEY,
  OPENAI_PAGE,
  OPENAI_SESSION_QUERY_SOURCE,
  OPENAI_SESSION_SOURCE,
  asRecord,
  billingPageUrl,
  classifyPageUrl,
  extractOpenAiAccessToken,
  sanitizeRecipe,
  type RefreshHint,
  type RequestRecipe,
} from "./protocol";

const isTopFrame = window === window.top;
const isOpenAiOrigin = location.origin === OPENAI_PAGE;
const isOpenAiTopFrame = isTopFrame && isOpenAiOrigin;
const allowRefreshHints = isTopFrame || !isOpenAiOrigin;

const recipes = new Map<string, RequestRecipe>();
let route: string | null = null;
let sent = false;
let quietTimer: number | undefined;
let deadline: number | undefined;
let lastOpenAiToken: string | null | undefined;

function readOpenAiToken(): string | null {
  try {
    return extractOpenAiAccessToken(window.localStorage.getItem(OPENAI_AUTH_STORAGE_KEY));
  } catch {
    return null;
  }
}

function sendOpenAiToken(accessToken: string | null): void {
  lastOpenAiToken = accessToken;
  void chrome.runtime.sendMessage({ source: OPENAI_SESSION_SOURCE, accessToken }).catch(() => {
    lastOpenAiToken = undefined;
  });
}

function syncOpenAiSession(fromStorageEvent = false): void {
  if (!isOpenAiTopFrame) return;
  const token = readOpenAiToken();
  if (token !== null) {
    if (token !== lastOpenAiToken) sendOpenAiToken(token);
    return;
  }
  const isAuthPage = classifyPageUrl(location.href) === "openai-platform" && billingPageUrl(location.href) === null;
  if (fromStorageEvent || typeof lastOpenAiToken === "string" || (isAuthPage && lastOpenAiToken !== null)) {
    sendOpenAiToken(null);
  }
}

function checkNavigation(): boolean {
  if (!allowRefreshHints) return false;
  const current = billingPageUrl(location.href);
  if (current === route) return false;
  route = current;
  recipes.clear();
  sent = false;
  return true;
}

function flush(): void {
  window.clearTimeout(quietTimer);
  window.clearTimeout(deadline);
  quietTimer = undefined;
  deadline = undefined;
  checkNavigation();
  if (!route || (!isTopFrame && !recipes.size) || (sent && !recipes.size) || (document.readyState === "loading" && !recipes.size)) return;
  const hint: RefreshHint = { source: BRIDGE_SOURCE, pageUrl: route, recipes: [...recipes.values()] };
  recipes.clear();
  sent = true;
  void chrome.runtime.sendMessage(hint).catch(() => {
    if (route === hint.pageUrl) sent = false;
  });
}

function schedule(): void {
  if (!route) return;
  window.clearTimeout(quietTimer);
  quietTimer = window.setTimeout(flush, 450);
  deadline ??= window.setTimeout(flush, 2000);
}

function navigation(): void {
  syncOpenAiSession();
  if (checkNavigation()) schedule();
}

if (allowRefreshHints) {
  window.addEventListener("message", (event: MessageEvent<unknown>) => {
    if (event.source !== window || event.origin !== location.origin) return;
    const data = asRecord(event.data);
    if (data?.source !== MAIN_SOURCE) return;
    navigation();
    if (!route || route !== data.pageUrl) return;
    const provider = classifyPageUrl(route);
    const recipe = sanitizeRecipe(data.recipe);
    if (recipe ? recipe.provider !== provider : provider !== "openai-platform" || data.recipe !== null) return;
    if (recipe) {
      const key = JSON.stringify([recipe.method, recipe.url, recipe.identityHint, recipe.requestBody, recipe.authUser]);
      recipes.delete(key);
      recipes.set(key, recipe);
      if (recipes.size > 32) {
        const oldest = recipes.keys().next().value;
        if (oldest !== undefined) recipes.delete(oldest);
      }
    }
    sent = false;
    schedule();
  });

  window.addEventListener("popstate", navigation);
  window.addEventListener("hashchange", navigation);
  window.addEventListener("pageshow", () => {
    syncOpenAiSession();
    checkNavigation();
    schedule();
  });
  document.addEventListener("DOMContentLoaded", () => {
    syncOpenAiSession();
    checkNavigation();
    schedule();
  }, { once: true });
  window.setInterval(navigation, 750);
  navigation();
}

if (isOpenAiTopFrame) {
  window.addEventListener("storage", (event: StorageEvent) => {
    if (event.key === OPENAI_AUTH_STORAGE_KEY || event.key === null) syncOpenAiSession(true);
  });
  chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
    const record = asRecord(message);
    if (record?.source !== OPENAI_SESSION_QUERY_SOURCE) return;
    const accessToken = readOpenAiToken();
    lastOpenAiToken = accessToken;
    sendResponse({ source: OPENAI_SESSION_SOURCE, accessToken });
  });
}
