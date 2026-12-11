#!/usr/bin/env node
/**
 * Coverage gate for both cargo-llvm-cov and istanbul/v8 JSON summaries.
 *
 * Detects the summary format — llvm-cov's `data[0].totals` (the Rust suite) or
 * istanbul/v8's `total` (the frontend's v8 coverage) — and checks it against a
 * floor file when one is passed and, when a baseline summary is given, against
 * that baseline too, then prints a Markdown report. CI appends the report to
 * the job summary.
 *
 *   node scripts/coverage-gate.mjs <summary.json> [--baseline <baseline.json> | --baseline-artifact <name>] [floor.json]
 *
 * `--baseline <path>` reads a local baseline summary. `--baseline-artifact
 * <name>` asks `gh` for the newest unexpired `<name>` artifact on `BASE_REF`
 * and compares against its `coverage-summary.json`. When the branch has no
 * baseline, only the floors apply and the gate passes with a notice; a failed
 * fetch exits 2.
 *
 * Floors come only from `[floor.json]` (the Rust job passes
 * `coverage-floor.json` explicitly; the frontend relies on its vite.config.ts
 * thresholds). A floor naming a metric the detected format does not measure is
 * rejected.
 *
 * No-decrease covers `lines` and `branches` for llvm-cov and all four of
 * `statements`, `branches`, `functions` and `lines` for istanbul/v8. A metric
 * below the baseline at two decimals fails only when it also leaves more items
 * uncovered than the baseline did: a refactor that deletes covered code lowers
 * the percentage without losing a test. With no baseline, only the floors
 * apply.
 *
 * Exits 1 when a total is below its floor or its baseline, 2 on bad input.
 */

import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/** Summary formats the gate reads, with their metric sets in report order. */
const FORMATS = {
  "llvm-cov": {
    label: "llvm-cov",
    heading: "Rust coverage",
    metrics: ["lines", "branches", "functions", "regions"],
    noDecreaseMetrics: ["lines", "branches"],
    shape: "data[0].totals",
  },
  istanbul: {
    label: "istanbul/v8",
    heading: "Frontend coverage",
    metrics: ["statements", "branches", "functions", "lines"],
    noDecreaseMetrics: ["statements", "branches", "functions", "lines"],
    shape: "total.{statements,branches,functions,lines}",
  },
};

/** Metrics the llvm-cov gate checks, in report order. */
export const METRICS = FORMATS["llvm-cov"].metrics;

/** llvm-cov metrics that must never fall below the baseline. */
export const NO_DECREASE_METRICS = FORMATS["llvm-cov"].noDecreaseMetrics;

const EXPECTED_SHAPES = Object.values(FORMATS)
  .map((format) => `${format.label} (${format.shape})`)
  .join(" or ");

/** Percentages are compared and printed at this many decimals. */
const DECIMALS = 2;

/** How many files the report lists, ranked by missed lines. */
const WORST_FILE_COUNT = 15;

// ── Pure helpers (unit-tested) ────────────────────────────────────────────

/** Identify a summary as llvm-cov or istanbul/v8, or throw naming both shapes. */
export function detectFormat(summary, source = "coverage summary") {
  if (summary?.data?.[0]?.totals != null && typeof summary.data[0].totals === "object") {
    return FORMATS["llvm-cov"];
  }
  if (
    summary?.total != null &&
    typeof summary.total === "object" &&
    FORMATS.istanbul.metrics.every((metric) => summary.total[metric] != null)
  ) {
    return FORMATS.istanbul;
  }
  throw new Error(`${source}: expected a coverage summary with ${EXPECTED_SHAPES}`);
}

/**
 * Pull `{ covered, count, percent }` for each of the detected format's metrics
 * out of an llvm-cov or istanbul/v8 JSON summary. Istanbul's `total` becomes
 * `count` and `pct` becomes `percent`; `branchesTrue` is not a report metric.
 * Throws when the export has no totals or a total is not numeric.
 */
export function readTotals(summary, source = "coverage summary") {
  const format = detectFormat(summary, source);
  const isLlvmCov = format === FORMATS["llvm-cov"];
  const raw = isLlvmCov ? summary.data[0].totals : summary.total;
  const result = {};
  for (const metric of format.metrics) {
    const t = raw[metric];
    if (t == null) {
      throw new Error(`${source}: coverage summary has no totals.${metric}`);
    }
    const covered = t.covered;
    const count = isLlvmCov ? t.count : t.total;
    const percent = isLlvmCov ? t.percent : t.pct;
    if (![covered, count, percent].every((n) => typeof n === "number" && Number.isFinite(n))) {
      throw new Error(`${source}: coverage summary has non-numeric totals.${metric}`);
    }
    result[metric] = { covered, count, percent };
  }
  return result;
}

