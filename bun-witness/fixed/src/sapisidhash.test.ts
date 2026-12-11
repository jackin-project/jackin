// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "bun:test";
import { generateSapisidHash } from "./sapisidhash";

const origin = "https://console.cloud.google.com";
const timestampSec = 1700000000;
const base = "SAPISIDHASH 1700000000_4ab2b9a5861e74dc885e66ce159b1acb552144f6";
const firstParty = "SAPISID1PHASH 1700000000_e8862916f7898b80a39be63b4441f7a6de2b68cd";
const thirdParty = "SAPISID3PHASH 1700000000_da2f74aa079c81281a0e3a86afffd23aa7c06ba2";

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
