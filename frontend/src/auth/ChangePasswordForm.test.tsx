// The change-password form, in both roles: the rules, the mismatch guard, the
// server's detail on refusal, and the refresh the gate depends on.
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ChangePasswordForm } from "./ChangePasswordForm";
import { jsonResponse, stubAuthFetch } from "../test/authStub";

afterEach(() => vi.unstubAllGlobals());

const fill = async (
  user: ReturnType<typeof userEvent.setup>,
  current: string,
  next: string,
  confirm = next,
) => {
  await user.type(screen.getByLabelText("Current password"), current);
  await user.type(screen.getByLabelText("New password"), next);
  await user.type(screen.getByLabelText("Repeat new password"), confirm);
};

describe("ChangePasswordForm", () => {
  it("shows the four rules and ticks them as they are met", async () => {
    const user = userEvent.setup();
    render(<ChangePasswordForm onSaved={vi.fn()} />);
    for (const label of [
      /At least 12 characters/,
      /Contains a letter/,
      /Contains a digit/,
      /Contains a special character/,
    ]) {
      expect(screen.getByText(label)).toBeInTheDocument();
    }
    await user.type(screen.getByLabelText("New password"), "Good-enough-1!");
    expect(screen.getByText(/At least 12 characters/).className).toContain("text-good");
  });

  it("refuses to submit until every rule is met and the repeats match", async () => {
    const user = userEvent.setup();
    render(<ChangePasswordForm onSaved={vi.fn()} />);
    await fill(user, "current", "short", "short");
    expect(screen.getByRole("button", { name: "Change password" })).toBeDisabled();
    await user.clear(screen.getByLabelText("New password"));
    await user.type(screen.getByLabelText("New password"), "Good-enough-1!");
    expect(screen.getByText("The two new passwords differ.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Change password" })).toBeDisabled();
  });

  it("refuses a new password equal to the current one before sending", async () => {
    const user = userEvent.setup();
    const onSaved = vi.fn(async () => {});
    const urls = stubAuthFetch([]);
    render(<ChangePasswordForm onSaved={onSaved} />);
    await fill(user, "Good-enough-1!", "Good-enough-1!");
    expect(screen.getByRole("button", { name: "Change password" })).toBeDisabled();
    expect(
      screen.getByText(/new password must be different from your current password/i),
    ).toBeInTheDocument();
    await user.clear(screen.getByLabelText("New password"));
    await user.type(screen.getByLabelText("New password"), "Other-enough-2!");
    await user.clear(screen.getByLabelText("Repeat new password"));
    await user.type(screen.getByLabelText("Repeat new password"), "Other-enough-2!");
    expect(screen.getByRole("button", { name: "Change password" })).toBeEnabled();
    expect(urls).toEqual([]);
  });

  it("sends current and new, then refreshes", async () => {
    const user = userEvent.setup();
    const onSaved = vi.fn(async () => {});
    const urls = stubAuthFetch([
      ["/api/account/password", () => new Response(null, { status: 204 })],
    ]);
    render(<ChangePasswordForm onSaved={onSaved} />);
    await fill(user, "current", "Good-enough-1!");
    await user.click(screen.getByRole("button", { name: "Change password" }));
    expect(urls[0]).toBe("/api/account/password");
    await vi.waitFor(() => expect(onSaved).toHaveBeenCalledOnce());
    // The form clears after saving.
    expect(screen.getByLabelText("Current password")).toHaveValue("");
  });

  it("announces the server's refusal", async () => {
    const user = userEvent.setup();
    stubAuthFetch([
      [
        "/api/account/password",
        () => jsonResponse(400, { detail: "That is your current password." }),
      ],
    ]);
    render(<ChangePasswordForm onSaved={vi.fn()} />);
    await fill(user, "current", "Good-enough-1!");
    await user.click(screen.getByRole("button", { name: "Change password" }));
    await vi.waitFor(() =>
      expect(screen.getByRole("alert")).toHaveTextContent("That is your current password."),
    );
  });
});