/**
 * Validate a floor file's contents: an object mapping metrics of the detected
 * format to a percentage between 0 and 100. Returns the floors; throws on
 * anything else, naming the format and the offending metric.
 */
export function parseFloors(floors, format = FORMATS["llvm-cov"]) {
  if (floors == null || typeof floors !== "object" || Array.isArray(floors)) {
    throw new Error("coverage floor must be a JSON object");
  }
  const result = {};
  for (const [metric, value] of Object.entries(floors)) {
    if (!format.metrics.includes(metric)) {
      throw new Error(`unknown coverage metric in floor for ${format.label}: ${metric}`);
    }
    if (typeof value !== "number" || !Number.isFinite(value) || value < 0 || value > 100) {
      throw new Error(`coverage floor for ${metric} must be a number from 0 to 100`);
    }
    result[metric] = value;
  }
  return result;
}

/** Round a percentage to the precision the report prints. */
export function atTwoDecimals(percent) {
  return Number(percent.toFixed(DECIMALS));
}

/** Return one message per metric whose total is below its floor. */
export function checkFloors(totals, floors) {
  const problems = [];
  for (const [metric, floor] of Object.entries(floors)) {
    const actual = totals[metric].percent;
    if (actual < floor) {
      problems.push(`${metric} coverage ${actual.toFixed(DECIMALS)}% is below the floor of ${floor}%`);
    }
  }
  return problems;
}

/**
 * The items a metric's totals leave uncovered.
 *
 * This is the number the percentage is measured from, so it is what a fall in
 * the percentage is compared over: a smaller total spreads the same uncovered
 * items over fewer covered ones.
 */
export function missedCount(metric) {
  return metric.count - metric.covered;
}

/**
 * Return one message per metric that fell below the baseline and left more
 * uncovered items than the baseline did, compared at two decimals. A total that
 * moved by less than 0.005 counts as unchanged, so float noise in the report
 * cannot fail the gate.
 *
 * A fall on its own is not a regression. `filing.rs` losing eight covered
 * branches to a refactor moves the branch total down while the uncovered count
 * stays where it was: the suite still covers every branch it covered before, so
 * there is nothing to add a test for. Only a fall that comes with more
 * uncovered items than the baseline had is code the suite stopped covering,
 * which is what this check exists to catch.
 */
export function checkNoDecrease(totals, baseline, format = FORMATS["llvm-cov"]) {
  const problems = [];
  for (const metric of format.noDecreaseMetrics) {
    const actual = atTwoDecimals(totals[metric].percent);
    const was = atTwoDecimals(baseline[metric].percent);
    const missed = missedCount(totals[metric]);
    const missedWas = missedCount(baseline[metric]);
    if (actual < was && missed > missedWas) {
      problems.push(
        `${metric} coverage ${actual.toFixed(DECIMALS)}% is below the baseline of ${was.toFixed(DECIMALS)}% ` +
          `and leaves more uncovered than it did (${missed} against ${missedWas})`,
      );
    }
  }
  return problems;
}

/**
 * Rank llvm-cov files by missed lines, worst first, with paths made relative
 * to `root`. Files with nothing missed are left out.
 */
export function worstFiles(summary, root, limit = WORST_FILE_COUNT) {
  const files = summary?.data?.[0]?.files ?? [];
  const prefix = root.endsWith(path.sep) ? root : root + path.sep;
  return files
    .map((f) => {
      const s = f.summary;
      return {
        file: f.filename.startsWith(prefix) ? f.filename.slice(prefix.length) : f.filename,
        linePercent: s.lines.percent,
        missedLines: s.lines.count - s.lines.covered,
        branchPercent: s.branches.count === 0 ? null : s.branches.percent,
        missedBranches: s.branches.count - s.branches.covered,
      };
    })
    .filter((f) => f.missedLines > 0 || f.missedBranches > 0)
    .sort((a, b) => b.missedLines - a.missedLines || b.missedBranches - a.missedBranches)
    .slice(0, limit);
}

/**
 * Render the totals, floors, baseline and worst files as a Markdown report.
 * llvm-cov adds a Baseline column and its worst-files table; istanbul/v8
 * renders baseline, head and change for its four metrics.
 */
