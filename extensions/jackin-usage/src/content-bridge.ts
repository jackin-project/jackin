// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { BRIDGE_SOURCE, MAIN_SOURCE, asRecord, billingPageUrl, classifyPageUrl, sanitizeRecipe, type RefreshHint, type RequestRecipe } from "./protocol";

const recipes = new Map<string, RequestRecipe>();
let route: string | null = null;
let sent = false;
let quietTimer: number | undefined;
let deadline: number | undefined;

function checkNavigation(): boolean {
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
  if (!route || (sent && !recipes.size) || (document.readyState === "loading" && !recipes.size)) return;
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
  if (checkNavigation()) schedule();
}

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
  checkNavigation();
  schedule();
});
document.addEventListener("DOMContentLoaded", () => {
  checkNavigation();
  schedule();
}, { once: true });
window.setInterval(navigation, 750);
navigation();
