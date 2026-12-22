// The three small shared pieces of the auth area.
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { ConfirmDialog } from "./ConfirmDialog";
import { ScopeEditor } from "./ScopeEditor";
import { SecretOnce } from "./SecretOnce";
import { AccessPill, AdminError, StatusBadge } from "./admin/pieces";
import { scopeSentence } from "./admin/scopeSentence";

describe("ScopeEditor", () => {
  it("hides the editor while all repos is on", () => {
    render(<ScopeEditor scope={[]} onChange={vi.fn()} allRepos onAllReposChange={vi.fn()} />);
    expect(screen.getByLabelText(/All repos/)).toBeChecked();
    expect(screen.queryByPlaceholderText(/may not exist yet/)).toBeNull();
  });

  it("adds a name by button and by Enter, and refuses duplicates", async () => {
    const user = userEvent.setup();
    const onChange = vi.fn();
    const { rerender } = render(
      <ScopeEditor
        scope={["acme/app"]}
        onChange={onChange}
        allRepos={false}
        onAllReposChange={vi.fn()}
      />,
    );
    const input = () => screen.getByLabelText("Repo name to add to the scope");
    await user.type(input(), "acme/web{Enter}");
    expect(onChange).toHaveBeenLastCalledWith(["acme/app", "acme/web"]);
    // The parent state is controlled from outside; rerender with the accepted
    // list, then try the same name again.
    rerender(
      <ScopeEditor
        scope={["acme/app", "acme/web"]}
        onChange={onChange}
        allRepos={false}
        onAllReposChange={vi.fn()}
      />,
    );
    await user.type(input(), "acme/app");
    expect(screen.getByText("Already in the scope.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Add" })).toBeDisabled();
    // Removing a chip is one click.
    await user.click(screen.getByRole("button", { name: "Remove acme/app" }));
    expect(onChange).toHaveBeenLastCalledWith(["acme/web"]);
  });

  it("turning all repos off shows the editor with the existing names", () => {
    render(
      <ScopeEditor
        scope={["acme/app"]}
        onChange={vi.fn()}
        allRepos={false}
        onAllReposChange={vi.fn()}
      />,
    );
    expect(screen.getByText("acme/app")).toBeInTheDocument();
  });
});

describe("SecretOnce", () => {
  it("shows the lines once, with copy and download, until dismissed", async () => {
    const user = userEvent.setup();
    const onDismiss = vi.fn();
    render(
      <SecretOnce
        title="Recovery codes"
        lines={["aaaa-bbbb", "cccc-dddd"]}
        filename="codes.txt"
        onDismiss={onDismiss}
      />,
    );
    expect(
      screen.getByText("Shown once. Store it now — it cannot be displayed again."),
    ).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Download" })).toHaveAttribute("download", "codes.txt");
    const copy = screen.getByRole("button", { name: "Copy to clipboard" });
    const writeText = vi.fn(async () => {});
    Object.defineProperty(window.navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });
    await user.click(copy);
    await vi.waitFor(() => expect(writeText).toHaveBeenCalledWith("aaaa-bbbb\ncccc-dddd"));
    await user.click(screen.getByRole("button", { name: "Done" }));
    expect(onDismiss).toHaveBeenCalledOnce();
  });

  it("renders without a download when no filename is given", () => {
    render(<SecretOnce title="Secret" lines={["flkr_x"]} onDismiss={vi.fn()} />);
    expect(screen.queryByRole("link", { name: "Download" })).toBeNull();
  });

  it("downloads through a revoked Blob URL and never a data: URL with the secret", async () => {
    const originalCreate = URL.createObjectURL;
    const originalRevoke = URL.revokeObjectURL;
    const create = vi.fn((blob: Blob) => {
      expect(blob).toBeInstanceOf(Blob);
      return "blob:http://localhost/recovery-codes";
    });
    const revoke = vi.fn();
    URL.createObjectURL = create;
    URL.revokeObjectURL = revoke;
    try {
      const { unmount } = render(
        <SecretOnce
          title="Recovery codes"
          lines={["aaaa-bbbb", "cccc-dddd"]}
          filename="codes.txt"
          onDismiss={vi.fn()}
        />,
      );
      const link = screen.getByRole("link", { name: "Download" });
      expect(link).toHaveAttribute("href", "blob:http://localhost/recovery-codes");
      expect(link.getAttribute("href")).not.toMatch(/^data:/);
      expect(create).toHaveBeenCalledWith(expect.any(Blob));
      const blob = create.mock.calls[0][0];
      expect(await blob.text()).toBe("aaaa-bbbb\ncccc-dddd");
      expect(revoke).not.toHaveBeenCalled();
      unmount();
      expect(revoke).toHaveBeenCalledWith("blob:http://localhost/recovery-codes");
    } finally {
      URL.createObjectURL = originalCreate;
      URL.revokeObjectURL = originalRevoke;
    }
  });
});

