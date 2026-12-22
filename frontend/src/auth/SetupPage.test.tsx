import { render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { SETUP_COMMAND, SetupPage } from "./SetupPage";

afterEach(() => {
  window.history.replaceState(null, "", "/");
});

describe("SetupPage", () => {
  it("names the CLI command and prompts, never an argument", () => {
    render(<SetupPage />);
    expect(screen.getByText(SETUP_COMMAND)).toHaveTextContent("flakeradar admin create <username>");
    expect(screen.getByText(/prompts for a password/)).toBeInTheDocument();
  });

  it("rewrites a deep link to /setup", () => {
    window.history.replaceState(null, "", "/account");
    render(<SetupPage />);
    expect(window.location.pathname).toBe("/setup");
  });

  it("the sign-in link is a full navigation, so the state call runs again", () => {
    render(<SetupPage />);
    expect(screen.getByRole("link", { name: "Go to sign in" })).toHaveAttribute("href", "/login");
  });
});
