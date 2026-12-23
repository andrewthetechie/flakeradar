import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { ReactElement } from "react";
import ciRunView from "./CiRunView.tsx?raw";
import jobLeaderboard from "./JobLeaderboard.tsx?raw";
import leaderboard from "./Leaderboard.tsx?raw";
import resultCells from "./resultCells.tsx?raw";
import { anIssue } from "../test/fixtures";
import {
  FlakinessCell,
  ImpactCell,
  IssuePill,
  ProvenCell,
  QuarantinedPill,
  StatusIssueCell,
  formatLostDuration,
} from "./resultCells";

const bar = (container: HTMLElement) => container.querySelector(".h-full");
/** Cells that render their own <td> need a table around them to stay valid DOM. */
const inRow = (cell: ReactElement) => (
  <table>
    <tbody>
      <tr>{cell}</tr>
    </tbody>
  </table>
);

describe("FlakinessCell", () => {
  it("keeps a tiny positive score visible with the 4% bar floor", () => {
    const { container } = render(<FlakinessCell score={0.01} tier="suspect" />);
    expect(bar(container)).toHaveStyle("width: 4%");
  });

  it("renders no bar for a score of zero", () => {
    const { container } = render(<FlakinessCell score={0} tier="stable" />);
    expect(bar(container)).toHaveStyle("width: 0%");
  });

  it("shows the formatted score and the tier label", () => {
    render(<FlakinessCell score={0.6} tier="flaky" />);
    expect(screen.getByText("0.60")).toBeInTheDocument();
    const tier = screen.getByText("flaky");
    expect(tier.className).toContain("text-signal");
  });

  it("shows the likely-cause badge only when a category is given", () => {
    const { rerender } = render(<FlakinessCell score={0.6} tier="flaky" />);
    expect(screen.queryByText(/likely:/)).toBeNull();
    rerender(<FlakinessCell score={0.6} tier="flaky" category="timing" />);
    expect(screen.getByText("likely: timing")).toBeInTheDocument();
  });

  it("shows the trend mark only when a trend is given", () => {
    const { rerender } = render(<FlakinessCell score={0.6} tier="flaky" />);
    expect(screen.queryByLabelText(/^Worsening/)).toBeNull();
    rerender(<FlakinessCell score={0.6} tier="flaky" trend="worsening" />);
    expect(screen.getByLabelText(/^Worsening/)).toBeInTheDocument();
  });
});

describe("ProvenCell", () => {
  it("shows the proven count and its title", () => {
    render(inRow(<ProvenCell count={2} />));
    const proven = screen.getByText(/2× proven/);
    expect(proven).toHaveTextContent("⚠ 2× proven");
    expect(proven).toHaveAttribute("title", "Failed and passed on the same commit");
  });

  it("shows a dash when nothing is proven", () => {
    render(inRow(<ProvenCell count={0} />));
    expect(screen.getByText("—")).toBeInTheDocument();
    expect(screen.queryByText(/proven/)).toBeNull();
  });
});

describe("formatLostDuration", () => {
  it("writes seconds under a minute, minutes under an hour, and hours to one decimal", () => {
    expect(formatLostDuration(0)).toBe("0s");
    expect(formatLostDuration(4)).toBe("4s");
    expect(formatLostDuration(90)).toBe("2m");
    expect(formatLostDuration(5400)).toBe("1.5h");
  });
});

describe("ImpactCell", () => {
  it("shows the impacted runs, the time lost under it, and the window in the title", () => {
    render(inRow(<ImpactCell runs={3} branches={1} seconds={90} />));
    const runs = screen.getByText("3 runs");
    expect(runs).toHaveAttribute(
      "title",
      "CI runs with a failure in the last 30 days, on 1 non-default branch",
    );
    expect(screen.getByText("2m lost")).toBeInTheDocument();
    expect(runs.closest("td")).toHaveClass("col-impact");
  });

  it("reads 1 run and 1 non-default branch for a count of one", () => {
    render(inRow(<ImpactCell runs={1} branches={1} seconds={90} />));
    const runs = screen.getByText("1 run");
    expect(runs).toHaveAttribute(
      "title",
      "CI runs with a failure in the last 30 days, on 1 non-default branch",
    );
    expect(runs.closest("td")).toHaveClass("col-impact");
  });

  it("keeps the plural for other run counts, including zero branches", () => {
    render(inRow(<ImpactCell runs={3} branches={0} seconds={90} />));
    expect(screen.getByText("3 runs")).toHaveAttribute(
      "title",
      "CI runs with a failure in the last 30 days, on 0 non-default branches",
    );
  });

  it("keeps the plural for both counts above one", () => {
    render(inRow(<ImpactCell runs={2} branches={2} seconds={90} />));
    expect(screen.getByText("2 runs")).toHaveAttribute(
      "title",
      "CI runs with a failure in the last 30 days, on 2 non-default branches",
    );
  });

  it("hides the impact cell with the phone rule, not a Tailwind breakpoint", () => {
    // Tailwind 4's max-sm:hidden is `width < 40rem`, so it leaves the column visible at
    // a 640px viewport, where the stylesheet's phone rule already hides Proof. The
    // column hides with the same `col-*` hook as Proof, status and actions instead.
    render(inRow(<ImpactCell runs={3} branches={1} seconds={90} />));
    const cls = screen.getByText("3 runs").closest("td")?.className ?? "";
    expect(cls).toContain("col-impact");
    expect(cls).not.toContain("max-sm:hidden");
  });

  it("shows a dash when nothing was impacted", () => {
    render(inRow(<ImpactCell runs={0} branches={5} seconds={0} />));
    expect(screen.getByText("—")).toBeInTheDocument();
    expect(screen.queryByText(/runs/)).toBeNull();
  });
});

