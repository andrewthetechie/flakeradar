import { describe, expect, it } from "vitest";
import { PASSWORD_RULES, passwordValid } from "./passwordRules";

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
