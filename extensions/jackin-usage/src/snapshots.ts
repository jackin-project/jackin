// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import {
  asRecord,
  byteLength,
  googleAccountFields,
  isGoogleCreditEndpoint,
  isOpenAiCreditGrantsUrl,
  isOpenAiDataSharingUrl,
  MAX_BODY_BYTES,
  normalizeIdentity,
  type ObservedResponse,
  type Provider,
} from "./protocol";

const MAX_CREDITS = 256;
const MAX_RESPONSE_DEPTH = 32;
const googleBalanceFields = [
  "remainingAmount", "remaining_amount", "remainingBalance", "remaining_balance",
  "remainingCredit", "remainingCredits", "availableCredit", "availableCredits",
  "availableAmount", "available_amount", "availableBalance", "creditBalance",
];
const openAiOrgFields = ["org_id", "organization_id", "active_org_id"];
const openAiOfferStates = new Set([
  "eligible", "enrolled", "claimed", "opted_out", "opted-out", "optedout",
  "disabled", "none", "not_enrolled", "not enrolled", "not eligible", "not_eligible",
]);
const openAiOfferFlags = ["enrolled", "enabled", "is_enrolled", "share_data", "eligible"];
const openAiOfferUnits = new Set(["tokens/day", "tokens"]);
const openAiOfferContainers = ["data", "offer", "offers", "data_sharing", "data_controls", "complimentary_tokens", "sharing"];

function number(value: unknown): number | undefined {
  if (typeof value === "string" && value.length <= 64 && /^-?\d+(?:\.\d+)?(?:e[+-]?\d+)?$/i.test(value.trim())) {
    value = Number(value);
  }
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : undefined;
}

function currency(value: unknown): string | undefined {
  return typeof value === "string" && /^[a-z]{3}$/i.test(value) ? value.toUpperCase() : undefined;
}

function calendarDate(value: Record<string, unknown>): number | undefined {
  const { year, month, day } = value;
  if (typeof year !== "number" || typeof month !== "number" || typeof day !== "number" ||
      ![year, month, day].every(Number.isInteger) || year < 1970 || year > 9999) return undefined;
  const date = new Date(Date.UTC(year, month - 1, day));
  if (date.getUTCFullYear() !== year || date.getUTCMonth() !== month - 1 || date.getUTCDate() !== day) return undefined;
  return date.getTime() / 1000;
}

function timestamp(value: unknown): number | undefined {
  const numeric = number(value);
  if (numeric !== undefined) return Math.floor(numeric);
  const date = asRecord(value);
  if (date) return calendarDate(date);
  if (typeof value !== "string" || value.length > 64 || !/^\d{4}-\d{2}-\d{2}(?:T|$)/.test(value)) return undefined;
  const milliseconds = Date.parse(value);
  return Number.isFinite(milliseconds) ? Math.floor(milliseconds / 1000) : undefined;
}

function expiry(value: Record<string, unknown>): number | undefined {
  return timestamp(value.expires_at ?? value.expiresAt ?? value.expirationTime ?? value.expiration_time);
}

function openAiIdentityFields(value: Record<string, unknown>, expected: string): Record<string, string> | null {
  const identities: Record<string, string> = {};
  for (const field of openAiOrgFields) {
    if (value[field] == null) continue;
    const identity = normalizeIdentity("openai-platform", value[field]);
    if (identity !== expected) return null;
    identities[field] = identity;
  }
  return identities;
}

function openAiGrant(value: unknown) {
  const grant = asRecord(value);
  return grant ? {
    grant_amount: number(grant.grant_amount),
    used_amount: number(grant.used_amount),
    remaining_amount: number(grant.remaining_amount),
    expires_at: expiry(grant),
  } : null;
}

