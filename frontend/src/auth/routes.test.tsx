// The path helpers: which URL the 401 redirect and the login page hand back
// to, and which `?next=` values are refused.
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  isAuthPage,
  isSignedInPath,
  loginUrlFor,
  navigate,
  returnTargetFrom,
  safeReturnTarget,
  useLocation,
} from "./routes";

describe("safeReturnTarget", () => {
  it("keeps same-origin paths, with their query", () => {
    expect(safeReturnTarget("/account")).toBe("/account");
    expect(safeReturnTarget("/?repo=x&view=jobs")).toBe("/?repo=x&view=jobs");
    expect(safeReturnTarget("/admin/users")).toBe("/admin/users");
  });

  it("refuses everything that is not a same-origin path", () => {
    expect(safeReturnTarget(null)).toBe("/");
    expect(safeReturnTarget("")).toBe("/");
    expect(safeReturnTarget("https://evil.example/")).toBe("/");
    expect(safeReturnTarget("//evil.example")).toBe("/");
    expect(safeReturnTarget("/\\evil.example")).toBe("/");
    expect(safeReturnTarget("/..//evil.example")).toBe("/");
    expect(safeReturnTarget("/.%2e//evil.example")).toBe("/");
    expect(safeReturnTarget("/%2e%2e//evil.example")).toBe("/");
    expect(safeReturnTarget("/a/..//evil.example/x")).toBe("/");
    expect(safeReturnTarget(`/${"a".repeat(2048)}`)).toBe("/");
    // Control characters vanish inside the URL parser and can turn a path
    // into a protocol-relative URL; they are refused before it runs.
    expect(safeReturnTarget("/\t/evil.example")).toBe("/");
    expect(safeReturnTarget("/\n/evil.example")).toBe("/");
    expect(safeReturnTarget("/\r/evil.example")).toBe("/");
  });

  it("keeps a same-origin target as pathname + search + hash", () => {
    // A bare relative word resolves against this origin, so it stays.
    expect(safeReturnTarget("account")).toBe("/account");
    expect(safeReturnTarget("/account#keys")).toBe("/account#keys");
  });
});

describe("returnTargetFrom", () => {
  it("reads next out of a search string", () => {
    expect(returnTargetFrom("?next=%2Faccount")).toBe("/account");
    expect(returnTargetFrom("?next=//evil.example")).toBe("/");
    expect(returnTargetFrom("")).toBe("/");
  });
});

describe("loginUrlFor", () => {
  it("carries next except for the default landing", () => {
    expect(loginUrlFor("/")).toBe("/login");
    expect(loginUrlFor("/account")).toBe("/login?next=%2Faccount");
    expect(loginUrlFor("/?repo=x")).toBe("/login?next=%2F%3Frepo%3Dx");
  });

  it("keeps a provider refusal in the address, with or without next", () => {
    expect(loginUrlFor("/", "no_group_match")).toBe("/login?provider_error=no_group_match");
    expect(loginUrlFor("/account", "unknown_groups")).toBe(
      "/login?next=%2Faccount&provider_error=unknown_groups",
    );
    expect(loginUrlFor("/", "")).toBe("/login");
  });
});

describe("path predicates", () => {
  it("knows the signed-in paths and the auth pages", () => {
    expect(isSignedInPath("/account")).toBe(true);
    expect(isSignedInPath("/admin/audit")).toBe(true);
    expect(isSignedInPath("/admin/group-mappings")).toBe(true);
    expect(isSignedInPath("/admin/other")).toBe(false);
    expect(isSignedInPath("/")).toBe(false);
    expect(isAuthPage("/login")).toBe(true);
    expect(isAuthPage("/setup")).toBe(true);
    expect(isAuthPage("/account")).toBe(false);
  });
});

describe("navigate + useLocation", () => {
  afterEach(() => {
    window.history.replaceState(null, "", "/");
  });

  it("pushes, replaces, and wakes useLocation the same way popstate does", async () => {
    const user = userEvent.setup();
    function Probe() {
      const loc = useLocation();
      return (
        <button type="button" onClick={() => navigate("/login?next=%2Faccount")}>
          {loc.path}|{loc.search}
        </button>
      );
    }
    window.history.replaceState(null, "", "/");
    render(<Probe />);
    expect(screen.getByRole("button").textContent).toBe("/|");
    await user.click(screen.getByRole("button"));
    expect(screen.getByRole("button").textContent).toBe("/login|?next=%2Faccount");
    expect(window.location.pathname).toBe("/login");
    // Replace rewrites the entry without adding one.
    const pushed = window.history.length;
    navigate("/setup", true);
    expect(window.location.pathname).toBe("/setup");
    expect(window.history.length).toBe(pushed);
    // The back button is popstate, and useLocation follows it.
    window.history.back();
    await vi.waitFor(() => {
      expect(screen.getByRole("button").textContent).toBe("/login|?next=%2Faccount");
    });
  });
});
