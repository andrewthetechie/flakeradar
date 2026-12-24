// The login page's step machine: password first, the captcha when asked, the
// code or recovery code under the ticket, the 429 wait counted down, and focus
// moving with the step.
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
// The widget's real module registers a custom element and touches browser
// APIs jsdom lacks; the login tests exercise the wiring around it.
vi.mock("altcha", () => ({}));
import { LoginPage } from "./LoginPage";
import { jsonResponse, unmatched } from "../test/authStub";

type Call = { url: string; body: unknown };

/** Stubs fetch with a reply per call, in order, recording URL and JSON body. */
function stubByCall(replies: Array<(call: Call) => Response>) {
  const calls: Call[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn((url: string, init?: RequestInit) => {
      const call: Call = { url, body: init?.body ? JSON.parse(String(init.body)) : null };
      const reply = replies[Math.min(calls.length, replies.length - 1)];
      // The replies are sign-in answers, so nothing else gets one.
      if (!url.startsWith("/api/auth/login")) return unmatched(url);
      calls.push(call);
      return Promise.resolve(reply(call));
    }),
  );
  return calls;
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function renderLogin(onSignedIn = vi.fn(async () => {})) {
  render(<LoginPage captchaAvailable onSignedIn={onSignedIn} />);
  return { onSignedIn };
}

async function fillPassword(user: ReturnType<typeof userEvent.setup>, username = "ada") {
  await user.type(screen.getByLabelText("Username"), username);
  await user.type(screen.getByLabelText("Password"), "pw");
}

// A fresh Response per call: a Response body reads once.
const totpRequired = () => jsonResponse(200, { status: "totp_required", ticket: "ticket-1" });

describe("password step", () => {
  it("disables Sign in until username and password are filled", async () => {
    const user = userEvent.setup();
    stubByCall([() => jsonResponse(200, { status: "ok", user: {} })]);
    renderLogin();
    const button = screen.getByRole("button", { name: "Sign in" });
    expect(button).toBeDisabled();
    await fillPassword(user);
    expect(button).toBeEnabled();
  });

  it("sends the credentials and calls onSignedIn on ok", async () => {
    const user = userEvent.setup();
    const calls = stubByCall([
      () => jsonResponse(200, { status: "ok", user: { id: 1, username: "ada" } }),
    ]);
    const { onSignedIn } = renderLogin();
    await fillPassword(user);
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    expect(calls[0].body).toEqual({ username: "ada", password: "pw" });
    await vi.waitFor(() => expect(onSignedIn).toHaveBeenCalledOnce());
  });

  it("announces the server's detail on a wrong password and stays on the step", async () => {
    const user = userEvent.setup();
    stubByCall([() => jsonResponse(401, { detail: "Wrong username or password." })]);
    renderLogin();
    await fillPassword(user);
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await vi.waitFor(() =>
      expect(screen.getByRole("alert")).toHaveTextContent("Wrong username or password."),
    );
    expect(screen.getByLabelText("Username")).toBeInTheDocument();
  });

  it("shows the captcha once the server asks for it, and blocks submit until solved", async () => {
    const user = userEvent.setup();
    stubByCall([() => jsonResponse(401, { detail: "prove it", captcha_required: true })]);
    renderLogin();
    await fillPassword(user);
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await vi.waitFor(() => expect(screen.getByTestId("captcha")).toBeInTheDocument());
    expect(screen.getByRole("button", { name: "Sign in" })).toBeDisabled();
  });

  it("sends the solved captcha payload with the retry", async () => {
    const user = userEvent.setup();
    const calls = stubByCall([
      () => jsonResponse(401, { detail: "prove it", captcha_required: true }),
      () => jsonResponse(200, { status: "ok", user: { id: 1 } }),
    ]);
    const { onSignedIn } = renderLogin();
    await fillPassword(user);
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await vi.waitFor(() => expect(screen.getByTestId("captcha")).toBeInTheDocument());
    // The widget reports the solved proof through its statechange event; wait
    // for the element itself, then let the listener effect attach before
    // dispatching.
    const widgetEl = await vi.waitFor(() => {
      const el = screen.getByTestId("captcha").firstElementChild as HTMLElement;
      expect(el.tagName).toBe("ALTCHA-WIDGET");
      return el;
    });
    await act(async () => {});
    fireEvent(
      widgetEl,
      new CustomEvent("statechange", { detail: { state: "verified", payload: "proof-1" } }),
    );
    expect(screen.getByRole("button", { name: "Sign in" })).toBeEnabled();
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    expect(calls[1].body).toEqual({ username: "ada", password: "pw", captcha: "proof-1" });
    await vi.waitFor(() => expect(onSignedIn).toHaveBeenCalledOnce());
  });

  it("starts the 429 wait with the Retry-After seconds, counted down", async () => {
    vi.useFakeTimers();
    stubByCall([() => jsonResponse(429, { detail: "slow" }, { "Retry-After": "3" })]);
    renderLogin();
    fireEvent.change(screen.getByLabelText("Username"), { target: { value: "ada" } });
    fireEvent.change(screen.getByLabelText("Password"), { target: { value: "pw" } });
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    await vi.waitFor(() =>
      expect(screen.getByRole("alert")).toHaveTextContent("Try again in 3 seconds"),
    );
    expect(screen.getByRole("button", { name: /Wait 3s/ })).toBeDisabled();
    // The countdown starts in an effect, which can run after the render above.
    // Time advanced before its interval exists would not be counted.
    await vi.waitFor(() => expect(vi.getTimerCount()).toBe(1));
    act(() => {
      vi.advanceTimersByTime(3000);
    });
    expect(screen.getByRole("button", { name: "Sign in" })).toBeEnabled();
  });
});

describe("failure handling", () => {
  it("announces a network failure instead of staying silent", async () => {
    const user = userEvent.setup();
    vi.stubGlobal(
      "fetch",
      vi.fn(() => Promise.reject(new TypeError("network down"))),
    );
    renderLogin();
    await fillPassword(user);
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await vi.waitFor(() =>
      expect(screen.getByRole("alert")).toHaveTextContent("Could not reach the FlakeRadar API"),
    );
  });

  it("does not wait for a captcha payload the server cannot serve", async () => {
    // captcha_available false, yet the login refuses with captcha_required.
    render(<LoginPage captchaAvailable={false} onSignedIn={vi.fn(async () => {})} />);
    const user = userEvent.setup();
    stubByCall([() => jsonResponse(401, { detail: "prove it", captcha_required: true })]);
    await fillPassword(user);
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await vi.waitFor(() => expect(screen.getByRole("alert")).toBeInTheDocument());
    // The widget is not rendered (nothing to serve), and sign-in stays possible.
    expect(screen.queryByTestId("captcha")).toBeNull();
    expect(screen.getByRole("button", { name: "Sign in" })).toBeEnabled();
  });

  it("starts a fresh captcha round after a failed attempt", async () => {
    const user = userEvent.setup();
    stubByCall([
      () => jsonResponse(401, { detail: "nope", captcha_required: true }),
      () => jsonResponse(401, { detail: "nope", captcha_required: true }),
    ]);
    renderLogin();
    await fillPassword(user);
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await act(async () => {});
    const firstWidget = await vi.waitFor(() => {
      const el = screen.getByTestId("captcha").firstElementChild as HTMLElement;
      expect(el.tagName).toBe("ALTCHA-WIDGET");
      return el;
    });
    fireEvent(
      firstWidget,
      new CustomEvent("statechange", { detail: { state: "verified", payload: "proof-1" } }),
    );
    expect(screen.getByRole("button", { name: "Sign in" })).toBeEnabled();

    // The retried attempt is refused again: the field remounts with a fresh
    // widget (the same payload is never resent), and sign-in is blocked until
    // the new challenge is solved.
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await vi.waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("nope"));
    expect(screen.getByRole("button", { name: "Sign in" })).toBeDisabled();
    const secondWidget = await vi.waitFor(() => {
      const el = screen.getByTestId("captcha").firstElementChild as HTMLElement;
      expect(el.tagName).toBe("ALTCHA-WIDGET");
      return el;
    });
    expect(secondWidget).not.toBe(firstWidget);
  });
});

