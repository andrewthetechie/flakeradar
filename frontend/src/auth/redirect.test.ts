// The redirect seam itself: the page's tests mock it, so it is checked here.
import { afterEach, describe, expect, it, vi } from "vitest";
import { assign, isRefusedScheme, isWebUrl } from "./redirect";

afterEach(() => vi.unstubAllGlobals());

describe("isWebUrl", () => {
  it("is true only for the schemes a browser navigates away for", () => {
    expect(isWebUrl("https://client.example/callback")).toBe(true);
    expect(isWebUrl("http://127.0.0.1:33418/callback")).toBe(true);
    expect(isWebUrl("cursor://callback")).toBe(false);
    expect(isWebUrl("not a url")).toBe(false);
  });
});

describe("isRefusedScheme", () => {
  it("refuses script and local schemes, and whatever does not parse", () => {
    for (const url of [
      "javascript:alert(1)",
      "data:text/html,x",
      "blob:x",
      "file:///etc/passwd",
      "not a url",
    ]) {
      expect(isRefusedScheme(url), url).toBe(true);
    }
    expect(isRefusedScheme("cursor://callback")).toBe(false);
  });
});

describe("assign", () => {
  it("sends the browser to the URL", () => {
    const go = vi.fn();
    vi.stubGlobal("location", { assign: go });
    assign("https://client.example/callback?code=1");
    expect(go).toHaveBeenCalledWith("https://client.example/callback?code=1");
  });
});
