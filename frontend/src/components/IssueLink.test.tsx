import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { anIssue } from "../test/fixtures";
import { IssueLink } from "./IssueLink";

describe("IssueLink", () => {
  it("renders nothing when no issue is linked", () => {
    const { container } = render(
      <IssueLink issue={null}>
        <span>12</span>
      </IssueLink>,
    );
    expect(container).toBeEmptyDOMElement();
  });

  it("links to the issue at its Tracker's own URL", () => {
    render(<IssueLink issue={anIssue()}>12</IssueLink>);
    const link = screen.getByRole("link", { name: "12" });
    expect(link).toHaveAttribute("href", "https://github.com/acme/app/issues/12");
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noreferrer");
  });

  it("labels a declined link in text", () => {
    render(<IssueLink issue={anIssue({ key: "123", state: "declined" })}>123</IssueLink>);
    const link = screen.getByRole("link", { name: "123 (declined)" });
    expect(link).toHaveTextContent("declined");
  });

  it("labels a moved link in text", () => {
    render(
      <IssueLink issue={anIssue({ key: "9", tracker: "Triage", state: "moved" })}>9</IssueLink>,
    );
    const link = screen.getByRole("link", { name: "9 (moved)" });
    expect(link).toHaveTextContent("moved");
  });

  it("labels an open link with no state text", () => {
    render(<IssueLink issue={anIssue({ state: "open" })}>12</IssueLink>);
    expect(screen.getByRole("link", { name: "12" })).not.toHaveTextContent("open");
  });

  it("renders an anchor without href when the Tracker serves no URL", () => {
    render(<IssueLink issue={anIssue({ url: "" })}>3</IssueLink>);
    const anchor = screen.getByText("3");
    expect(anchor.tagName).toBe("A");
    expect(anchor).not.toHaveAttribute("href");
  });

  it("renders a non-http link target as text without a link", () => {
    for (const unsafe of ["javascript:alert(1)", "data:text/html,<script>x</script>"]) {
      const { unmount } = render(<IssueLink issue={anIssue({ url: unsafe })}>3</IssueLink>);
      expect(screen.queryByRole("link", { name: "3" })).toBeNull();
      expect(screen.getByText("3")).not.toHaveAttribute("href");
      unmount();
    }
  });
});