function openAiGrants(value: Record<string, unknown>, identity: string): object | null {
  const identities = openAiIdentityFields(value, identity);
  const total = number(value.total_available);
  if (!identities || total === undefined) return null;
  const rawGrants = asRecord(value.grants)?.data ?? value.grants;
  const grants = Array.isArray(rawGrants) && rawGrants.length <= MAX_CREDITS
    ? rawGrants.map(openAiGrant).filter(Boolean) : undefined;
  return { ...identities, total_available: total, currency: currency(value.currency), grants };
}

function openAiOfferRecord(value: unknown, depth = 0): Record<string, unknown> | null {
  if (depth > 4) return null;
  const record = asRecord(value);
  if (record) {
    if (typeof record.state === "string" && openAiOfferStates.has(record.state.toLowerCase()) ||
        openAiOfferFlags.some((key) => typeof record[key] === "boolean")) return record;
    return openAiOfferContainers.map((key) => openAiOfferRecord(record[key], depth + 1)).find(Boolean) ?? null;
  }
  return Array.isArray(value)
    ? value.slice(0, MAX_CREDITS).map((item) => openAiOfferRecord(item, depth + 1)).find(Boolean) ?? null
    : null;
}

function openAiOffer(value: Record<string, unknown>, identity: string): object | null {
  const offer = openAiOfferRecord(value);
  if (!offer) return null;
  const identities = openAiIdentityFields(value, identity);
  const offerIdentities = openAiIdentityFields(offer, identity);
  if (!identities || !offerIdentities) return null;
  const state = typeof offer.state === "string" ? offer.state.toLowerCase() : "";
  const unit = typeof offer.unit === "string" && openAiOfferUnits.has(offer.unit) ? offer.unit : undefined;
  const flags = Object.fromEntries(openAiOfferFlags.flatMap((key) => typeof offer[key] === "boolean" ? [[key, offer[key]]] : []));
  return {
    ...identities, ...offerIdentities, ...flags,
    state: openAiOfferStates.has(state) ? state : undefined, expires_at: expiry(offer), value: number(offer.value), unit,
  };
}

function googleSubresourceIdentity(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const parts = value.split("/");
  const account = parts[0]?.toLowerCase() === "billingaccounts" ? parts[1] : value;
  return normalizeIdentity("google-cloud-billing", account);
}

function googleIdentityEntry(key: string, value: unknown): string | null | undefined {
  if (!googleAccountFields.has(key)) return undefined;
  if (key === "name") {
    if (typeof value !== "string") return undefined;
    return value.toLowerCase().startsWith("billingaccounts/") ? googleSubresourceIdentity(value) :
      normalizeIdentity("google-cloud-billing", value) ?? undefined;
  }
  if (key === "billingAccount" || key === "billing_account") {
    const account = asRecord(value);
    if (account) return Object.hasOwn(account, "id") ? normalizeIdentity("google-cloud-billing", account.id) : undefined;
  }
  return normalizeIdentity("google-cloud-billing", value);
}

function googleIdentities(value: unknown, expected: string, identities: Set<string>, depth = 0): boolean {
  if (depth > MAX_RESPONSE_DEPTH) return false;
  if (Array.isArray(value)) return value.every((item) => googleIdentities(item, expected, identities, depth + 1));
  const record = asRecord(value);
  if (!record) return true;
  for (const [key, item] of Object.entries(record)) {
    const identity = googleIdentityEntry(key, item);
    if (identity !== undefined) {
      if (identity !== expected) return false;
      identities.add(expected);
    }
    if (!googleIdentities(item, expected, identities, depth + 1)) return false;
  }
  return true;
}

function googleMoney(value: unknown, currencyCode: unknown) {
  const minor = number(value);
  if (minor !== undefined && currency(currencyCode)) return { remainingAmount: minor, currencyCode: currency(currencyCode) };
  const money = asRecord(value);
  if (!money) return null;
  const code = currency(money.currencyCode ?? money.currency_code ?? money.currency);
  const units = number(money.units);
  const nanos = number(money.nanos);
  if (!code || units === undefined && nanos === undefined) return null;
  if (money.units != null && !Number.isSafeInteger(units) ||
      money.nanos != null && (!Number.isInteger(nanos) || (nanos ?? 0) >= 1_000_000_000)) return null;
  return { remainingAmount: { currencyCode: code, units, nanos } };
}

