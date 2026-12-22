// Vitest setup: jest-dom matchers (toBeInTheDocument, toBeDisabled, ...) and
// DOM cleanup between tests (not automatic without Vitest globals).
import "@testing-library/jest-dom/vitest";
import { cleanup } from "@testing-library/react";
import { afterEach } from "vitest";

afterEach(() => cleanup());

// jsdom 31 + Vitest's Blob bridge throws when URL.createObjectURL is handed a
// jsdom Blob. Components only need an opaque blob: URL they later revoke, so
// give tests a deterministic stand-in (individual tests may still spy on it).
let nextObjectUrl = 0;
Object.defineProperty(URL, "createObjectURL", {
  configurable: true,
  writable: true,
  value: () => `blob:local/${++nextObjectUrl}`,
});
Object.defineProperty(URL, "revokeObjectURL", {
  configurable: true,
  writable: true,
  value: () => {},
});
