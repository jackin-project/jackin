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

function rotateLeft(word: number, count: number): number {
  return (word << count) | (word >>> (32 - count));
}

function roundMix(round: number, b: number, c: number, d: number): number {
  if (round < 20) return ((b & c) | (~b & d)) + 0x5a827999;
  if (round < 40) return (b ^ c ^ d) + 0x6ed9eba1;
  if (round < 60) return ((b & c) | (b & d) | (c & d)) + 0x8f1bbcdc;
  return (b ^ c ^ d) + 0xca62c1d6;
}

export function sha1Hex(input: Uint8Array): string {
  const padded = new Uint8Array(Math.ceil((input.length + 9) / 64) * 64);
  padded.set(input);
  padded[input.length] = 0x80;
  const message = new DataView(padded.buffer);
  message.setBigUint64(padded.length - 8, BigInt(input.length) * 8n);

  const words = new Int32Array(80);
  let h0 = 0x67452301, h1 = 0xefcdab89, h2 = 0x98badcfe, h3 = 0x10325476, h4 = 0xc3d2e1f0;
  for (let offset = 0; offset < padded.length; offset += 64) {
    let a = h0, b = h1, c = h2, d = h3, e = h4;
    for (let round = 0; round < words.length; round++) {
      const word = round < 16 ? message.getInt32(offset + round * 4) :
        rotateLeft(words[round - 3]! ^ words[round - 8]! ^ words[round - 14]! ^ words[round - 16]!, 1);
      words[round] = word;
      const next = (rotateLeft(a, 5) + roundMix(round, b, c, d) + e + word) | 0;
      [a, b, c, d, e] = [next, a, rotateLeft(b, 30), c, d];
    }
    h0 = (h0 + a) | 0;
    h1 = (h1 + b) | 0;
    h2 = (h2 + c) | 0;
    h3 = (h3 + d) | 0;
    h4 = (h4 + e) | 0;
  }
  return [h0, h1, h2, h3, h4].map((word) => (word >>> 0).toString(16).padStart(8, "0")).join("");
}

function hash(scheme: string, timestamp: number, value: string, origin: string): string {
  return `${scheme} ${timestamp}_${sha1Hex(encoder.encode(`${timestamp} ${value} ${origin}`))}`;
}

export async function generateSapisidHash({ origin, timestampSec, sapisid, sapisid1p, sapisid3p }: SapisidInput): Promise<string> {
  const base = sapisid || sapisid3p;
  if (!base) throw new Error("No SAPISID cookie");
  const values = [hash("SAPISIDHASH", timestampSec, base, origin)];
  if (sapisid1p) values.push(hash("SAPISID1PHASH", timestampSec, sapisid1p, origin));
  if (sapisid3p) values.push(hash("SAPISID3PHASH", timestampSec, sapisid3p, origin));
  return values.join(" ");
}