describe("QuarantinedPill", () => {
  it("labels the quarantined pill", () => {
    render(<QuarantinedPill />);
    expect(screen.getByText("⏻ quarantined")).toHaveAttribute(
      "title",
      "Quarantined — runner may skip",
    );
  });
});

describe("IssuePill", () => {
  it("links the issue at its Tracker's URL with the shared title", () => {
    render(
      <IssuePill issue={anIssue({ key: "42", url: "https://github.com/acme/app/issues/42" })} />,
    );
    const link = screen.getByRole("link", { name: "#42" });
    expect(link).toHaveAttribute("href", "https://github.com/acme/app/issues/42");
    expect(link).toHaveAttribute("title", "Issue link on GitHub");
    expect(link.className).toBe("rounded-full border border-line px-2 text-link hover:underline");
  });

  it("shows a non-GitHub key without a leading hash", () => {
    render(<IssuePill issue={anIssue({ tracker_kind: "gitlab", key: "42" })} />);
    expect(screen.getByRole("link", { name: "42" })).toBeInTheDocument();
  });

  it("keeps the host's extra pill classes", () => {
    render(<IssuePill issue={anIssue({ url: "" })} className="text-xs" />);
    expect(screen.getByText("#12").className).toBe(
      "rounded-full border border-line px-2 text-xs text-link hover:underline",
    );
  });

  it("labels an issue that was declined", () => {
    render(<IssuePill issue={anIssue({ key: "42", state: "declined" })} />);
    expect(screen.getByRole("link", { name: "#42 (declined)" })).toBeInTheDocument();
  });

  it("renders nothing when no issue is linked", () => {
    const { container } = render(<IssuePill issue={null} />);
    expect(container).toBeEmptyDOMElement();
  });
});

describe("StatusIssueCell", () => {
  it("renders the status and the linked pill", () => {
    render(
      inRow(
        <StatusIssueCell
          status="failed"
          issue={anIssue({ key: "7", url: "https://github.com/acme/app/issues/7" })}
        />,
      ),
    );
    expect(screen.getByText("failed")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "#7" })).toHaveAttribute(
      "title",
      "Issue link on GitHub",
    );
  });

  it("labels a linked issue that was moved", () => {
    render(
      inRow(
        <StatusIssueCell status="failed" issue={anIssue({ key: "7", url: "", state: "moved" })} />,
      ),
    );
    // No URL, no link role: the moved label stays text in an anchor.
    const anchor = screen.getByText("#7 (moved)");
    expect(anchor.tagName).toBe("A");
    expect(anchor).not.toHaveAttribute("href");
  });
});

// Issue #112 criteria 1 and 2: the cells above are the only copy. The validation
// pipeline cannot run the issue's `rg` commands, so this reads the host sources and
// fails if anyone hand-copies a cell again.
describe("no hand copies remain", () => {
  const hosts = { leaderboard, jobLeaderboard, ciRunView };
  const shared = [
    "> 0 ? 4 : 0",
    "Failed and passed on the same commit",
    "Issue link on ",
    "⏻ quarantined",
  ];

  it("keeps every shared string in the cell module", () => {
    for (const s of shared) {
      expect(resultCells).toContain(s);
    }
  });

  it("leaves no copy in any host component", () => {
    for (const [name, source] of Object.entries(hosts)) {
      for (const s of shared) {
        expect(source, `${name} still contains ${s}`).not.toContain(s);
      }
    }
  });
});
