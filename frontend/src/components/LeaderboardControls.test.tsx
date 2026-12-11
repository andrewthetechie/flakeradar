import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { LeaderboardControls } from "./LeaderboardControls";
import { DEFAULT_VIEW, listFilterSlice, type ListFilters, type ViewState } from "../urlState";

// The component's input is the filter slice App already holds (`listFilterSlice`
// of a ViewState), so the fixtures are built the same way and name no field: a
// case says which filter value it cares about, and the table supplies the rest.
const slice = (patch: Partial<ViewState> = {}): ListFilters =>
  listFilterSlice({ ...DEFAULT_VIEW, ...patch });

const PIPELINES = [".github/workflows/ci.yml", ".github/workflows/nightly.yml"];

/** Render the controls over a slice and hand back the patch spy they report to.
 *  `pipelines` is the Jobs bundle data, overridable so a case can render the
 *  pipeline select with nothing to list. */
function renderControls(patch: Partial<ViewState> = {}, pipelines: string[] | null = PIPELINES) {
  const onFilterPatch = vi.fn();
  const result = render(
    <LeaderboardControls
      filters={slice(patch)}
      onFilterPatch={onFilterPatch}
      pipelines={pipelines}
    />,
  );
  // A rerender hands over a fresh slice object, as the app does on every load.
  const rerenderPatch = (next: Partial<ViewState>) =>
    result.rerender(
      <LeaderboardControls
        filters={slice(next)}
        onFilterPatch={onFilterPatch}
        pipelines={pipelines}
      />,
    );
  return { onFilterPatch, rerenderPatch, unmount: result.unmount };
}

const quarantinedBox = () => screen.queryByRole("checkbox", { name: /quarantined only/i });
const brokenBox = () => screen.queryByRole("checkbox", { name: /broken on default branch/i });
const acknowledgedBox = () => screen.queryByRole("checkbox", { name: /acknowledged only/i });
const stableBox = () => screen.queryByRole("checkbox", { name: /show stable/i });
const newFlakyBox = () => screen.queryByRole("checkbox", { name: /new in the last 7 days/i });
const causeSelect = () => screen.queryByRole("combobox", { name: /likely cause/i });
const pipelineSelect = () => screen.queryByRole("combobox", { name: /pipeline/i });
const issueSelect = () => screen.queryByRole("combobox", { name: /issue/i });
const sortSelect = () => screen.queryByRole("combobox", { name: /sort by/i });
const searchBox = () => screen.queryByRole("searchbox");

/** The text of a select's options, in the order it lists them. */
const optionTexts = (select: HTMLElement) =>
  within(select)
    .getAllByRole("option")
    .map((o) => o.textContent);

afterEach(() => {
  vi.useRealTimers();
});

describe("LeaderboardControls view gating", () => {
  it("renders the Tests filters, and no pipeline select even with pipelines to list", () => {
    const { onFilterPatch } = renderControls();
    expect(causeSelect()).toBeInTheDocument();
    expect(quarantinedBox()).toBeInTheDocument();
    expect(brokenBox()).toBeInTheDocument();
    // `pipeline` lists only the jobs view in the table, so the bundle data alone
    // cannot opt its control in on a tests-view slice.
    expect(pipelineSelect()).not.toBeInTheDocument();
    // The controls that do render report through the one seam.
    fireEvent.change(screen.getByRole("combobox", { name: /issue/i }), {
      target: { value: "linked" },
    });
    expect(onFilterPatch).toHaveBeenLastCalledWith({ issue: "linked" });
  });

  it("renders the Jobs filters, no Tests-only control, and the pipeline patch", () => {
    const { onFilterPatch } = renderControls({ view: "jobs" });
    const select = pipelineSelect();
    expect(select).toBeInTheDocument();
    expect(causeSelect()).not.toBeInTheDocument();
    expect(quarantinedBox()).not.toBeInTheDocument();
    expect(brokenBox()).not.toBeInTheDocument();
    fireEvent.change(select!, { target: { value: PIPELINES[0] } });
    expect(onFilterPatch).toHaveBeenLastCalledWith({ pipeline: PIPELINES[0] });
    fireEvent.change(select!, { target: { value: "" } });
    expect(onFilterPatch).toHaveBeenLastCalledWith({ pipeline: null });
  });

  it("renders search, sort, stable, acknowledged, issue and new-flaky in both views", () => {
    for (const view of ["tests", "jobs"] as const) {
      const { unmount } = renderControls({ view });
      for (const control of [
        searchBox(),
        sortSelect(),
        stableBox(),
        acknowledgedBox(),
        issueSelect(),
        newFlakyBox(),
      ]) {
        expect(control).not.toBeNull();
      }
      unmount();
    }
  });
});

