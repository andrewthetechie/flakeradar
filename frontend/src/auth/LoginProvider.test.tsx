// The provider login on /login: the button above the password form, the
// single-use link page (the secret leaves the address bar at once and stays
// out of storage, titles and URLs), the refusal sentences, and the notes.
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
const assign = vi.fn();
vi.mock("./redirect", () => ({
  assign: (url: string) => assign(url),
  isWebUrl: (url: string) => /^https?:\/\//i.test(url),
  isRefusedScheme: (url: string) => /^(javascript|data|blob|file):/i.test(url),
}));
import { LoginPage } from "./LoginPage";
import { GENERIC_PROVIDER_ERROR, providerErrorMessage } from "./providerErrors";
import { jsonResponse, unmatched } from "../test/authStub";

type Call = { url: string; body: unknown };

function stubCalls(reply: (call: Call) => Response | Promise<Response>): Call[] {
  const calls: Call[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn((url: string, init?: RequestInit) => {
      const call: Call = { url, body: init?.body ? JSON.parse(String(init.body)) : null };
      calls.push(call);
      return Promise.resolve(reply(call));
    }),
  );
  return calls;
}

const at = (path: string) => window.history.replaceState(null, "", path);
const provider = { button_label: "Sign in with Keycloak" };

afterEach(() => {
  cleanup();
  assign.mockClear();
  vi.unstubAllGlobals();
  window.localStorage.clear();
  document.title = "";
  at("/");
});

describe("provider button", () => {
  it("sits above the password form and starts a provider login with the return page", async () => {
    const user = userEvent.setup();
    const calls = stubCalls(({ url }) => {
      if (url === "/api/auth/oidc/start")
        return jsonResponse(200, { authorize_url: "https://idp.example/authorize?state=s" });
      return unmatched(url);
    });
    render(
      <LoginPage
        captchaAvailable
        provider={provider}
        next="/account"
        onSignedIn={async () => {}}
      />,
    );
    const button = screen.getByRole("button", { name: "Sign in with Keycloak" });
    const username = screen.getByLabelText("Username");
    expect(
      button.compareDocumentPosition(username) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(screen.getByLabelText("Password")).toBeInTheDocument();
    expect(screen.getByText(/Sign in through your identity provider/)).toBeInTheDocument();
    await user.click(button);
    await waitFor(() =>
      expect(assign).toHaveBeenCalledWith("https://idp.example/authorize?state=s"),
    );
    expect(calls[0].body).toEqual({ next: "/account" });
    expect("link" in (calls[0].body as object)).toBe(false);
  });

  it("is absent when no provider is configured", () => {
    render(<LoginPage captchaAvailable onSignedIn={async () => {}} />);
    expect(screen.queryByRole("button", { name: /Sign in with/ })).toBeNull();
    expect(screen.getByLabelText("Username")).toBeInTheDocument();
  });

  it("announces each start refusal with a safe sentence", async () => {
    const user = userEvent.setup();
    const cases: Array<[() => Response | Promise<Response>, string]> = [
      [() => jsonResponse(404, { detail: "Provider login is not configured" }), "not configured"],
      [() => jsonResponse(502, { detail: "bad answer" }), "could not reach the identity provider"],
      [() => jsonResponse(503, { detail: "unreachable" }), "could not reach the identity provider"],
      [() => jsonResponse(500, { detail: "boom" }), "did not complete"],
      [() => jsonResponse(429, {}, { "Retry-After": "4" }), "Try again in 4 seconds"],
      [() => jsonResponse(200, { authorize_url: "javascript:alert(1)" }), "invalid address"],
      [() => Promise.reject(new Error("offline")), "Could not reach the FlakeRadar API"],
    ];
    for (const [reply, expected] of cases) {
      stubCalls(() => reply());
      render(<LoginPage captchaAvailable provider={provider} onSignedIn={async () => {}} />);
      await user.click(screen.getByRole("button", { name: "Sign in with Keycloak" }));
      await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent(expected));
      // The alert takes focus in an effect that lands after the refusal
      // renders; waitFor is what proves the move, not the timing.
      await waitFor(() => expect(screen.getByRole("alert")).toHaveFocus());
      expect(screen.getByLabelText("Username")).not.toHaveFocus();
      expect(assign).not.toHaveBeenCalled();
      cleanup();
    }
  });
});

