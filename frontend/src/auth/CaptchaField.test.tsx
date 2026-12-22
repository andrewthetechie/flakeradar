// The captcha field's own wiring: the widget is loaded lazily, a verified
// statechange lifts the payload, an error clears it, and unmount clears it too.
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CaptchaField, type WidgetLoader } from "./CaptchaField";

afterEach(() => vi.unstubAllGlobals());

/** The widget element itself — not the placeholder <p> that precedes it. */
const widget = async () =>
  await vi.waitFor(() => {
    const el = screen.getByTestId("captcha").firstElementChild as HTMLElement;
    expect(el.tagName).toBe("ALTCHA-WIDGET");
    return el;
  });

function fire(el: HTMLElement, detail: unknown) {
  el.dispatchEvent(new CustomEvent("statechange", { detail, bubbles: false }));
}

describe("CaptchaField", () => {
  it("renders the widget only once the loader resolved", async () => {
    let resolve!: () => void;
    const loader: WidgetLoader = () => new Promise((r) => (resolve = () => r({})));
    render(<CaptchaField onPayload={() => {}} loadWidget={loader} />);
    expect(screen.getByText("Loading challenge…")).toBeInTheDocument();
    resolve();
    const el = await widget();
    expect(el.getAttribute("challenge")).toBe("/api/auth/captcha");
    expect(el.getAttribute("auto")).toBe("onload");
  });

  it("lifts the payload on verified and clears it on error", async () => {
    const loader: WidgetLoader = () => Promise.resolve({});
    const onPayload = vi.fn();
    render(<CaptchaField onPayload={onPayload} loadWidget={loader} />);
    const el = await widget();
    fire(el, { state: "verified", payload: "proof-9" });
    expect(onPayload).toHaveBeenLastCalledWith("proof-9");
    fire(el, { state: "error" });
    expect(onPayload).toHaveBeenLastCalledWith(null);
    fire(el, { state: "verified" });
    // A verified state without a payload is still nothing to submit.
    expect(onPayload).toHaveBeenLastCalledWith(null);
  });

  it("announces a failed load and offers a retry that loads again", async () => {
    let attempts = 0;
    const loader: WidgetLoader = () => {
      attempts++;
      return attempts === 1 ? Promise.reject(new TypeError("chunk gone")) : Promise.resolve({});
    };
    const onPayload = vi.fn();
    render(<CaptchaField onPayload={onPayload} loadWidget={loader} />);
    const alert = await vi.waitFor(() => screen.getByRole("alert"));
    expect(alert).toHaveTextContent("The challenge failed to load.");
    expect(screen.queryByText("Loading challenge…")).toBeNull();
    await userEvent.setup().click(screen.getByRole("button", { name: "Retry" }));
    const el = await widget();
    expect(el.tagName).toBe("ALTCHA-WIDGET");
    expect(attempts).toBe(2);
  });

  it("clears the payload on unmount", async () => {
    const loader: WidgetLoader = () => Promise.resolve({});
    const onPayload = vi.fn();
    const { unmount } = render(<CaptchaField onPayload={onPayload} loadWidget={loader} />);
    const el = await widget();
    fire(el, { state: "verified", payload: "proof" });
    onPayload.mockClear();
    unmount();
    expect(onPayload).toHaveBeenCalledWith(null);
  });
});