describe("LeaderboardControls filter patches", () => {
  it("the quarantined and broken boxes each emit exactly their own patch", () => {
    const first = renderControls();
    fireEvent.click(screen.getByRole("checkbox", { name: /quarantined only/i }));
    expect(first.onFilterPatch).toHaveBeenCalledTimes(1);
    expect(first.onFilterPatch).toHaveBeenLastCalledWith({ quarantined: true });
    first.unmount();

    const second = renderControls();
    fireEvent.click(screen.getByRole("checkbox", { name: /broken on default branch/i }));
    expect(second.onFilterPatch).toHaveBeenCalledTimes(1);
    expect(second.onFilterPatch).toHaveBeenLastCalledWith({ broken: true });
  });

  it("the broken box emits true on a tick and false on an untick", () => {
    // Tests-view only, as `broken` lists only "tests" in the table.
    const { onFilterPatch, rerenderPatch } = renderControls({ broken: false });
    fireEvent.click(brokenBox()!);
    expect(onFilterPatch).toHaveBeenCalledTimes(1);
    expect(onFilterPatch).toHaveBeenLastCalledWith({ broken: true });

    // The ticked slice comes back from `setView`, so the box renders checked and
    // an untick turns the filter off the same way it turned it on.
    rerenderPatch({ broken: true });
    const box = brokenBox()!;
    expect(box).toBeChecked();
    fireEvent.click(box);
    expect(onFilterPatch).toHaveBeenCalledTimes(2);
    expect(onFilterPatch).toHaveBeenLastCalledWith({ broken: false });
  });

  it("the new-flaky box emits the window, and null when unticked", () => {
    const { onFilterPatch, rerenderPatch } = renderControls();
    fireEvent.click(newFlakyBox()!);
    expect(onFilterPatch).toHaveBeenLastCalledWith({ newDays: 7 });
    // Ticked in the slice, so unticking it turns the filter off with null, the
    // value `applyPatch`'s relist rule compares against.
    rerenderPatch({ newDays: 7 });
    const box = screen.getByRole("checkbox", { name: /new in the last 7 days/i });
    expect(box).toBeChecked();
    fireEvent.click(box);
    expect(onFilterPatch).toHaveBeenLastCalledWith({ newDays: null });
  });

  it("the sort select, the stable box and the acknowledged box emit their patches", () => {
    const { onFilterPatch } = renderControls();
    fireEvent.change(screen.getByRole("combobox", { name: /sort by/i }), {
      target: { value: "impact" },
    });
    expect(onFilterPatch).toHaveBeenLastCalledWith({ sort: "impact" });
    fireEvent.click(screen.getByRole("checkbox", { name: /show stable/i }));
    expect(onFilterPatch).toHaveBeenLastCalledWith({ showStable: true });
    fireEvent.click(screen.getByRole("checkbox", { name: /acknowledged only/i }));
    expect(onFilterPatch).toHaveBeenLastCalledWith({ acknowledged: true });
  });

  it("the acknowledged box emits true on a tick and shows the slice's own value", () => {
    const first = renderControls({ acknowledged: false });
    fireEvent.click(acknowledgedBox()!);
    expect(first.onFilterPatch).toHaveBeenCalledTimes(1);
    expect(first.onFilterPatch).toHaveBeenLastCalledWith({ acknowledged: true });
    first.unmount();

    // `ListFilters` requires the field, so a slice that carries the value is the
    // only way it gets here — and the box must show it.
    renderControls({ acknowledged: true });
    expect(acknowledgedBox()).toBeChecked();
  });

  it("the issue select emits each value, with Any as null", () => {
    const { onFilterPatch } = renderControls();
    const select = issueSelect()!;
    fireEvent.change(select, { target: { value: "linked" } });
    expect(onFilterPatch).toHaveBeenLastCalledWith({ issue: "linked" });
    fireEvent.change(select, { target: { value: "none" } });
    expect(onFilterPatch).toHaveBeenLastCalledWith({ issue: "none" });
    // The `Any` option is an empty string, which is not an IssueFilter: the
    // patch must carry null, the value `applyPatch`'s relist rule compares with.
    fireEvent.change(select, { target: { value: "" } });
    expect(onFilterPatch).toHaveBeenLastCalledWith({ issue: null });
    expect(onFilterPatch).not.toHaveBeenCalledWith({ issue: "" });
  });

  it("the cause select emits the category, and Any emits null rather than an empty string", () => {
    const { onFilterPatch } = renderControls();
    const cause = screen.getByRole("combobox", { name: /likely cause/i });
    fireEvent.change(cause, { target: { value: "timing" } });
    expect(onFilterPatch).toHaveBeenLastCalledWith({ cause: "timing" });
    fireEvent.change(cause, { target: { value: "" } });
    expect(onFilterPatch).toHaveBeenLastCalledWith({ cause: null });
    expect(onFilterPatch).not.toHaveBeenCalledWith({ cause: "" });
  });

  it("the search box emits q after 300 ms of quiet, and the cleared term too", async () => {
    vi.useFakeTimers();
    const { onFilterPatch, rerenderPatch } = renderControls();
    const input = screen.getByRole("searchbox") as HTMLInputElement;

    fireEvent.change(input, { target: { value: "log" } });
    expect(input.value).toBe("log");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
    });
    expect(onFilterPatch).not.toHaveBeenCalled();

    // A re-render that hands over a genuinely different slice — a sort change,
    // which defeats the single-entry memo in urlState.ts — must not restart the
    // timer, so the keystroke still lands on its original 300 ms deadline.
    rerenderPatch({ sort: "proven" });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(100);
    });
    expect(onFilterPatch).toHaveBeenCalledTimes(1);
    expect(onFilterPatch).toHaveBeenLastCalledWith({ q: "log" });

    // Once the term is in the slice, clearing the box emits the empty term: it
    // is a real filter value, not an omission.
    rerenderPatch({ q: "log" });
    fireEvent.change(input, { target: { value: "" } });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(onFilterPatch).toHaveBeenLastCalledWith({ q: "" });
  });
});

