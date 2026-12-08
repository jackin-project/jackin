// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "bun:test";
import { classifyApiUrl, classifyPageUrl, makeCapture, normalizeIdentity, parseHostMessage, sanitizeRecipe } from "./protocol";

test("allowlists provider billing and authentication endpoints", () => {
  for (const path of [
    "/dashboard/billing/credit_grants",
    "/v1/dashboard/data_sharing/status",
    "/dashboard/organization/data_controls",
    "/dashboard/organization/complimentary_tokens",
    "/dashboard/organization/sharing",
    "/v1/organizations",
    "/v1/me",
    "/onboarding/login",
  ]) {
    expect(classifyApiUrl("https://api.openai.com" + path)).toBe("openai-platform");
  }
  expect(classifyApiUrl("https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits")).toBe("google-cloud-billing");
  expect(classifyApiUrl("https://cloudbilling.clients6.google.com/v1/billingAccounts")).toBe("google-cloud-billing");

  for (const url of [
    "http://api.openai.com/v1/me",
    "https://api.openai.com.example.test/v1/me",
    "https://api.openai.com:444/v1/me",
    "https://api.openai.com@example.test/v1/me",
    "https://user:password@api.openai.com/v1/me",
    "https://api.openai.com/v1/models?next=/v1/me",
    "https://api.openai.com/v1/organizations/org-a/api_keys",
    "https://api.openai.com/v1/measurement",
    "https://api.openai.com/dashboard/billing-history",
    "https://console.cloud.google.com/compute/instances",
  ]) {
    expect(classifyApiUrl(url)).toBeNull();
  }
});

test("captures only relevant provider pages and normalizes validated identities", () => {
  expect(classifyPageUrl("https://platform.openai.com/settings/organization/billing/credit-grants")).toBe("openai-platform");
  expect(classifyPageUrl("https://platform.openai.com/settings/organization/data-controls/sharing")).toBe("openai-platform");
  expect(classifyPageUrl("https://platform.openai.com/login")).toBe("openai-platform");
  expect(classifyPageUrl("https://console.cloud.google.com/billing/012345-ABCDEF-678901")).toBe("google-cloud-billing");
  expect(classifyPageUrl("https://platform.openai.com/settings/profile")).toBeNull();
  expect(classifyPageUrl("https://console.cloud.google.com/billing-unrelated")).toBeNull();
  expect(normalizeIdentity("google-cloud-billing", "billingAccounts/012345-abcdef-678901")).toBe("012345-ABCDEF-678901");
  expect(normalizeIdentity("google-cloud-billing", "../ABCDEF")).toBeNull();
  expect(normalizeIdentity("openai-platform", "org-AbC123")).toBe("org-AbC123");
  expect(normalizeIdentity("openai-platform", "org-../../other")).toBeNull();
});

const googleRecipe = {
  provider: "google-cloud-billing",
  identityHint: "billingAccounts/012345-abcdef-678901",
  url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits?authuser=1",
  method: "GET",
  contentType: null,
  requestBody: null,
  authUser: "1",
};

test("serializes only approved recipe fields with an account-bound read URL", () => {
  const recipe = sanitizeRecipe({
    ...googleRecipe,
    headers: { Authorization: "Bearer fixture-authorization", Cookie: "SID=fixture-cookie" },
    Authorization: "Bearer fixture-authorization",
    Cookie: "SID=fixture-cookie",
    requestBody: "password=fixture-password",
  });
  expect(recipe).toEqual({ ...googleRecipe, identityHint: "012345-ABCDEF-678901" });
  const serialized = JSON.stringify(recipe);
  for (const secret of ["Authorization", "Cookie", "fixture-authorization", "fixture-cookie", "fixture-password"]) {
    expect(serialized).not.toContain(secret);
  }
  expect(sanitizeRecipe({ ...googleRecipe, method: "DELETE" })).toBeNull();
  expect(sanitizeRecipe({ ...googleRecipe, url: googleRecipe.url.replace("/credits", "/delete") })).toBeNull();
  expect(sanitizeRecipe({ ...googleRecipe, url: googleRecipe.url + "&access_token=fixture-token" })).toBeNull();
  expect(sanitizeRecipe({ ...googleRecipe, identityHint: "999999-OTHER1-000000" })).toBeNull();

  const sharing = {
    provider: "openai-platform",
    identityHint: "org-Example",
    url: "https://api.openai.com/v1/organizations/org-Example/sharing?session=fixture-session",
    method: "GET",
  };
  expect(sanitizeRecipe(sharing)?.url).toBe("https://api.openai.com/v1/organizations/org-Example/sharing");
  expect(sanitizeRecipe({ ...sharing, identityHint: "org-Other" })).toBeNull();
  expect(sanitizeRecipe({ ...sharing, url: "https://api.openai.com/fixture-code/data_sharing" })).toBeNull();
});

