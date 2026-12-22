import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { IssueLink } from "./IssueLink";

describe("IssueLink", () => {
  it("renders nothing when no issue is filed", () => {
    const { container } = render(
      <IssueLink number={null} url={null}>
        #0
      </IssueLink>,
    );
    expect(container).toBeEmptyDOMElement();
  });

  it("links to the filed issue", () => {
    render(
      <IssueLink number={42} url="https://github.com/acme/app/issues/42">
        #42
      </IssueLink>,
    );
    const link = screen.getByRole("link", { name: "#42" });
    expect(link).toHaveAttribute("href", "https://github.com/acme/app/issues/42");
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noreferrer");
  });

  it("says so when the issue was closed as not planned", () => {
    render(
      <IssueLink number={123} url="https://github.com/acme/app/issues/123" closed>
        #123
      </IssueLink>,
    );
    const link = screen.getByRole("link", { name: "#123 (closed as not planned)" });
    expect(link).toHaveAttribute("href", "https://github.com/acme/app/issues/123");
  });

  it("renders an anchor without href when no url is known", () => {
    render(
      <IssueLink number={3} url={null}>
        #3
      </IssueLink>,
    );
    const anchor = screen.getByText("#3");
    expect(anchor.tagName).toBe("A");
    expect(anchor).not.toHaveAttribute("href");
  });

  it("renders a non-http link target as text without a link", () => {
    for (const unsafe of ["javascript:alert(1)", "data:text/html,<script>x</script>"]) {
      const { unmount } = render(
        <IssueLink number={3} url={unsafe}>
          #3
        </IssueLink>,
      );
      expect(screen.queryByRole("link", { name: "#3" })).toBeNull();
      expect(screen.getByText("#3")).not.toHaveAttribute("href");
      unmount();
    }
  });
});