export function renderReport(totals, floors, worst, baseline = null, format = FORMATS["llvm-cov"]) {
  if (format === FORMATS.istanbul) {
    return renderIstanbulReport(totals, baseline, format);
  }
  const header =
    baseline == null
      ? "| Metric | Covered | % | Missed | Floor |"
      : "| Metric | Covered | % | Missed | Floor | Baseline |";
  const rule = baseline == null ? "|---|---|---|---|---|" : "|---|---|---|---|---|---|";
  const lines = [`## ${format.heading}`, "", header, rule];
  for (const metric of format.metrics) {
    const t = totals[metric];
    const floor = floors[metric] == null ? "—" : `${floors[metric]}%`;
    const cells = `| ${metric} | ${t.covered} / ${t.count} | ${t.percent.toFixed(DECIMALS)} | ${missedCount(t)} | ${floor} |`;
    if (baseline == null) {
      lines.push(cells);
    } else {
      const was = baseline[metric] == null ? "—" : `${baseline[metric].percent.toFixed(DECIMALS)}%`;
      lines.push(`${cells} ${was} |`);
    }
  }
  if (worst.length > 0) {
    lines.push(
      "",
      `### Most missed lines (top ${worst.length})`,
      "",
      "| File | Line % | Missed lines | Branch % | Missed branches |",
      "|---|---|---|---|---|",
    );
    for (const w of worst) {
      const branch = w.branchPercent == null ? "—" : w.branchPercent.toFixed(DECIMALS);
      lines.push(
        `| \`${w.file}\` | ${w.linePercent.toFixed(DECIMALS)} | ${w.missedLines} | ${branch} | ${w.missedBranches} |`,
      );
    }
  }
  return lines.join("\n") + "\n";
}

/** Render the frontend's totals table: baseline, head and change per metric. */
function renderIstanbulReport(totals, baseline, format) {
  const lines = [`## ${format.heading}`, ""];
  if (baseline == null) {
    lines.push("| Metric | Covered | % | Missed |", "|---|---|---|---|");
    for (const metric of format.metrics) {
      const t = totals[metric];
      lines.push(`| ${metric} | ${t.covered} / ${t.count} | ${t.percent.toFixed(DECIMALS)} | ${missedCount(t)} |`);
    }
  } else {
    lines.push("| Metric | Baseline | Head | Change |", "|---|---|---|---|");
    for (const metric of format.metrics) {
      const head = atTwoDecimals(totals[metric].percent);
      const was = atTwoDecimals(baseline[metric].percent);
      const change = head - was;
      const signed = `${change >= 0 ? "+" : ""}${change.toFixed(DECIMALS)}`;
      lines.push(`| ${metric} | ${was.toFixed(DECIMALS)}% | ${head.toFixed(DECIMALS)}% | ${signed} |`);
    }
  }
  return lines.join("\n") + "\n";
}

/**
 * Pick the newest unexpired artifact on `baseRef` that has a workflow run id,
 * or null when none qualifies (or `baseRef` is empty). `created_at` is an
 * ISO-8601 UTC timestamp, so string comparison orders the candidates.
 */
export function selectBaselineArtifact(artifacts, baseRef) {
  if (!baseRef || !Array.isArray(artifacts)) {
    return null;
  }
  return (
    artifacts
      .filter(
        (a) => !a.expired && a.workflow_run?.head_branch === baseRef && a.workflow_run?.id != null,
      )
      .sort((a, b) => {
        const left = a.created_at ?? "";
        const right = b.created_at ?? "";
        return left < right ? -1 : left > right ? 1 : 0;
      })
      .at(-1) ?? null
  );
}

// ── CLI ───────────────────────────────────────────────────────────────────

const USAGE =
  "Usage: node scripts/coverage-gate.mjs <summary.json> [--baseline <baseline.json> | --baseline-artifact <name>] [floor.json]";

/**
 * Split the arguments into positional paths and the `--baseline` path or
 * `--baseline-artifact` name. Throws on a flag it does not know or on both
 * baseline routes at once, so a typo cannot silently drop the no-decrease check.
 */
export function parseArgs(args) {
  const positional = [];
  let baselinePath = null;
  let baselineArtifact = null;
  for (let i = 0; i < args.length; i += 1) {
    const arg = args[i];
    if (arg === "--baseline") {
      const value = args[i + 1];
      if (value == null) {
        throw new Error("--baseline needs a file path");
      }
      baselinePath = value;
      i += 1;
    } else if (arg === "--baseline-artifact") {
      const value = args[i + 1];
      if (value == null) {
        throw new Error("--baseline-artifact needs an artifact name");
      }
      baselineArtifact = value;
      i += 1;
    } else if (arg.startsWith("-")) {
      throw new Error(`unknown option ${arg}`);
    } else {
      positional.push(arg);
    }
  }
  if (baselinePath != null && baselineArtifact != null) {
    throw new Error("--baseline and --baseline-artifact cannot be used together");
  }
  return { positional, baselinePath, baselineArtifact };
}

