// The header user menu: what a write user sees, what an admin sees extra, and
// the close behaviors. Sign-out is the context's move, tested at the shell.
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { UserMenu } from "./UserMenu";
import { aMe } from "../test/authStub";

afterEach(() => {
  window.history.replaceState(null, "", "/");
});

describe("UserMenu", () => {
  it("shows the username and the account link for a write user, no admin links", async () => {
    const user = userEvent.setup();
    const onSignOut = vi.fn();
    render(<UserMenu me={aMe()} onSignOut={onSignOut} />);
    await user.click(screen.getByRole("button", { name: /ada/ }));
    expect(screen.getByRole("menu")).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Account" })).toHaveAttribute("href", "/account");
    expect(screen.queryByRole("menuitem", { name: "Users" })).toBeNull();
    await user.click(screen.getByRole("menuitem", { name: "Log out" }));
    expect(onSignOut).toHaveBeenCalledOnce();
  });

  it("shows the admin pages for an admin", async () => {
    const user = userEvent.setup();
    render(<UserMenu me={aMe({ access_level: "admin" })} onSignOut={vi.fn()} />);
    await user.click(screen.getByRole("button", { name: /ada/ }));
    for (const label of ["Users", "API tokens", "Audit log"]) {
      expect(screen.getByRole("menuitem", { name: label })).toBeInTheDocument();
    }
  });

  it("closes on Escape and on an outside click", async () => {
    const user = userEvent.setup();
    render(
      <div>
        <UserMenu me={aMe()} onSignOut={vi.fn()} />
        <button type="button">elsewhere</button>
      </div>,
    );
    await user.click(screen.getByRole("button", { name: /ada/ }));
    expect(screen.getByRole("menu")).toBeInTheDocument();
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("menu")).toBeNull();
    await user.click(screen.getByRole("button", { name: /ada/ }));
    await user.click(screen.getByRole("button", { name: "elsewhere" }));
    expect(screen.queryByRole("menu")).toBeNull();
  });
});