describe("single-use link page", () => {
  it("ignores a link preview that answers or fails after the page is gone", async () => {
    for (const kind of ["resolve", "reject"] as const) {
      at(`/login#link=secret-gone-${kind}`);
      let settle: (value: Response | Error) => void = () => {};
      const pending = new Promise<Response>((resolve, reject) => {
        settle = (value) => (value instanceof Error ? reject(value) : resolve(value));
      });
      vi.stubGlobal(
        "fetch",
        vi.fn((url: string) => (url === "/api/auth/link" ? pending : unmatched(url))),
      );
      const { unmount } = render(
        <LoginPage captchaAvailable provider={provider} onSignedIn={async () => {}} />,
      );
      unmount();
      settle(kind === "resolve" ? jsonResponse(200, { username: "carol" }) : new Error("offline"));
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      expect(document.body.textContent).not.toContain("carol");
      expect(document.body.textContent).not.toContain("offline");
      cleanup();
    }
  });

  it("removes the secret at once, names the User before the button works, and posts it only in bodies", async () => {
    const user = userEvent.setup();
    at("/login?next=%2Faccount#link=secret-token-1");
    let release: (response: Response) => void = () => {};
    const preview = new Promise<Response>((resolve) => (release = resolve));
    const calls: Call[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        calls.push({ url, body: init?.body ? JSON.parse(String(init.body)) : null });
        if (url === "/api/auth/link") return preview;
        if (url === "/api/auth/oidc/start")
          return Promise.resolve(
            jsonResponse(200, { authorize_url: "https://idp.example/authorize?state=s2" }),
          );
        return unmatched(url);
      }),
    );
    render(
      <LoginPage
        captchaAvailable
        provider={provider}
        next="/account"
        onSignedIn={async () => {}}
      />,
    );
    // The address bar is already clean before the preview answers.
    expect(window.location.search).toBe("?next=%2Faccount");
    expect(window.location.hash).toBe("");
    expect(document.body.textContent).not.toContain("secret-token-1");
    expect(document.title).not.toContain("secret-token-1");
    expect(window.localStorage.length).toBe(0);
    expect(calls[0].url).toBe("/api/auth/link");
    expect(calls[0].body).toEqual({ token: "secret-token-1" });
    const button = screen.getByRole("button", { name: "Sign in with Keycloak" });
    expect(button).toBeDisabled();
    expect(screen.getByText("Checking this link…")).toBeInTheDocument();

    release(jsonResponse(200, { username: "carol" }));
    const named = await screen.findByText("carol");
    expect(named.closest("p")).toHaveTextContent(
      "This link connects the User carol to your account at the identity provider. It works once. If this User has a password, the password and two-factor codes stop working.",
    );
    expect(named.closest("p")).not.toHaveTextContent("Group mapping");
    expect(button).toBeEnabled();
    // The button takes focus in an effect that lands after carol renders.
    await waitFor(() => expect(button).toHaveFocus());
    // The password form is not the main way while a valid link is open.
    expect(screen.queryByLabelText("Username")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Sign in with a password instead" }));
    expect(screen.getByLabelText("Username")).toHaveFocus();
    expect(screen.getByLabelText("Password")).toBeInTheDocument();
    await user.click(button);
    await waitFor(() =>
      expect(assign).toHaveBeenCalledWith("https://idp.example/authorize?state=s2"),
    );
    expect(calls[1].url).toBe("/api/auth/oidc/start");
    expect(calls[1].body).toEqual({ next: "/account", link: "secret-token-1" });
    expect(calls.map((c) => c.url).join(" ")).not.toContain("secret-token-1");
  });

  it("refuses an invalid, limited or unreachable preview and keeps the button disabled", async () => {
    const cases: Array<[() => Response | Promise<Response>, string]> = [
      [
        () => jsonResponse(404, { detail: "This link is not valid or has expired" }),
        "This link is not valid or has expired. Ask an admin",
      ],
      [() => jsonResponse(429, {}, { "Retry-After": "5" }), "Try again in 5 seconds"],
      [() => Promise.reject(new Error("offline")), "Could not reach the FlakeRadar API"],
    ];
    for (const [reply, expected] of cases) {
      at("/login#link=secret-token-2");
      stubCalls(({ url }) => (url === "/api/auth/link" ? reply() : unmatched(url)));
      render(<LoginPage captchaAvailable provider={provider} onSignedIn={async () => {}} />);
      await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent(expected));
      await waitFor(() => expect(screen.getByRole("alert")).toHaveFocus());
      expect(screen.getByRole("button", { name: "Sign in with Keycloak" })).toBeDisabled();
      expect(window.location.search).toBe("");
      cleanup();
    }
  });

  it("ignores a link in the query string", async () => {
    at("/login?link=secret-query");
    const calls = stubCalls(({ url }) => unmatched(url));
    render(<LoginPage captchaAvailable provider={provider} onSignedIn={async () => {}} />);
    expect(screen.getByLabelText("Username")).toBeInTheDocument();
    expect(screen.queryByText("Checking this link…")).toBeNull();
    expect(calls).toEqual([]);
  });

  it("says provider login is off when a link opens without a configured provider", async () => {
    at("/login#link=secret-token-3");
    stubCalls(({ url }) =>
      url === "/api/auth/link" ? jsonResponse(200, { username: "carol" }) : unmatched(url),
    );
    render(<LoginPage captchaAvailable onSignedIn={async () => {}} />);
    expect(
      await screen.findByText(/Provider login is not configured\. Ask an operator/),
    ).toBeInTheDocument();
    expect(screen.getByText("carol")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Sign in with Keycloak" })).toBeNull();
  });

  it("refuses a start whose link became unusable before the button was pressed", async () => {
    const user = userEvent.setup();
    at("/login#link=secret-token-4");
    stubCalls(({ url }) => {
      if (url === "/api/auth/link") return jsonResponse(200, { username: "carol" });
      if (url === "/api/auth/oidc/start")
        return jsonResponse(404, { detail: "This link is not valid or has expired" });
      return unmatched(url);
    });
    render(<LoginPage captchaAvailable provider={provider} onSignedIn={async () => {}} />);
    await screen.findByText("carol");
    await user.click(screen.getByRole("button", { name: "Sign in with Keycloak" }));
    await waitFor(() =>
      expect(screen.getByRole("alert")).toHaveTextContent("Ask an admin to send you a new link"),
    );
  });
});