function googleCredit(value: Record<string, unknown>) {
  const available = googleBalanceFields.map((key) => value[key]).find((amount) => amount != null);
  const balance = googleMoney(available, value.currencyCode ?? value.currency_code ?? value.currency);
  return balance ? { ...balance, expires_at: expiry(value) } : null;
}

function googleCreditList(value: Record<string, unknown>) {
  if (value.nextPageToken || value.next_page_token || !Array.isArray(value.credits) ||
      !value.credits.length || value.credits.length > MAX_CREDITS) return null;
  const credits = value.credits.map((item: unknown) => {
    const credit = asRecord(item);
    return credit && googleCredit(credit);
  });
  return credits.every(Boolean) ? credits : null;
}

function googleCreditMetadata(...records: (Record<string, unknown> | null)[]) {
  const metadata = records.filter((record) => record !== null);
  const expires = metadata.map(expiry).filter((value) => value !== undefined);
  const trial = metadata.map((value) => value.trial_active ?? value.trialActive ?? value.isFreeTrial ?? value.freeTrialActive)
    .find((active) => typeof active === "boolean");
  const label = metadata.map((value) => value.label ?? value.displayName)
    .find((name) => name === "Welcome credit" || name === "Free Trial credit");
  return { expires_at: expires.length ? Math.min(...expires) : undefined, trial_active: trial, label };
}

function googleCredits(value: Record<string, unknown>, identity: string): object | null {
  const identities = new Set<string>();
  if (!googleIdentities(value, identity, identities)) return null;
  const summary = asRecord(value.summary);
  const available = googleCredit(value) ?? (summary && googleCredit(summary));
  const credits = available ? undefined : googleCreditList(value);
  if (!available && !credits) return null;
  const metadata = googleCreditMetadata(value, summary, asRecord(value.freeTrial));
  return { billingAccountIds: [...identities], ...available, ...metadata, credits: credits ?? undefined };
}

function projectedBody(
  provider: Provider, url: string, method: string, identity: string, value: Record<string, unknown>,
): object | null {
  if (provider === "google-cloud-billing") {
    return isGoogleCreditEndpoint(url, method, identity) ? googleCredits(value, identity) : null;
  }
  if (method !== "GET") return null;
  if (isOpenAiCreditGrantsUrl(url)) return openAiGrants(value, identity);
  return isOpenAiDataSharingUrl(url) ? openAiOffer(value, identity) : null;
}

export function readJsonObject(body: string): Record<string, unknown> | null {
  if (body.length > MAX_BODY_BYTES || byteLength(body) > MAX_BODY_BYTES) return null;
  try {
    return asRecord(JSON.parse(body.trimStart().replace(/^\)\]\}'(?:\r?\n)?/, "")));
  } catch {
    return null;
  }
}

export function projectResponse(input: {
  url: string;
  status: number;
  provider: Provider;
  method: string;
  identity: string;
  body: string;
}): ObservedResponse | null {
  const { url, status, provider, method, identity, body } = input;
  if (!Number.isInteger(status) || status < 200 || status >= 300 || normalizeIdentity(provider, identity) !== identity) return null;
  const value = readJsonObject(body);
  const projection = value && projectedBody(provider, url, method, identity, value);
  if (!projection) return null;
  const parsedUrl = new URL(url);
  return {
    url: parsedUrl.origin + parsedUrl.pathname,
    status,
    request_method: method,
    request_org_header: provider === "openai-platform" ? identity : null,
    request_billing_account_id: provider === "google-cloud-billing" ? identity : null,
    body: JSON.stringify(projection),
  };
}
