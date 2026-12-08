// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import {
  BACKGROUND_SOURCE,
  BRIDGE_SOURCE,
  MAIN_SOURCE,
  MAX_BUFFER_BYTES,
  asRecord,
  byteLength,
  classifyApiUrl,
  classifyPageUrl,
  normalizeIdentity,
  sanitizePage,
  sanitizeRecipe,
  sanitizeResponse,
  type BridgeSnapshot,
  type ObservedResponse,
  type PageSnapshot,
  type RequestRecipe,
} from "./protocol";

const responses: { response: ObservedResponse; bytes: number }[] = [];
const observedOrgs = new Set<string>();
const recipes = new Map<string, RequestRecipe>();
let responseBytes = 0;
let route: string | null = null;
let revision = 0;
let sentRevision = -1;
let sentPage: PageSnapshot | null = null;
let quietTimer: number | undefined;
let deadline: number | undefined;

function snapshot(page = sanitizePage({
  url: location.href,
  title: document.title,
  text: document.body?.innerText ?? "",
})): BridgeSnapshot | null {
  if (!page) return null;
  return {
    source: BRIDGE_SOURCE,
    page,
    responses: responses.map(({ response }) => response),
    observedOrgs: [...observedOrgs],
    recipes: [...recipes.values()],
  };
}

function checkNavigation(): boolean {
  const current = sanitizePage({ url: location.href })?.url ?? null;
  if (current === route) return false;
  route = current;
  responses.length = 0;
  responseBytes = 0;
  observedOrgs.clear();
  recipes.clear();
  revision++;
  sentPage = null;
  return true;
}

function flush(): void {
  window.clearTimeout(quietTimer);
  window.clearTimeout(deadline);
  quietTimer = undefined;
  deadline = undefined;
  checkNavigation();
  if (!route || (document.readyState === "loading" && revision <= 1)) return;
  const capture = snapshot();
  if (!capture) return;
  const { page } = capture;
  if (
    sentRevision === revision && sentPage?.url === page.url &&
    sentPage.title === page.title && sentPage.text === page.text
  ) return;
  const previousRevision = revision;
  sentRevision = previousRevision;
  sentPage = page;
  void chrome.runtime.sendMessage(capture).catch(() => {
    if (sentRevision === previousRevision && sentPage === page) sentPage = null;
  });
}

function schedule(): void {
  if (!route) return;
  window.clearTimeout(quietTimer);
  quietTimer = window.setTimeout(flush, 450);
  deadline ??= window.setTimeout(flush, 2000);
}

function navigation(): void {
  if (checkNavigation()) schedule();
}

window.addEventListener("message", (event: MessageEvent<unknown>) => {
  if (event.source !== window || event.origin !== location.origin) return;
  const data = asRecord(event.data);
  if (data?.source !== MAIN_SOURCE) return;
  navigation();
  if (!route || route !== data.pageUrl) return;
  const provider = classifyPageUrl(route);
  if (!provider) return;

  const response = sanitizeResponse(data.response);
  if (response && classifyApiUrl(response.url) === provider) {
    const bytes = byteLength(response.body) + byteLength(response.url) +
      byteLength(response.requestOrgHeader ?? "") + 32;
    responses.push({ response, bytes });
    responseBytes += bytes;
    while (responseBytes > MAX_BUFFER_BYTES || responses.length > 256) {
      responseBytes -= responses.shift()?.bytes ?? 0;
    }
  }

  if (provider === "openai-platform") {
    const org = normalizeIdentity(provider, data.requestOrgHeader ?? response?.requestOrgHeader);
    if (org && observedOrgs.size < 256) observedOrgs.add(org);
  }

  const recipe = sanitizeRecipe(data.recipe);
  if (recipe?.provider === provider) {
    const key = JSON.stringify([recipe.method, recipe.url, recipe.identityHint, recipe.requestBody, recipe.authUser]);
    recipes.delete(key);
    recipes.set(key, recipe);
    if (recipes.size > 32) {
      const oldest = recipes.keys().next().value;
      if (oldest !== undefined) recipes.delete(oldest);
    }
  }

  revision++;
  schedule();
});

chrome.runtime.onMessage.addListener((message, sender, sendResponse) => {
  const data = asRecord(message);
  if (sender.id !== chrome.runtime.id || data?.source !== BACKGROUND_SOURCE || data.type !== "snapshot") return;
  navigation();
  sendResponse(snapshot());
});

const observer = new MutationObserver(() => {
  checkNavigation();
  schedule();
});
observer.observe(document, { childList: true, subtree: true, characterData: true });
window.addEventListener("popstate", navigation);
window.addEventListener("hashchange", navigation);
window.addEventListener("pageshow", () => {
  checkNavigation();
  schedule();
});
document.addEventListener("DOMContentLoaded", () => {
  checkNavigation();
  schedule();
}, { once: true });
window.setInterval(navigation, 750);
navigation();