describe("totp step", () => {
  it("focuses the username box on first load", () => {
    renderLogin();
    expect(screen.getByLabelText("Username")).toHaveFocus();
  });

  it("moves to the code step with focus on the code box, then signs in with the code", async () => {
    const user = userEvent.setup();
    const calls = stubByCall([
      () => totpRequired(),
      () => jsonResponse(200, { status: "ok", user: { id: 1 } }),
    ]);
    const { onSignedIn } = renderLogin();
    await fillPassword(user);
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await screen.findByRole("heading", { name: "Two-factor authentication" });
    // The code box takes focus in an effect that lands after the step renders;
    // waitFor is what proves the move, not the timing.
    await waitFor(() => expect(screen.getByLabelText("Authenticator code")).toHaveFocus());
    await user.type(screen.getByLabelText("Authenticator code"), "123456");
    await user.click(screen.getByRole("button", { name: "Verify" }));
    expect(calls[1].body).toEqual({ ticket: "ticket-1", code: "123456" });
    await vi.waitFor(() => expect(onSignedIn).toHaveBeenCalledOnce());
  });

  it("sends a recovery code when the toggle is on", async () => {
    const user = userEvent.setup();
    const calls = stubByCall([
      () => totpRequired(),
      () => jsonResponse(200, { status: "ok", user: { id: 1 } }),
    ]);
    renderLogin();
    await fillPassword(user);
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await screen.findByRole("heading", { name: "Two-factor authentication" });
    await user.click(screen.getByRole("checkbox"));
    await user.type(screen.getByLabelText("Recovery code"), "abcd-ef12");
    await user.click(screen.getByRole("button", { name: "Verify" }));
    await vi.waitFor(() =>
      expect(calls[1].body).toEqual({ ticket: "ticket-1", recovery_code: "abcd-ef12" }),
    );
  });

  it("announces a refused code and stays on the step", async () => {
    const user = userEvent.setup();
    stubByCall([
      () => totpRequired(),
      () => jsonResponse(401, { detail: "That code was already used." }),
    ]);
    renderLogin();
    await fillPassword(user);
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await screen.findByRole("heading", { name: "Two-factor authentication" });
    await user.type(screen.getByLabelText("Authenticator code"), "123456");
    await user.click(screen.getByRole("button", { name: "Verify" }));
    await vi.waitFor(() =>
      expect(screen.getByRole("alert")).toHaveTextContent("That code was already used."),
    );
    expect(screen.getByLabelText("Authenticator code")).toBeInTheDocument();
  });

  it("counts down a 429 on the totp step too", async () => {
    vi.useFakeTimers();
    stubByCall([
      () => totpRequired(),
      () => jsonResponse(429, { detail: "slow" }, { "Retry-After": "2" }),
    ]);
    renderLogin();
    fireEvent.change(screen.getByLabelText("Username"), { target: { value: "ada" } });
    fireEvent.change(screen.getByLabelText("Password"), { target: { value: "pw" } });
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    await vi.waitFor(() => screen.getByLabelText("Authenticator code"));
    fireEvent.change(screen.getByLabelText("Authenticator code"), { target: { value: "1" } });
    fireEvent.click(screen.getByRole("button", { name: "Verify" }));
    await vi.waitFor(() =>
      expect(screen.getByRole("alert")).toHaveTextContent("Try again in 2 seconds"),
    );
    expect(screen.getByRole("button", { name: /Wait 2s/ })).toBeDisabled();
  });
});
