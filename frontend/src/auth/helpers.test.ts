import { describe, expect, it } from "vitest";
import { PASSWORD_RULES, passwordValid } from "./passwordRules";
import { svgDataUri } from "./svgDataUri";

describe("password rules", () => {
  it("marks each rule separately", () => {
    const longNoDigit = "abcdefghijklm!";
    const labels = (p: string) =>
      PASSWORD_RULES.filter((rule) => !rule.met(p)).map((rule) => rule.label);
    expect(labels("short!")).toContain("At least 12 characters");
    expect(labels(longNoDigit)).toContain("Contains a digit");
    expect(labels("longenough1234")).toContain("Contains a special character");
    expect(labels("!!!!1111!!!!1")).toContain("Contains a letter");
    expect(labels("Good-enough-1!")).toEqual([]);
  });

  it("accepts exactly when every rule is met", () => {
    expect(passwordValid("Good-enough-1!")).toBe(true);
    expect(passwordValid("short1!")).toBe(false);
  });

  it("accepts non-Latin letters and digits the server accepts", () => {
    expect(passwordValid("Ñoño-correcto-3!")).toBe(true);
    expect(passwordValid("とてもながいパスワード３！")).toBe(true);
    expect(passwordValid("Σωστά-κωδικό-7?")).toBe(true);
    // Arabic-Indic digits count as digits.
    expect(PASSWORD_RULES.find((r) => r.label === "Contains a digit")?.met("٣٣٣٣٣٣٣٣٣٣٣٣!")).toBe(
      true,
    );
  });
});

describe("svgDataUri", () => {
  it("base64-encodes an ASCII svg as an image data URI", () => {
    const uri = svgDataUri('<svg xmlns="http://www.w3.org/2000/svg"></svg>');
    expect(uri.startsWith("data:image/svg+xml;base64,")).toBe(true);
    expect(atob(uri.slice("data:image/svg+xml;base64,".length))).toBe(
      '<svg xmlns="http://www.w3.org/2000/svg"></svg>',
    );
  });

  it("survives non-Latin1 characters (UTF-8 through TextEncoder)", () => {
    const uri = svgDataUri("<svg>画像✓</svg>");
    const decoded = decodeURIComponent(escape(atob(uri.split(",")[1] ?? "")));
    expect(decoded).toBe("<svg>画像✓</svg>");
  });
});
