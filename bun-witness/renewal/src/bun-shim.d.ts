// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

declare namespace Bun {
  function build(options: {
    entrypoints: string[];
    outdir: string;
    minify: boolean;
    target: "browser";
    format: "esm" | "iife";
  }): Promise<unknown>;

  function write(destination: URL, data: string): Promise<number>;
}

declare module "node:fs/promises" {
  export function mkdir(path: URL, options: { recursive: true }): Promise<string | undefined>;
  export function rm(path: URL, options: { recursive: true; force: true }): Promise<void>;
}

declare module "node:url" {
  export function fileURLToPath(url: URL): string;
}

declare module "bun:test" {
  export function test(name: string, callback: () => void | Promise<void>): void;

  export function expect<T>(value: T): {
    toBe(expected: unknown): void;
    toBeGreaterThan(expected: number): void;
    toHaveLength(expected: number): void;
    toEqual(expected: unknown): void;
    toBeNull(): void;
    toContain(expected: unknown): void;
    not: { toContain(expected: unknown): void };
    rejects: { toThrow(message: string): Promise<void> };
  };
}
