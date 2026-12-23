import { describe, expect, it } from "vitest";
import { safeHttpUrl } from "./safeUrl";

describe("safeHttpUrl", () => {
  it("accepts only absolute http and https links", () => {
    expect(safeHttpUrl("https://github.com/acme/app/issues/1")).toBe(
      "https://github.com/acme/app/issues/1",
    );
    expect(safeHttpUrl("http://127.0.0.1:33418/callback")).toBe("http://127.0.0.1:33418/callback");
    for (const value of [
      "javascript:alert(1)",
      "data:text/html,<script>alert(1)</script>",
      "blob:http://localhost/abc",
      "file:///etc/passwd",
      "mailto:user@example.com",
      "//evil.example/",
      "/relative",
      "not a url",
      "",
      null,
      undefined,
    ]) {
      expect(safeHttpUrl(value), String(value)).toBeNull();
    }
  });
});