test("permits only read RPCs with a validated billing request body", () => {
  const recipe = {
    ...googleRecipe,
    url: "https://cloudbilling.clients6.google.com/v1/CloudBilling/GetCredits",
    method: "POST",
    contentType: "application/json",
    requestBody: '{"name":"billingAccounts/012345-ABCDEF-678901","pageSize":25}',
  };
  expect(sanitizeRecipe(recipe)).toEqual({ ...recipe, identityHint: "012345-ABCDEF-678901" });
  expect(sanitizeRecipe({ ...recipe, url: recipe.url.replace("GetCredits", "UpdateCredits") })).toBeNull();
  expect(sanitizeRecipe({ ...recipe, requestBody: '{"name":"billingAccounts/999999-OTHER1-000000"}' })).toBeNull();
  expect(sanitizeRecipe({ ...recipe, requestBody: '{"name":"billingAccounts/012345-ABCDEF-678901","cookie":"fixture-cookie"}' })).toBeNull();
});

test("builds the snake_case wire capture from sanitized billing evidence", () => {
  const capture = makeCapture({
    requestId: "refresh-1",
    provider: "openai-platform",
    identity: null,
    capturedAt: 1700000000,
    page: {
      url: "https://platform.openai.com/settings/organization/billing/credit-grants?access_token=fixture-url#fixture-fragment",
      title: "Billing Bearer fixture-title",
      text: "Credit balance: $5.00\nCookie: fixture-cookie\nPassword=fixture-password\n__Secure-3PAPISID=fixture-cookie",
    },
    responses: [
      {
        url: "https://api.openai.com/dashboard/billing/credit_grants?session=fixture-session",
        status: 200,
        requestOrgHeader: "org-AbC123",
        body: JSON.stringify({
          total_available: 5,
          Authorization: "Bearer fixture-auth",
          Cookie: "SID=fixture-cookie",
          "__Secure-3PAPISID": "fixture-cookie",
          SID: "fixture-cookie",
          accessToken: "fixture-token",
          items: [{ amount: 5, password: "fixture-password" }],
        }),
        headers: { Cookie: "SID=fixture-header" },
        requestBody: "fixture-request",
      },
      { url: googleRecipe.url, status: 200, body: "other provider" },
    ],
  });
  expect(capture).toEqual({
    type: "capture",
    request_id: "refresh-1",
    provider: "openai-platform",
    identity: "org-AbC123",
    captured_at: 1700000000,
    page: {
      url: "https://platform.openai.com/settings/organization/billing/credit-grants",
      title: "Billing [redacted]",
      text: "Credit balance: $5.00\n[redacted]\n[redacted]\n[redacted]",
    },
    responses: [
      {
        url: "https://api.openai.com/dashboard/billing/credit_grants",
        status: 200,
        request_org_header: "org-AbC123",
        body: '{"total_available":5,"items":[{"amount":5}]}',
      },
    ],
    observed_orgs: ["org-AbC123"],
  });
  expect(JSON.stringify(capture)).not.toContain("fixture-");
});

test("authentication captures keep organization evidence and discard opaque values", () => {
  const capture = makeCapture({
    requestId: null,
    provider: "openai-platform",
    identity: "org-AbC123",
    capturedAt: 1700000000,
    page: {
      url: "https://platform.openai.com/login/fixture-path?code=fixture-code",
      title: "Checking your browser | fixture-title",
      text: "Verify you are human\nfixture-page-secret",
    },
    responses: [{
      url: "https://api.openai.com/onboarding/login/fixture-path",
      status: 200,
      body: '{"user":{"id":"user-a","metadata":"fixture-meta"},"organizations":[{"id":"org-AbC123","is_default":true}],"opaque":"fixture-token"}',
    }],
  });
  expect(capture?.page).toEqual({
    url: "https://platform.openai.com/login",
    title: "Checking your browser",
    text: "Verify you are human",
  });
  expect(capture?.responses[0]?.body).toBe('{"user":{},"organizations":[{"id":"org-AbC123","is_default":true}]}');
  expect(JSON.stringify(capture)).not.toContain("fixture-");
});


test("fits the full UTF-8 capture frame by trimming the oldest serialized responses", () => {
  const url = "https://api.openai.com/dashboard/billing/credit_grants";
  const newest = "界".repeat(300_000);
  const input = {
    requestId: "refresh-size",
    provider: "openai-platform" as const,
    identity: "org-Test",
    capturedAt: 1700000000,
    page: { url: "https://platform.openai.com/settings/organization/billing/credit-grants" },
  };
  const below = makeCapture({ ...input, responses: [{ url, status: 200, body: newest }] });
  expect(below?.responses[0]?.body === newest).toBe(true);
  const trimmed = makeCapture({ ...input, responses: [
    { url, status: 200, body: "\u0001".repeat(1_200_000) },
    { url, status: 200, body: newest },
  ] });
  expect(new TextEncoder().encode(JSON.stringify(trimmed)).length <= 4 * 1024 * 1024).toBe(true);
  expect(trimmed?.responses.length).toBe(1);
  expect(trimmed?.responses[0]?.body === newest).toBe(true);
});

test("acknowledges a version-only handshake and bounds refresh targets", () => {
  expect(parseHostMessage({ type: "hello_ack", protocol_version: 1 })).toEqual({ type: "hello_ack", protocol_version: 1 });
  const target = { account_id: "test", provider: "openai-platform", identity: "org-Test" };
  const message = { type: "refresh", request_id: "refresh-limit", targets: Array.from({ length: 256 }, () => target) };
  expect(parseHostMessage(message)).toEqual(message);
  expect(parseHostMessage({ ...message, targets: [...message.targets, target] })).toBeNull();
});
