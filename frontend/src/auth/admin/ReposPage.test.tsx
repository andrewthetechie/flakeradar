// /admin/repos: the list and the typed deletions moved here from the tokens
// page (review finding 7).
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ReposPage } from "./ReposPage";
import { jsonResponse } from "../../test/authStub";

afterEach(() => vi.unstubAllGlobals());

describe("ReposPage", () => {
  it("lists repos and projects, and deletes them only after typing the name", async () => {
    const user = userEvent.setup();
    const deletes: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((url: string, init?: RequestInit) => {
        if (init?.method === "DELETE") {
          deletes.push(url);
          return Promise.resolve(jsonResponse(200, { repo: "acme/app", deleted: {} }));
        }
        if (url.startsWith("/api/repos")) {
          return Promise.resolve(
            jsonResponse(200, [
              {
                name: "acme/app",
                projects: [
                  { name: "web", root: "web" },
                  { name: "api", root: "api" },
                ],
              },
              { name: "demo/shop", projects: [{ name: "default", root: "." }] },
            ]),
          );
        }
        return Promise.resolve(jsonResponse(200, { items: [], total: 0 }));
      }),
    );
    render(<ReposPage />);
    await screen.findByText("acme/app");
    expect(screen.getByText("demo/shop")).toBeInTheDocument();

    // Project delete: type owner/name/project.
    await user.click(screen.getAllByRole("button", { name: "Delete project" })[0]!);
    let dialog = screen.getByRole("dialog", { name: "Delete project acme/app / web" });
    const confirm = within(dialog).getByRole("button", { name: "Delete" });
    expect(confirm).toBeDisabled();
    await user.type(within(dialog).getByLabelText("Type acme/app/web to confirm"), "acme/app/web");
    await user.click(confirm);
    await vi.waitFor(() => expect(deletes).toEqual(["/api/repos/acme/app/projects/web"]));

    // Repo delete: type owner/name.
    const shopRow = screen
      .getAllByRole("listitem")
      .find((li) => li.textContent?.startsWith("demo/shop"));
    await user.click(shopRow!.querySelector("button")!);
    dialog = screen.getByRole("dialog", { name: "Delete repo demo/shop" });
    expect(dialog).toHaveTextContent("This cannot be undone");
    await user.type(within(dialog).getByLabelText("Type demo/shop to confirm"), "demo/shop");
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    await vi.waitFor(() =>
      expect(deletes).toEqual(["/api/repos/acme/app/projects/web", "/api/repos/demo/shop"]),
    );
  });
});