function readJson(file) {
  return JSON.parse(fs.readFileSync(file, "utf8"));
}

/** The default GitHub CLI call; tests inject a fake in place of this. */
function defaultRunGh(args) {
  return execFileSync("gh", args, { encoding: "utf8" });
}

/**
 * Fetch the newest unexpired `artifact` on `baseRef` with `gh` and return its
 * parsed `coverage-summary.json`, or null when the branch has no baseline.
 * A failed list or download throws, never reading a broken fetch as no baseline.
 */
function fetchBaselineSummary(artifact, baseRef, gh) {
  if (!baseRef) {
    return null;
  }
  const repository = process.env.GITHUB_REPOSITORY;
  let selected;
  try {
    const response = JSON.parse(
      gh(["api", `repos/${repository}/actions/artifacts?name=${artifact}&per_page=100`]),
    );
    selected = selectBaselineArtifact(response.artifacts, baseRef);
  } catch (e) {
    throw new Error(`failed to list ${artifact} baseline artifacts: ${e.message}`);
  }
  if (selected == null) {
    return null;
  }
  const runId = selected.workflow_run.id;
  let dir;
  try {
    dir = fs.mkdtempSync(path.join(process.env.RUNNER_TEMP || os.tmpdir(), "coverage-baseline-"));
    gh(["run", "download", String(runId), "--repo", repository, "-n", artifact, "-D", dir]);
    const summaryPath = path.join(dir, "coverage-summary.json");
    if (!fs.existsSync(summaryPath)) {
      throw new Error("downloaded archive has no coverage-summary.json");
    }
    return readJson(summaryPath);
  } catch (e) {
    throw new Error(`failed to download ${artifact} baseline from run ${runId}: ${e.message}`);
  } finally {
    if (dir != null) {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  }
}

export function main(args, { runGh = defaultRunGh } = {}) {
  let summary;
  let format;
  let totals;
  let floors = {};
  let baseline = null;
  let notice = null;
  try {
    const { positional, baselinePath, baselineArtifact } = parseArgs(args);
    const [summaryPath, floorPath] = positional;
    if (summaryPath == null) {
      console.error(USAGE);
      return 2;
    }
    summary = readJson(summaryPath);
    format = detectFormat(summary, summaryPath);
    totals = readTotals(summary, summaryPath);
    if (floorPath != null) {
      floors = parseFloors(readJson(floorPath), format);
    }
    let baselineSummary = null;
    let baselineSource = baselinePath;
    if (baselinePath != null) {
      baselineSummary = readJson(baselinePath);
    } else if (baselineArtifact != null) {
      const baseRef = process.env.BASE_REF;
      baselineSummary = fetchBaselineSummary(baselineArtifact, baseRef, runGh);
      baselineSource = `${baselineArtifact} artifact on ${baseRef || "the base branch"}`;
      if (baselineSummary == null) {
        notice = `No ${baselineArtifact} baseline for ${baseRef || "the base branch"} yet; only the floors apply.`;
      }
    }
    if (baselineSummary != null) {
      const baselineFormat = detectFormat(baselineSummary, baselineSource);
      if (baselineFormat !== format) {
        throw new Error(
          `${baselineSource}: baseline is ${baselineFormat.label}, expected ${format.label} to match ${summaryPath}`,
        );
      }
      baseline = readTotals(baselineSummary, baselineSource);
    }
  } catch (e) {
    console.error(`Coverage gate input error: ${e.message}`);
    return 2;
  }

  if (notice != null) {
    console.log(`::notice::${notice}`);
    if (process.env.GITHUB_STEP_SUMMARY) {
      fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, `${notice}\n\n`);
    }
  }

  const worst = format === FORMATS["llvm-cov"] ? worstFiles(summary, REPO_ROOT) : [];
  const report = renderReport(totals, floors, worst, baseline, format);
  console.log(report);
  if (process.env.GITHUB_STEP_SUMMARY) {
    fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, report);
  }

  const problems = checkFloors(totals, floors);
  if (baseline != null) {
    problems.push(...checkNoDecrease(totals, baseline, format));
  }
  if (problems.length > 0) {
    console.error("Coverage gate FAILED:");
    for (const p of problems) {
      console.error(`  - ${p}`);
    }
    return 1;
  }
  console.log("Coverage gate passed.");
  return 0;
}

const isMain =
  process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  process.exitCode = main(process.argv.slice(2));
}
