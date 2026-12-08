// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "bun:test";
import { generateSapisidHash, sha1Hex } from "./sapisidhash";

const origin = "https://console.cloud.google.com";
const timestampSec = 1700000000;
const base = "SAPISIDHASH 1700000000_4ab2b9a5861e74dc885e66ce159b1acb552144f6";
const firstParty = "SAPISID1PHASH 1700000000_e8862916f7898b80a39be63b4441f7a6de2b68cd";
const thirdParty = "SAPISID3PHASH 1700000000_da2f74aa079c81281a0e3a86afffd23aa7c06ba2";

test("matches RFC 3174 SHA-1 vectors across block boundaries", () => {
  const encoder = new TextEncoder();
  expect(sha1Hex(encoder.encode("abc"))).toBe("a9993e364706816aba3e25717850c26c9cd0d89d");
  expect(sha1Hex(encoder.encode("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")))
    .toBe("84983e441c3bd26ebaae4aa1f95129e5e54670f1");
  expect(sha1Hex(encoder.encode("a".repeat(1_000_000)))).toBe("34aa973cd4c4daa4f61eeb2bdbad27316534016f");
});

test("hashes the timestamp, cookie and origin deterministically", async () => {
  const values = { origin, timestampSec, sapisid: "fixture-sapisid" };
  expect(await generateSapisidHash(values)).toBe(base);
  expect(await generateSapisidHash(values)).toBe(base);
});

test("adds each supplied variant in Google header order", async () => {
  const values = {
    origin,
    timestampSec,
    sapisid: "fixture-sapisid",
    sapisid1p: "fixture-first-party",
    sapisid3p: "fixture-third-party",
  };
  expect(await generateSapisidHash(values)).toBe([base, firstParty, thirdParty].join(" "));
});

test("uses the third-party cookie as the base when SAPISID is absent", async () => {
  expect(await generateSapisidHash({ origin, timestampSec, sapisid: "", sapisid3p: "fixture-third-party" })).toBe(
    "SAPISIDHASH 1700000000_da2f74aa079c81281a0e3a86afffd23aa7c06ba2 " + thirdParty,
  );
  await expect(generateSapisidHash({ origin, timestampSec, sapisid: "", sapisid1p: "fixture-first-party" })).rejects.toThrow(
    "No SAPISID cookie",
  );
});