describe("ConfirmDialog", () => {
  it("gates the confirm button on the typed text", async () => {
    const user = userEvent.setup();
    const onConfirm = vi.fn();
    render(
      <ConfirmDialog
        label="Delete repo acme/app"
        body="Gone for good."
        typeToConfirm="acme/app"
        onClose={vi.fn()}
        onConfirm={onConfirm}
      />,
    );
    const button = screen.getByRole("button", { name: "Confirm" });
    expect(button).toBeDisabled();
    await user.type(screen.getByLabelText("Type acme/app to confirm"), "acme/other");
    expect(button).toBeDisabled();
    await user.clear(screen.getByLabelText("Type acme/app to confirm"));
    await user.type(screen.getByLabelText("Type acme/app to confirm"), "acme/app");
    expect(button).toBeEnabled();
    await user.click(button);
    expect(onConfirm).toHaveBeenCalledOnce();
  });

  it("shows an error in place and focuses the typed input first", async () => {
    render(
      <ConfirmDialog
        label="Disable user"
        body="They can no longer sign in."
        confirmText="Disable"
        error="cannot disable the last active admin"
        typeToConfirm="bob"
        onClose={vi.fn()}
        onConfirm={vi.fn()}
      />,
    );
    expect(screen.getByRole("alert")).toHaveTextContent("cannot disable the last active admin");
    expect(screen.getByLabelText("Type bob to confirm")).toHaveFocus();
  });

  it("calls close on cancel", async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    render(
      <ConfirmDialog
        label="Revoke"
        body="At once."
        confirmText="Revoke token"
        onClose={onClose}
        onConfirm={vi.fn()}
      />,
    );
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(onClose).toHaveBeenCalledOnce();
  });

  it("shows the busy label and disables the buttons while working", () => {
    render(
      <ConfirmDialog
        label="Revoke"
        body="At once."
        confirmText="Revoke token"
        busy
        onClose={vi.fn()}
        onConfirm={vi.fn()}
      />,
    );
    expect(screen.getByRole("button", { name: "Working…" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Cancel" })).toBeDisabled();
  });
});

describe("admin pieces", () => {
  it("scopeSentence, pills, badges and the error line", () => {
    const { container } = render(
      <div>
        {scopeSentence(true, [])}
        {scopeSentence(false, [])}
        {scopeSentence(false, ["a/b", "c/d"])}
        <AccessPill level="admin" />
        <StatusBadge status="expiring" />
        <StatusBadge status="expired" />
        <StatusBadge status="revoked" />
        <StatusBadge status="active" />
        <AdminError message={null} />
        <AdminError message="refused" />
      </div>,
    );
    expect(container.textContent).toContain("All repos");
    expect(container.textContent).toContain("none");
    expect(container.textContent).toContain("a/b, c/d");
    expect(screen.getByText("admin")).toBeInTheDocument();
    expect(screen.getByText("expiring").className).toContain("text-signal");
    expect(screen.getByText("expired").className).toContain("text-critical");
    expect(screen.getByText("revoked").className).toContain("line-through");
    expect(screen.getByText("refused")).toBeInTheDocument();
  });
});
