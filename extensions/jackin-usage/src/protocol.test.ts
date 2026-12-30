// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "bun:test";
import {
  bearerHeader,
  classifyApiUrl,
  classifyPageUrl,
  extractOpenAiAccessToken,
  makeCapture,
  normalizeIdentity,
  parseHostMessage,
  parseRetryAfterSeconds,
  PROTOCOL_VERSION,
  sanitizeRecipe,
} from "./protocol";
import { projectResponse } from "./snapshots";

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
  expect(classifyApiUrl("https://cloudbilling.clients6.google.com/v1/billingAccounts/012345-ABCDEF-678901/credits")).toBe("google-cloud-billing");
  expect(classifyApiUrl("https://cloudconsole-pa.clients6.google.com/v3/entityServices/FreetrialEntityService/schemas/FREETRIAL_GRAPHQL:batchGraphql")).toBe("google-cloud-billing");

  for (const url of [
    "http://api.openai.com/v1/me",
    "https://api.openai.com.example.test/v1/me",
    "https://api.openai.com:444/v1/me",
    "https://api.openai.com@example.test/v1/me",
    ["https://", "user", ":", "password", "@api.openai.com/v1/me"].join(""),
    "https://api.openai.com/v1/models?next=/v1/me",
    "https://api.openai.com/v1/organizations/org-a/api_keys",
    "https://api.openai.com/v1/measurement",
    "https://api.openai.com/dashboard/billing-history",
    "https://console.cloud.google.com/compute/instances",
    "https://cloudconsole-pa.clients6.google.com/v3/entityServices/OtherService/schemas/FREETRIAL_GRAPHQL:batchGraphql",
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

test("sanitizes Google Free Trial batchGraphql recipes with hint, query validation, and key stripping", () => {
  const apiKey = "AIza" + "B".repeat(35);
  const baseUrl = "https://cloudconsole-pa.clients6.google.com/v3/entityServices/FreetrialEntityService/schemas/FREETRIAL_GRAPHQL:batchGraphql";
  const body = {
    querySignature: "sig_abc-123",
    operationName: "GetUserFreeTrialStatus",
    requestContext: { zeta: 1, alpha: { nestedFlag: true } },
  };
  const base = {
    provider: "google-cloud-billing" as const,
    identityHint: "billingAccounts/012345-abcdef-678901",
    url: `${baseUrl}?key=${apiKey}&prettyPrint=false`,
    method: "POST",
    contentType: "text/plain;charset=utf-8",
    requestBody: JSON.stringify(body),
    authUser: "2",
  };
  const sanitized = sanitizeRecipe(base);
  expect(sanitized).toEqual({
    provider: "google-cloud-billing",
    identityHint: "012345-ABCDEF-678901",
    url: `${baseUrl}?prettyPrint=false`,
    method: "POST",
    contentType: "text/plain",
    requestBody: '{"operationName":"GetUserFreeTrialStatus","querySignature":"sig_abc-123","requestContext":{"alpha":{"nestedFlag":true},"zeta":1}}',
    authUser: "2",
  });
  expect(JSON.stringify(sanitized)).not.toContain(apiKey);

  const batchSanitized = sanitizeRecipe({
    ...base,
    url: baseUrl,
    contentType: "application/json",
    requestBody: JSON.stringify([{ variables: {}, querySignature: "sig1", operationName: "GetUserFreeTrialStatus" }]),
  });
  expect(batchSanitized?.requestBody).toBe('[{"operationName":"GetUserFreeTrialStatus","querySignature":"sig1","variables":{}}]');
  expect(sanitizeRecipe({
    ...base,
    url: baseUrl,
    contentType: "application/json+protobuf",
    requestBody: JSON.stringify({ querySignature: "sig1", operationName: "GetUserFreeTrialStatus", variables: null }),
  })?.contentType).toBe("application/json+protobuf");

  for (const rejected of [
    { ...base, identityHint: null },
    { ...base, method: "GET" },
    { ...base, contentType: "application/x-www-form-urlencoded" },
    { ...base, url: `${baseUrl}?key=not-a-valid-key` },
    { ...base, url: `${baseUrl}?key=${apiKey}&key=${apiKey}` },
    { ...base, requestBody: JSON.stringify({ ...body, operationName: "MutateFreeTrialStatus" }) },
    { ...base, requestBody: JSON.stringify({ ...body, querySignature: "" }) },
    { ...base, requestBody: JSON.stringify({ ...body, querySignature: "sig with space" }) },
    { ...base, requestBody: JSON.stringify({ ...body, querySignature: "sig\nctrl" }) },
    { ...base, requestBody: JSON.stringify({ ...body, querySignature: "a".repeat(257) }) },
    { ...base, requestBody: JSON.stringify({ ...body, extra: 1 }) },
    { ...base, requestBody: JSON.stringify({ ...body, variables: { billingAccountId: "012345-ABCDEF-678901" } }) },
    { ...base, requestBody: JSON.stringify({ ...body, requestContext: { nested: { accessToken: "secret" } } }) },
    { ...base, requestBody: JSON.stringify({ ...body, requestContext: [{ Cookie: "sid" }] }) },
    { ...base, requestBody: JSON.stringify({ ...body, requestContext: { a: { b: { c: { d: { e: { f: { g: { h: { i: 1 } } } } } } } } } }) },
    { ...base, requestBody: JSON.stringify({ ...body, requestContext: null }) },
    { ...base, requestBody: "[]" },
    { ...base, requestBody: JSON.stringify([body, body]) },
  ]) {
    expect(sanitizeRecipe(rejected)).toBeNull();
  }
});

test("projects only typed OpenAI grant and offer fields into the URL-only millisecond capture", () => {
  const identity = "org-AbC123";
  const provider = "openai-platform" as const;
  const observedAtMs = 1700000000123;
  const confidential = ["opaque", "value"].join("-");
  const response = (path: string, body: unknown) => projectResponse({
    provider, identity, method: "GET", status: 200, url: "https://api.openai.com" + path, body: JSON.stringify(body),
  });
  const grants = response("/dashboard/billing/credit_grants?session=discard", {
    org_id: identity,
    total_available: "5.20",
    currency: "USD",
    grants: { data: [{ grant_amount: 10, used_amount: 4.8, currency: "EUR", expires_at: 1900000000, note: confidential }] },
    nextPageToken: confidential,
    [confidential]: confidential,
  });
  const offer = response("/dashboard/organization/data_sharing", {
    offer: { state: "ENROLLED", value: 1000, unit: "tokens/day", description: confidential },
  });
  if (!grants || !offer) throw new Error("Expected projected fields");
  const input = {
    provider, identity, observedAtMs, requestId: "refresh-1",
    pageUrl: "https://platform.openai.com/settings/organization/billing/credit-grants?discard=value",
    responses: [offer, grants],
  };
  const capture = makeCapture(input);
  expect(capture?.identity).toBe(identity);
  expect(capture?.observed_at_ms).toBe(observedAtMs);
  expect(capture?.page).toEqual({ url: "https://platform.openai.com/settings/organization/billing/credit-grants" });
  expect(capture?.responses).toHaveLength(2);
  expect(JSON.parse(grants.body)).toEqual({
    org_id: identity, total_available: 5.2, currency: "USD",
    grants: [{ grant_amount: 10, used_amount: 4.8, currency: "EUR", expires_at: 1900000000 }],
  });
  expect(JSON.parse(offer.body)).toEqual({ state: "enrolled", value: 1000, unit: "tokens/day" });
  expect(JSON.stringify(capture)).not.toContain(confidential);
  expect(projectResponse({ provider, identity, method: "GET", status: 200, url: grants.url, body: confidential })).toBeNull();
  expect(makeCapture({ ...input, observedAtMs: 1700000000 })).toBeNull();
});

test("validates the active organization in OpenAI grants and sharing responses", () => {
  const identity = "org-A";
  const cases = [
    {
      path: "/dashboard/billing/credit_grants",
      body: (active_org_id: unknown) => ({ org_id: identity, active_org_id, total_available: 5.2 }),
    },
    {
      path: "/dashboard/organization/data_sharing",
      body: (active_org_id: unknown) => ({ organization_id: identity, offer: { active_org_id, state: "enrolled" } }),
    },
  ];
  for (const { path, body } of cases) {
    const project = (activeOrg: unknown) => projectResponse({
      provider: "openai-platform", identity, method: "GET", status: 200,
      url: "https://api.openai.com" + path, body: JSON.stringify(body(activeOrg)),
    });
    expect(project("org-B")).toBeNull();
    expect(project(123)).toBeNull();
    const response = project(identity);
    expect(response?.request_org_header).toBe(identity);
    expect(response && JSON.parse(response.body).active_org_id).toBe(identity);
  }
});

test("projects Google credits only from account-bound reads with explicit availability", () => {
  const identity = "012345-ABCDEF-678901";
  const other = "012345-ABCDEF-678900";
  const url = "https://cloudbilling.clients6.google.com/v1/CloudBilling/GetCredits";
  const project = (body: unknown, endpoint = url) => projectResponse({
    provider: "google-cloud-billing", identity, method: "POST", status: 200, url: endpoint, body: JSON.stringify(body),
  });
  const remainingAmount = { currencyCode: "USD", units: 30, nanos: 500_000_000 };
  const reply = project({
    billingAccountName: "billingAccounts/" + identity,
    summary: { remainingAmount, nextPageToken: "discard-this-marker" },
    freeTrial: { isFreeTrial: true, expirationTime: "2030-03-17T17:46:40Z" },
    details: { units: 1000, currencyCode: "EUR", description: "discard-this-marker" },
  });
  expect(reply?.request_billing_account_id).toBe(identity);
  expect(reply?.request_method).toBe("POST");
  expect(reply && JSON.parse(reply.body)).toEqual({
    billingAccountIds: [identity], remainingAmount, expires_at: 1900000000, trial_active: true,
  });
  expect(JSON.stringify(reply)).not.toContain("discard-this-marker");
  expect(project({ amount: remainingAmount })).toBeNull();
  expect(project({ remainingAmount }, url.replace("GetCredits", "ListTransactions"))).toBeNull();
  expect(project({ remainingAmount }, url.replace("/v1/", "/arbitrary/v1/"))).toBeNull();
  expect(project({ remainingAmount, credits: [{ billingAccountId: other }] })).toBeNull();
  expect(project({ remainingAmount, billingAccount: { id: other } })).toBeNull();
  expect(project({ credits: [{ remainingAmount }], nextPageToken: "next" })).toBeNull();
});

test("projects Google Free Trial batchGraphql array and object responses safely", () => {
  const identity = "012345-ABCDEF-678901";
  const other = "999999-OTHER1-000000";
  const url = "https://cloudconsole-pa.clients6.google.com/v3/entityServices/FreetrialEntityService/schemas/FREETRIAL_GRAPHQL:batchGraphql?key=AIza" + "C".repeat(35);
  const project = (raw: string | unknown) => projectResponse({
    provider: "google-cloud-billing",
    identity,
    method: "POST",
    status: 200,
    url,
    body: typeof raw === "string" ? raw : JSON.stringify(raw),
  });
  const activeTrial = {
    creditRemainingMicros: "384830000",
    creditRemainingCurrencyCode: "SGD",
    expirationTime: "2027-02-06T16:08:42.701427Z",
    endTime: null,
    state: "ACTIVE",
    trialType: "NINETY_DAY_WITH_NO_BUSINESS_EMAIL",
  };
  const liveProjected = project(")]}'\n" + JSON.stringify([{
    results: [{ data: { getUserFreeTrialStatus: { billingAccountFreeTrials: [activeTrial] } }, path: [] }],
  }]));
  expect(liveProjected?.url).toBe("https://cloudconsole-pa.clients6.google.com/v3/entityServices/FreetrialEntityService/schemas/FREETRIAL_GRAPHQL:batchGraphql");
  expect(liveProjected?.request_billing_account_id).toBe(identity);
  expect(liveProjected?.request_method).toBe("POST");
  expect(liveProjected && JSON.parse(liveProjected.body)).toEqual({
    billingAccountIds: [],
    remainingAmount: { currencyCode: "SGD", units: 384, nanos: 830_000_000 },
    expires_at: 1801930122,
    trial_active: true,
    label: "Welcome credit",
  });

  const endedProjected = project({
    results: [{
      data: {
        getUserFreeTrialStatus: {
          billingAccountFreeTrials: [
            {
              creditRemainingMicros: 0,
              creditRemainingCurrencyCode: "usd",
              expirationTime: null,
              endTime: "2027-02-06T16:08:42.701427Z",
              state: "EXPIRED",
            },
          ],
        },
      },
    }],
  });
  expect(endedProjected && JSON.parse(endedProjected.body)).toEqual({
    billingAccountIds: [],
    remainingAmount: { currencyCode: "USD", units: 0, nanos: 0 },
    expires_at: 1801930122,
    trial_active: false,
  });

  const missingStateProjected = project({
    results: [{
      data: {
        getUserFreeTrialStatus: {
          billingAccountFreeTrials: [
            {
              creditRemainingMicros: "250000000",
              creditRemainingCurrencyCode: "USD",
              expirationTime: "2027-02-06T16:08:42.701427Z",
            },
          ],
        },
      },
    }],
  });
  expect(missingStateProjected && JSON.parse(missingStateProjected.body)).toEqual({
    billingAccountIds: [],
    remainingAmount: { currencyCode: "USD", units: 250, nanos: 0 },
    expires_at: 1801930122,
  });

  const scopedProjected = project([{
    results: [{
      data: {
        getUserFreeTrialStatus: {
          billingAccountFreeTrials: [
            { ...activeTrial, billingAccountId: other, creditRemainingMicros: "999000000" },
            { ...activeTrial, billingAccountName: "billingAccounts/" + identity },
          ],
        },
      },
    }],
  }]);
  expect(scopedProjected && JSON.parse(scopedProjected.body)).toEqual({
    billingAccountIds: [identity],
    remainingAmount: { currencyCode: "SGD", units: 384, nanos: 830_000_000 },
    expires_at: 1801930122,
    trial_active: true,
    label: "Welcome credit",
  });

  const singleActiveProjected = project([{
    results: [{
      data: {
        getUserFreeTrialStatus: {
          billingAccountFreeTrials: [
            { ...activeTrial, state: "EXPIRED", creditRemainingMicros: "0" },
            activeTrial,
          ],
        },
      },
    }],
  }]);
  expect(singleActiveProjected && JSON.parse(singleActiveProjected.body).remainingAmount).toEqual({
    currencyCode: "SGD", units: 384, nanos: 830_000_000,
  });

  for (const invalid of [
    [{ results: [{ data: { getUserFreeTrialStatus: { billingAccountFreeTrials: [] } } }] }],
    [{ results: [{ data: { getUserFreeTrialStatus: { billingAccountFreeTrials: [{ ...activeTrial, billingAccountId: other }] } } }] }],
    [{ results: [{ data: { getUserFreeTrialStatus: { billingAccountFreeTrials: [{ ...activeTrial, billingAccountId: other }, activeTrial] } } }] }],
    [{ results: [{ data: { getUserFreeTrialStatus: { billingAccountFreeTrials: [activeTrial, activeTrial] } } }] }],
    [{ results: [{ data: { getUserFreeTrialStatus: { billingAccountFreeTrials: [{ ...activeTrial, creditRemainingMicros: "-1" }] } } }] }],
    [{ results: [{ data: { getUserFreeTrialStatus: { billingAccountFreeTrials: [{ ...activeTrial, creditRemainingMicros: "99999999999999999999" }] } } }] }],
    [{ results: [{ data: { getUserFreeTrialStatus: { billingAccountFreeTrials: [{ ...activeTrial, creditRemainingCurrencyCode: "US" }] } } }] }],
    [{ results: [{ data: { getUserFreeTrialStatus: { billingAccountFreeTrials: [activeTrial] } }, errors: [{ message: "denied" }] }] }],
  ]) {
    expect(project(invalid)).toBeNull();
  }
});

test("acknowledges a version-only handshake and bounds refresh targets", () => {
  expect(parseHostMessage({ type: "hello_ack", protocol_version: PROTOCOL_VERSION })).toEqual({ type: "hello_ack", protocol_version: PROTOCOL_VERSION });
  const target = { account_id: "test", provider: "openai-platform", identity: "org-Test" };
  const message = { type: "refresh", request_id: "refresh-limit", targets: Array.from({ length: 256 }, () => target) };
  expect(parseHostMessage(message)).toEqual(message);
  expect(parseHostMessage({ ...message, targets: [...message.targets, target] })).toBeNull();
});

test("extracts only validated Bearer access tokens from OpenAI onboard storage", () => {
  const payload = JSON.stringify({
    accessToken: "header.payload.signature-123",
    earliestRefreshAt: 1900000000,
    idToken: "id-secret-token",
    expiresIn: 3600,
    refreshToken: "refresh-secret-token",
    scope: "openid profile",
    tokenType: "Bearer",
  });
  expect(extractOpenAiAccessToken(payload)).toBe("header.payload.signature-123");
  expect(extractOpenAiAccessToken(JSON.stringify({ accessToken: "tok_123" }))).toBe("tok_123");
  expect(extractOpenAiAccessToken(JSON.stringify({ accessToken: "tok_123", tokenType: "bearer" }))).toBe("tok_123");
  expect(extractOpenAiAccessToken(JSON.stringify({ accessToken: "tok_123", tokenType: "MAC" }))).toBeNull();
  expect(extractOpenAiAccessToken(JSON.stringify({ accessToken: "tok_123", tokenType: null }))).toBeNull();
  expect(extractOpenAiAccessToken(JSON.stringify({ accessToken: "bad token\n" }))).toBeNull();
  expect(extractOpenAiAccessToken(JSON.stringify({ refreshToken: "refresh-secret-token" }))).toBeNull();
  expect(extractOpenAiAccessToken("{invalid-json")).toBeNull();
  expect(extractOpenAiAccessToken(null)).toBeNull();
  expect(bearerHeader("Bearer  abc.def_ghi-123~+/= ")).toBeNull();
  expect(bearerHeader("Bearer  abc.def_ghi-123~+/=")).toBe("Bearer abc.def_ghi-123~+/=");
});

test("parses Retry-After integer seconds and HTTP-date headers", () => {
  const nowMs = Date.parse("2026-12-13T12:00:00Z");
  expect(parseRetryAfterSeconds("120", nowMs)).toBe(120);
  expect(parseRetryAfterSeconds("  45 ", nowMs)).toBe(45);
  expect(parseRetryAfterSeconds("0", nowMs)).toBe(undefined);
  expect(parseRetryAfterSeconds("Sun, 13 Dec 2026 12:01:30 GMT", nowMs)).toBe(90);
  expect(parseRetryAfterSeconds("Sun, 13 Dec 2026 11:59:00 GMT", nowMs)).toBe(undefined);
  expect(parseRetryAfterSeconds("-5", nowMs)).toBe(undefined);
  expect(parseRetryAfterSeconds("12.5", nowMs)).toBe(undefined);
  expect(parseRetryAfterSeconds("not-a-date", nowMs)).toBe(undefined);
  expect(parseRetryAfterSeconds("", nowMs)).toBe(undefined);
  expect(parseRetryAfterSeconds(null, nowMs)).toBe(undefined);
});
