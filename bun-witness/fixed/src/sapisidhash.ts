// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

interface SapisidInput {
  origin: string;
  timestampSec: number;
  sapisid: string;
  sapisid1p?: string;
  sapisid3p?: string;
}

const encoder = new TextEncoder();

async function hash(scheme: string, timestamp: number, value: string, origin: string): Promise<string> {
  const input = encoder.encode(`${timestamp} ${value} ${origin}`);
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-1", input));
  const hex = Array.from(digest, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return `${scheme} ${timestamp}_${hex}`;
}

export async function generateSapisidHash({ origin, timestampSec, sapisid, sapisid1p, sapisid3p }: SapisidInput): Promise<string> {
  const base = sapisid || sapisid3p;
  if (!base) throw new Error("No SAPISID cookie");
  const values = [hash("SAPISIDHASH", timestampSec, base, origin)];
  if (sapisid1p) values.push(hash("SAPISID1PHASH", timestampSec, sapisid1p, origin));
  if (sapisid3p) values.push(hash("SAPISID3PHASH", timestampSec, sapisid3p, origin));
  return (await Promise.all(values)).join(" ");
}