describe("LeaderboardControls option lists", () => {
  it("the pipeline select lists All plus the Jobs bundle's pipelines", () => {
    const { unmount } = renderControls({ view: "jobs" });
    const select = pipelineSelect();
    expect(select).toBeInTheDocument();
    expect(optionTexts(select!)).toEqual(["All", ...PIPELINES]);
    // The slice has no pipeline, so the select shows the All option.
    expect(select).toHaveValue("");

    // A deep link's pipeline is the slice's value, and All clears it to null.
    unmount();
    const linked = renderControls({ view: "jobs", pipeline: PIPELINES[0] });
    const shown = pipelineSelect();
    expect(shown).toHaveValue(PIPELINES[0]);
    fireEvent.change(shown!, { target: { value: "" } });
    expect(linked.onFilterPatch).toHaveBeenLastCalledWith({ pipeline: null });
    expect(linked.onFilterPatch).not.toHaveBeenCalledWith({ pipeline: "" });
  });

  it("the pipeline select lists only All when the Jobs bundle has no pipelines", () => {
    // App passes `jobSummary?.pipelines ?? []`, so the bundle data is empty
    // before the summary loads; the control still renders, because gating reads
    // the table's `views` and not the data.
    for (const empty of [null, [] as string[]]) {
      const { unmount } = renderControls({ view: "jobs" }, empty);
      const select = pipelineSelect();
      expect(select).toBeInTheDocument();
      expect(optionTexts(select!)).toEqual(["All"]);
      unmount();
    }
    // Omitting the optional prop entirely is the same empty list.
    render(<LeaderboardControls filters={slice({ view: "jobs" })} onFilterPatch={vi.fn()} />);
    expect(optionTexts(pipelineSelect()!)).toEqual(["All"]);
  });

  it("the sort select lists the sort keys in the table's order", () => {
    const { unmount } = renderControls();
    expect(optionTexts(sortSelect()!)).toEqual([
      "Flakiness score",
      "Last seen",
      "Proven flakes",
      "Impact",
    ]);
    unmount();
  });
});