describe("provider refusals and notes", () => {
  const codes = [
    "disabled",
    "link_unknown",
    "link_expired",
    "link_used",
    "identity_in_use",
    "unknown_identity",
    "last_local_admin",
    "unknown_groups",
    "no_group_match",
    "username_missing",
    "provider_busy",
    "login_expired",
    "invalid_request",
    "provider_failed",
    "provider_unavailable",
    "provider_refused",
    "provider_disabled",
  ];

  it("gives every refusal code a sentence with the reason and who can fix it", () => {
    for (const code of codes) {
      const sentence = providerErrorMessage(code);
      expect(sentence, code).toBeTruthy();
      expect(sentence, code).toMatch(/admin|operator|Start again|Try again/);
    }
    expect(providerErrorMessage("login_expired")).toBe(
      "This login started in another tab or browser. Start again.",
    );
    expect(providerErrorMessage("identity_in_use")).toBe(
      "This provider identity belongs to another User, or you signed in twice at once. Try again, or ask an admin to check the User and the link.",
    );
    expect(providerErrorMessage("provider_refused")).toContain("identity provider refused");
    expect(providerErrorMessage("unknown_groups")).toBe(
      "The identity provider did not send a groups claim FlakeRadar can use. Ask an operator to check the provider settings, or sign in with your password.",
    );
    expect(providerErrorMessage("no_group_match")).toBe(
      "None of your groups grants access to FlakeRadar. Ask an admin to add your group to the Group mapping.",
    );
    expect(providerErrorMessage("username_missing")).toBe(
      "The identity provider sent no usable username. Ask an operator to check the username claim, or sign in with your password.",
    );
    expect(providerErrorMessage("provider_busy")).toBe("Sign-in is busy. Try again in a moment.");
    expect(providerErrorMessage(null)).toBeNull();
    expect(providerErrorMessage("")).toBeNull();
  });

  it("shows a known refusal, and a safe general sentence for an unknown code, with focus on the alert", () => {
    at("/login?provider_error=disabled");
    render(<LoginPage captchaAvailable provider={provider} onSignedIn={async () => {}} />);
    expect(screen.getByRole("alert")).toHaveTextContent(
      "This User is disabled. Ask an admin to enable the User.",
    );
    expect(screen.getByRole("alert")).toHaveFocus();
    expect(screen.getByLabelText("Username")).not.toHaveFocus();
    cleanup();

    at("/login?provider_error=not-a-real-code");
    render(<LoginPage captchaAvailable provider={provider} onSignedIn={async () => {}} />);
    expect(screen.getByRole("alert")).toHaveTextContent(GENERIC_PROVIDER_ERROR);
    expect(screen.getByRole("alert")).toHaveFocus();
    expect(document.body.textContent).not.toContain("not-a-real-code");
  });

  it("notes after logout that the provider session may still be open", () => {
    render(<LoginPage captchaAvailable logoutNote onSignedIn={async () => {}} />);
    expect(screen.getByRole("status")).toHaveTextContent(
      "Your session at the identity provider may still be open",
    );
    cleanup();
    render(<LoginPage captchaAvailable onSignedIn={async () => {}} />);
    expect(screen.queryByText(/may still be open/)).toBeNull();
  });
});
