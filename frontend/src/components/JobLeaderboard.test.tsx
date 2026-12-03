import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { aJob } from "../test/fixtures";
import { JobLeaderboard } from "./JobLeaderboard";

describe("JobLeaderboard", () => {
  it("renders jobs with pipeline, score, tier, proof and status", () => {
    render(
      <JobLeaderboard
        jobs={[
          aJob({
            id: 1,
            repo: "acme/app",
            provider: "github",
            pipeline: ".github/workflows/ci.yml",
            name: "test (ubuntu, 3.12)",
            flakiness_score: 0.6,
            tier: "flaky",
            confirmed_flake_count: 2,
            last_status: "failed",
            last_seen_at: "2026-09-25T00:00:00Z",
          }),
        ]}
        repo="acme/app"
        showStable={false}
        selectedId={null}
        onSelect={vi.fn()}
      />,
    );
    expect(screen.getByText(".github/workflows/ci.yml")).toBeInTheDocument();
    expect(screen.getByText("test (ubuntu, 3.12)")).toBeInTheDocument();
    expect(screen.getByText("flaky")).toBeInTheDocument();
    expect(screen.getByText(/2× proven/)).toBeInTheDocument();
    expect(screen.getByText("failed")).toBeInTheDocument();
  });

  it("shows the impact column with runs and CI time lost", () => {
    render(
      <JobLeaderboard
        jobs={[
          aJob({
            id: 1,
            repo: "acme/app",
            provider: "github",
            pipeline: ".github/workflows/ci.yml",
            name: "test (ubuntu, 3.12)",
            flakiness_score: 0.6,
            tier: "flaky",
            confirmed_flake_count: 2,
            last_status: "failed",
            last_seen_at: "2026-09-25T00:00:00Z",
            impacted_runs: 2,
            time_lost_seconds: 5400,
          }),
        ]}
        repo="acme/app"
        showStable={false}
        selectedId={null}
        onSelect={vi.fn()}
      />,
    );
    expect(screen.getByText("Impact")).toHaveClass("col-impact");
    expect(screen.getByText("2 runs")).toBeInTheDocument();
    expect(screen.getByText("1.5h lost")).toBeInTheDocument();
  });

  it("shows a dash in the impact column when no run was impacted", () => {
    render(
      <JobLeaderboard
        jobs={[
          aJob({
            id: 1,
            repo: "acme/app",
            provider: "github",
            pipeline: ".github/workflows/ci.yml",
            name: "test (ubuntu, 3.12)",
            flakiness_score: 0.6,
            tier: "flaky",
            confirmed_flake_count: 2,
            last_status: "failed",
            last_seen_at: "2026-09-25T00:00:00Z",
            impacted_runs: 0,
          }),
        ]}
        repo="acme/app"
        showStable={false}
        selectedId={null}
        onSelect={vi.fn()}
      />,
    );
    expect(screen.getByText("—")).toBeInTheDocument();
    expect(screen.queryByText(/runs/)).toBeNull();
  });

  it("shows the acknowledged pill only while the acknowledgement is live", () => {
    const { unmount } = render(
      <JobLeaderboard
        jobs={[
          aJob({
            id: 1,
            repo: "acme/app",
            provider: "github",
            pipeline: ".github/workflows/ci.yml",
            name: "test (ubuntu, 3.12)",
            flakiness_score: 0.6,
            tier: "flaky",
            confirmed_flake_count: 2,
            last_status: "failed",
            last_seen_at: "2026-09-25T00:00:00Z",
            acknowledged_until: "2999-01-01T00:00:00Z",
          }),
        ]}
        repo="acme/app"
        showStable={false}
        selectedId={null}
        onSelect={vi.fn()}
      />,
    );
    const pill = screen.getByText("✓ acknowledged");
    expect(pill).toBeInTheDocument();
    expect(pill).toHaveAttribute("title", "Acknowledged until 2999-01-01T00:00:00Z");
    unmount();

    for (const acknowledged_until of ["2000-01-01T00:00:00Z", null]) {
      render(
        <JobLeaderboard
          jobs={[
            aJob({
              id: 1,
              repo: "acme/app",
              provider: "github",
              pipeline: ".github/workflows/ci.yml",
              name: "test (ubuntu, 3.12)",
              flakiness_score: 0.6,
              tier: "flaky",
              confirmed_flake_count: 2,
              last_status: "failed",
              last_seen_at: "2026-09-25T00:00:00Z",
              acknowledged_until,
            }),
          ]}
          repo="acme/app"
          showStable={false}
          selectedId={null}
          onSelect={vi.fn()}
        />,
      );
      expect(screen.queryByText("✓ acknowledged")).toBeNull();
      unmount();
    }
  });

  it("shows the repo when no repo is selected", () => {
    render(
      <JobLeaderboard
        jobs={[
          aJob({
            id: 1,
            repo: "acme/app",
            provider: "github",
            pipeline: ".github/workflows/ci.yml",
            name: "test (ubuntu, 3.12)",
            flakiness_score: 0.6,
            tier: "flaky",
            confirmed_flake_count: 2,
            last_status: "failed",
            last_seen_at: "2026-09-25T00:00:00Z",
          }),
        ]}
        repo={null}
        showStable={false}
        selectedId={null}
        onSelect={vi.fn()}
      />,
    );
    expect(screen.getByText("acme/app · .github/workflows/ci.yml")).toBeInTheDocument();
  });

  it("selects a job on click", () => {
    const onSelect = vi.fn();
    render(
      <JobLeaderboard
        jobs={[
          aJob({
            id: 1,
            repo: "acme/app",
            provider: "github",
            pipeline: ".github/workflows/ci.yml",
            name: "test (ubuntu, 3.12)",
            flakiness_score: 0.6,
            tier: "flaky",
            confirmed_flake_count: 2,
            last_status: "failed",
            last_seen_at: "2026-09-25T00:00:00Z",
          }),
        ]}
        repo="acme/app"
        showStable={false}
        selectedId={null}
        onSelect={onSelect}
      />,
    );
    screen.getByText("test (ubuntu, 3.12)").click();
    expect(onSelect).toHaveBeenCalledWith(1);
  });

  it("shows the empty state when there are no jobs", () => {
    render(
      <JobLeaderboard
        jobs={[]}
        repo="acme/app"
        showStable={false}
        selectedId={null}
        onSelect={vi.fn()}
      />,
    );
    expect(screen.getByText(/No flaky or suspect jobs in this view/)).toBeInTheDocument();
  });

  it("says no jobs match when a search returns nothing", () => {
    render(
      <JobLeaderboard
        jobs={[]}
        repo="acme/app"
        showStable={false}
        search="nope"
        selectedId={null}
        onSelect={vi.fn()}
      />,
    );
    expect(screen.getByText("No jobs match.")).toBeInTheDocument();
    expect(screen.queryByText(/Tick “Show stable jobs”/)).toBeNull();
  });

  it("tells you to copy the reporter workflow when there is no data at all", () => {
    render(
      <JobLeaderboard jobs={[]} repo="acme/app" showStable selectedId={null} onSelect={vi.fn()} />,
    );
    // The sentence is split around the <code> workflow path, so match a fragment.
    expect(screen.getByText(/No job data yet/)).toBeInTheDocument();
  });

  it("says no jobs match when a filter empties the list", () => {
    render(
      <JobLeaderboard
        jobs={[]}
        repo="acme/app"
        showStable
        narrowed
        selectedId={null}
        onSelect={vi.fn()}
      />,
    );
    expect(screen.getByText("No jobs match.")).toBeInTheDocument();
    expect(screen.queryByText(/No job data yet/)).toBeNull();
    expect(screen.queryByText(/Tick “Show stable jobs”/)).toBeNull();
  });

  it("marks the selected row", () => {
    const { unmount } = render(
      <JobLeaderboard
        jobs={[
          aJob({
            id: 1,
            repo: "acme/app",
            provider: "github",
            pipeline: ".github/workflows/ci.yml",
            name: "test (ubuntu, 3.12)",
            flakiness_score: 0.6,
            tier: "flaky",
            confirmed_flake_count: 2,
            last_status: "failed",
            last_seen_at: "2026-09-25T00:00:00Z",
          }),
        ]}
        repo="acme/app"
        showStable={false}
        selectedId={
          aJob({
            id: 1,
            repo: "acme/app",
            provider: "github",
            pipeline: ".github/workflows/ci.yml",
            name: "test (ubuntu, 3.12)",
            flakiness_score: 0.6,
            tier: "flaky",
            confirmed_flake_count: 2,
            last_status: "failed",
            last_seen_at: "2026-09-25T00:00:00Z",
          }).id
        }
        onSelect={vi.fn()}
      />,
    );
    // The selected-row class is the only signal that a row is selected.
    expect(screen.getByText("test (ubuntu, 3.12)").closest("tr")).toHaveClass("bg-surface-2");
    unmount();
    render(
      <JobLeaderboard
        jobs={[
          aJob({
            id: 1,
            repo: "acme/app",
            provider: "github",
            pipeline: ".github/workflows/ci.yml",
            name: "test (ubuntu, 3.12)",
            flakiness_score: 0.6,
            tier: "flaky",
            confirmed_flake_count: 2,
            last_status: "failed",
            last_seen_at: "2026-09-25T00:00:00Z",
          }),
        ]}
        repo="acme/app"
        showStable={false}
        selectedId={null}
        onSelect={vi.fn()}
      />,
    );
    expect(screen.getByText("test (ubuntu, 3.12)").closest("tr")).not.toHaveClass("bg-surface-2");
  });

  it("badges a summary job", () => {
    render(
      <JobLeaderboard
        jobs={[
          aJob({
            id: 1,
            repo: "acme/app",
            provider: "github",
            pipeline: ".github/workflows/ci.yml",
            name: "test (ubuntu, 3.12)",
            flakiness_score: 0.6,
            tier: "flaky",
            confirmed_flake_count: 2,
            last_status: "failed",
            last_seen_at: "2026-09-25T00:00:00Z",
            summary: true,
          }),
        ]}
        repo="acme/app"
        showStable={false}
        selectedId={null}
        onSelect={vi.fn()}
      />,
    );
    expect(screen.getByText("summary")).toBeInTheDocument();
  });

  it("renders a job that has never flipped", () => {
    render(
      <JobLeaderboard
        jobs={[
          aJob({
            id: 1,
            repo: "acme/app",
            provider: "github",
            pipeline: ".github/workflows/ci.yml",
            name: "test (ubuntu, 3.12)",
            flakiness_score: 0,
            tier: "flaky",
            confirmed_flake_count: 2,
            last_status: "failed",
            last_seen_at: "2026-09-25T00:00:00Z",
          }),
        ]}
        repo="acme/app"
        showStable={false}
        selectedId={null}
        onSelect={vi.fn()}
      />,
    );
    expect(screen.getByText("0.00")).toBeInTheDocument();
  });

  it("keeps the issue link from selecting the job", () => {
    const onSelect = vi.fn();
    render(
      <JobLeaderboard
        jobs={[
          aJob({
            id: 1,
            repo: "acme/app",
            provider: "github",
            pipeline: ".github/workflows/ci.yml",
            name: "test (ubuntu, 3.12)",
            flakiness_score: 0.6,
            tier: "flaky",
            confirmed_flake_count: 2,
            last_status: "failed",
            last_seen_at: "2026-09-25T00:00:00Z",
            github_issue_number: 4,
            github_issue_url: "https://github.com/acme/app/issues/4",
          }),
        ]}
        repo="acme/app"
        showStable={false}
        selectedId={null}
        onSelect={onSelect}
      />,
    );
    fireEvent.click(screen.getByRole("link", { name: "#4" }));
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("labels the issue pill when the linked issue was closed as not planned", () => {
    render(
      <JobLeaderboard
        jobs={[
          aJob({
            id: 1,
            repo: "acme/app",
            provider: "github",
            pipeline: ".github/workflows/ci.yml",
            name: "test (ubuntu, 3.12)",
            flakiness_score: 0.6,
            tier: "flaky",
            confirmed_flake_count: 2,
            last_status: "failed",
            last_seen_at: "2026-09-25T00:00:00Z",
            github_issue_number: 4,
            github_issue_url: "https://github.com/acme/app/issues/4",
            github_issue_closed: true,
          }),
        ]}
        repo="acme/app"
        showStable={false}
        selectedId={null}
        onSelect={vi.fn()}
      />,
    );
    expect(screen.getByRole("link", { name: "#4 (closed as not planned)" })).toBeInTheDocument();
  });
});
