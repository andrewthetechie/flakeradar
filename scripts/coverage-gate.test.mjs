import { test } from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  checkFloors,
  checkNoDecrease,
  detectFormat,
  main,
  missedCount,
  parseArgs,
  parseFloors,
  readTotals,
  renderReport,
  selectBaselineArtifact,
  worstFiles,
} from "./coverage-gate.mjs";

const SCRIPT = path.join(path.dirname(fileURLToPath(import.meta.url)), "coverage-gate.mjs");
const ROOT = "/repo";

function metric(covered, count) {
  return { covered, count, percent: count === 0 ? 0 : (covered / count) * 100 };
}

function fileEntry(filename, lines, branches) {
  return {
    filename,
    summary: {
      lines: metric(...lines),
      branches: metric(...branches),
      functions: metric(1, 1),
      regions: metric(1, 1),
    },
  };
}

const SUMMARY = {
  data: [
    {
      totals: {
        lines: metric(870, 1000),
        branches: metric(71, 100),
        functions: metric(77, 100),
        regions: metric(86, 100),
      },
      files: [
        fileEntry("/repo/crates/flakeradar-core/src/a.rs", [90, 100], [8, 10]),
        fileEntry("/repo/crates/flakeradar-core/src/b.rs", [50, 100], [0, 0]),
        fileEntry("/repo/crates/flakeradar-core/src/c.rs", [100, 100], [10, 10]),
        fileEntry("/repo/crates/flakeradar-core/src/d.rs", [100, 100], [3, 4]),
      ],
    },
  ],
};

/** A summary whose totals are the given percentages of a hundred items. */
function summaryWith(lines, branches) {
  return {
    data: [
      {
        totals: {
          lines: metric(lines, 100),
          branches: metric(branches, 100),
          functions: metric(1, 1),
          regions: metric(1, 1),
        },
        files: [],
      },
    ],
  };
}

/** A summary whose totals are the given `[covered, count]` pairs. */
function summaryOf(lines, branches) {
  return {
    data: [
      {
        totals: {
          lines: metric(...lines),
          branches: metric(...branches),
          functions: metric(1, 1),
          regions: metric(1, 1),
        },
        files: [],
      },
    ],
  };
}

/** One istanbul/v8 metric entry. */
function istanbulMetric(covered, total, skipped = 0) {
  return { total, covered, skipped, pct: total === 0 ? 100 : (covered / total) * 100 };
}

/** An istanbul/v8 summary with a real export's five keys, including branchesTrue. */
function istanbulSummaryOf(statements, branches, functions, lines) {
  return {
    total: {
      statements: istanbulMetric(...statements),
      branches: istanbulMetric(...branches),
      functions: istanbulMetric(...functions),
      lines: istanbulMetric(...lines),
      branchesTrue: istanbulMetric(0, 0),
    },
    "/repo/frontend/src/app.ts": {
      statements: istanbulMetric(1, 1),
      branches: istanbulMetric(1, 1),
      functions: istanbulMetric(1, 1),
      lines: istanbulMetric(1, 1),
    },
  };
}

const ISTANBUL_SUMMARY = istanbulSummaryOf([780, 785], [583, 700], [252, 297], [630, 677]);

const fixtureDirs = [];
process.on("exit", () => {
  for (const dir of fixtureDirs) {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

/** Write `files` into a throwaway directory and return its path. */
function fixtureDir(files) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "coverage-gate-"));
  fixtureDirs.push(dir);
  for (const [name, contents] of Object.entries(files)) {
    fs.writeFileSync(path.join(dir, name), JSON.stringify(contents, null, 2));
  }
  return dir;
}

/** Run the gate with `args`, returning its exit status and streams. */
function runGate(args, env = {}) {
  const childEnv = { ...process.env, ...env };
  if (!("GITHUB_STEP_SUMMARY" in env)) {
    delete childEnv.GITHUB_STEP_SUMMARY;
  }
  return spawnSync(process.execPath, [SCRIPT, ...args], { encoding: "utf8", env: childEnv });
}

test("readTotals extracts every metric's covered, count and percent", () => {
  const totals = readTotals(SUMMARY);
  assert.deepEqual(totals.lines, { covered: 870, count: 1000, percent: 87 });
  assert.equal(totals.branches.percent, 71);
});

test("readTotals rejects a summary with no totals", () => {
  assert.throws(() => readTotals({ data: [] }), /totals/);
});

test("readTotals rejects a summary missing a metric", () => {
  const partial = { data: [{ totals: { lines: metric(1, 1) } }] };
  assert.throws(() => readTotals(partial), /branches/);
});

test("readTotals reads an istanbul/v8 summary's four metrics and ignores branchesTrue", () => {
  const totals = readTotals(ISTANBUL_SUMMARY);
  assert.deepEqual(Object.keys(totals), ["statements", "branches", "functions", "lines"]);
  assert.deepEqual(totals.lines, {
    covered: 630,
    count: 677,
    percent: (630 / 677) * 100,
  });
  assert.equal(missedCount(totals.lines), 47);
});

test("readTotals rejects a file matching neither summary shape and names both", () => {
  assert.throws(
    () => readTotals({ total: { lines: 42 } }, "odd.json"),
    (error) => {
      assert.match(error.message, /odd\.json/);
      assert.match(error.message, /llvm-cov/);
      assert.match(error.message, /istanbul/);
      return true;
    },
  );
});

test("parseFloors accepts known metrics with percentages", () => {
  assert.deepEqual(parseFloors({ lines: 87, branches: 71.5 }), { lines: 87, branches: 71.5 });
});

for (const [name, input, message] of [
  ["null", null, /object/],
  ["an array", [87], /object/],
  ["an unknown metric", { statements: 80 }, /unknown/],
  ["a string", { lines: "87" }, /number/],
  ["a value above 100", { lines: 101 }, /0 to 100/],
  ["a negative value", { branches: -1 }, /0 to 100/],
]) {
  test(`parseFloors rejects ${name}`, () => {
    assert.throws(() => parseFloors(input), message);
  });
}

test("parseFloors refuses a metric from the other summary format and names the format", () => {
  assert.throws(
    () => parseFloors({ regions: 90 }, detectFormat(ISTANBUL_SUMMARY)),
    /regions.*istanbul\/v8|istanbul\/v8.*regions/,
  );
  assert.throws(
    () => parseFloors({ statements: 90 }, detectFormat(SUMMARY)),
    /statements.*llvm-cov|llvm-cov.*statements/,
  );
});

test("checkFloors passes when every total meets its floor exactly", () => {
  assert.deepEqual(checkFloors(readTotals(SUMMARY), { lines: 87, branches: 71 }), []);
});

test("checkFloors reports each metric below its floor", () => {
  const problems = checkFloors(readTotals(SUMMARY), { lines: 88, branches: 72 });
  assert.equal(problems.length, 2);
  assert.match(problems[0], /lines coverage 87\.00% is below the floor of 88%/);
  assert.match(problems[1], /branches/);
});

test("checkFloors ignores metrics without a floor", () => {
  assert.deepEqual(checkFloors(readTotals(SUMMARY), { lines: 50 }), []);
});

test("missedCount is what the total leaves uncovered", () => {
  assert.equal(missedCount(readTotals(SUMMARY).lines), 130);
  assert.equal(missedCount({ covered: 7, count: 7 }), 0, "a fully covered total has none");
});

test("checkNoDecrease passes when lines and branches hold their baseline", () => {
  const totals = readTotals(SUMMARY);
  assert.deepEqual(checkNoDecrease(totals, readTotals(SUMMARY)), []);
});

test("checkNoDecrease passes when only the total shrank", () => {
  // Deleting covered code moves the total, and so the percentage, down while
  // the uncovered count stays where it was: nothing stopped being tested.
  const totals = readTotals(summaryOf([940, 970], [50, 50]));
  const baseline = readTotals(summaryOf([960, 990], [50, 50]));
  assert.equal(totals.lines.percent < baseline.lines.percent, true, "the total fell");
  assert.deepEqual(checkNoDecrease(totals, baseline), []);
});

test("checkNoDecrease passes when the fall leaves fewer uncovered", () => {
  // The codebase itself shrank: fewer lines and fewer of them uncovered, so the
  // percentage can fall while the suite covers more than the baseline did.
  const totals = readTotals(summaryOf([950, 1000], [50, 50]));
  const baseline = readTotals(summaryOf([4900, 5000], [50, 50]));
  assert.equal(totals.lines.percent < baseline.lines.percent, true, "the total fell");
  assert.deepEqual(checkNoDecrease(totals, baseline), []);
});

test("checkNoDecrease reports a fall that leaves more uncovered than the baseline", () => {
  const totals = readTotals(summaryOf([940, 1000], [50, 50]));
  const baseline = readTotals(summaryOf([950, 1000], [50, 50]));
  const problems = checkNoDecrease(totals, baseline);
  assert.equal(problems.length, 1);
  assert.match(problems[0], /lines coverage 94\.00% is below the baseline of 95\.00%/);
  assert.match(problems[0], /leaves more uncovered than it did \(60 against 50\)/);
});

test("checkNoDecrease compares at two decimals, so a smaller drift is not a fall", () => {
  const totals = readTotals(summaryWith(87.0, 71.0));
  const baseline = readTotals(summaryWith(87.004, 71.004));
  assert.deepEqual(checkNoDecrease(totals, baseline), []);
});

test("checkNoDecrease reports a one-hundredth fall in either metric", () => {
  const totals = readTotals(summaryWith(86.99, 70.99));
  const baseline = readTotals(summaryWith(87.0, 71.0));
  const problems = checkNoDecrease(totals, baseline);
  assert.equal(problems.length, 2);
  assert.match(problems[0], /lines coverage 86\.99% is below the baseline of 87\.00%/);
  assert.match(problems[1], /branches coverage 70\.99% is below the baseline of 71\.00%/);
});

test("checkNoDecrease reports only the metric that fell", () => {
  const totals = readTotals(summaryWith(87.0, 70.0));
  const baseline = readTotals(summaryWith(87.0, 71.0));
  const problems = checkNoDecrease(totals, baseline);
  assert.equal(problems.length, 1);
  assert.match(problems[0], /^branches/);
});

test("checkNoDecrease checks all four istanbul metrics and spares a smaller total", () => {
  const format = detectFormat(ISTANBUL_SUMMARY);
  const baseline = readTotals(istanbulSummaryOf([100, 100], [80, 100], [50, 50], [90, 100]));
  const worse = readTotals(istanbulSummaryOf([94, 100], [79, 100], [49, 50], [89, 100]));
  assert.deepEqual(checkNoDecrease(worse, baseline, format), [
    "statements coverage 94.00% is below the baseline of 100.00% and leaves more uncovered than it did (6 against 0)",
    "branches coverage 79.00% is below the baseline of 80.00% and leaves more uncovered than it did (21 against 20)",
    "functions coverage 98.00% is below the baseline of 100.00% and leaves more uncovered than it did (1 against 0)",
    "lines coverage 89.00% is below the baseline of 90.00% and leaves more uncovered than it did (11 against 10)",
  ]);

  const smaller = readTotals(istanbulSummaryOf([89, 89], [78, 98], [49, 49], [88, 98]));
  assert.deepEqual(checkNoDecrease(smaller, baseline, format), []);
});

test("worstFiles ranks by missed lines, then missed branches, relative to the root", () => {
  const worst = worstFiles(SUMMARY, ROOT);
  assert.deepEqual(
    worst.map((w) => w.file),
    [
      "crates/flakeradar-core/src/b.rs",
      "crates/flakeradar-core/src/a.rs",
      "crates/flakeradar-core/src/d.rs",
    ],
  );
});

test("worstFiles reports no branch percent for a file with no branches", () => {
  const b = worstFiles(SUMMARY, ROOT).find((w) => w.file.endsWith("b.rs"));
  assert.equal(b.branchPercent, null);
});

test("worstFiles respects the limit", () => {
  assert.equal(worstFiles(SUMMARY, ROOT, 1).length, 1);
});

test("renderReport lists every metric with its floor and the worst files", () => {
  const report = renderReport(readTotals(SUMMARY), { lines: 87 }, worstFiles(SUMMARY, ROOT));
  assert.match(report, /\| lines \| 870 \/ 1000 \| 87\.00 \| 130 \| 87% \|/);
  assert.match(report, /\| branches \| 71 \/ 100 \| 71\.00 \| 29 \| — \|/);
  assert.match(report, /\| `crates\/flakeradar-core\/src\/b\.rs` \| 50\.00 \| 50 \| — \| 0 \|/);
});

test("renderReport adds a baseline column when a baseline is given", () => {
  const report = renderReport(
    readTotals(SUMMARY),
    { lines: 87 },
    [],
    readTotals(summaryWith(88.5, 70)),
  );
  assert.match(report, /\| Metric \| Covered \| % \| Missed \| Floor \| Baseline \|/);
  assert.match(report, /\| lines \| 870 \/ 1000 \| 87\.00 \| 130 \| 87% \| 88\.50% \|/);
});

test("renderReport omits the file table when nothing is missed", () => {
  const report = renderReport(readTotals(SUMMARY), {}, []);
  assert.doesNotMatch(report, /Most missed/);
});

test("renderReport renders the four-row istanbul table with baseline, head and change", () => {
  const summary = istanbulSummaryOf([90, 100], [83, 100], [85, 100], [88, 100]);
  const baseline = istanbulSummaryOf([90, 100], [85, 100], [85, 100], [90, 100]);
  const format = detectFormat(summary);
  const report = renderReport(readTotals(summary), {}, [], readTotals(baseline), format);
  const lines = report.trim().split("\n");
  assert.equal(lines[0], "## Frontend coverage");
  assert.deepEqual(
    lines.filter((line) => /^\| [a-z]/.test(line)).map((line) => line.split("|")[1].trim()),
    ["statements", "branches", "functions", "lines"],
  );
  assert.match(report, /\| branches \| 85\.00% \| 83\.00% \| -2\.00 \|/);
  assert.match(report, /\| functions \| 85\.00% \| 85\.00% \| \+0\.00 \|/);
  assert.doesNotMatch(report, /branchesTrue|regions|Most missed/);
});

test("parseArgs splits the summary, the baseline and the floor", () => {
  assert.deepEqual(parseArgs([]), { positional: [], baselinePath: null, baselineArtifact: null });
  assert.deepEqual(parseArgs(["s.json", "f.json"]), {
    positional: ["s.json", "f.json"],
    baselinePath: null,
    baselineArtifact: null,
  });
  assert.deepEqual(parseArgs(["s.json", "--baseline", "b.json"]), {
    positional: ["s.json"],
    baselinePath: "b.json",
    baselineArtifact: null,
  });
  assert.deepEqual(parseArgs(["s.json", "--baseline-artifact", "rust-coverage"]), {
    positional: ["s.json"],
    baselinePath: null,
    baselineArtifact: "rust-coverage",
  });
});

test("parseArgs rejects a baseline flag with no path", () => {
  assert.throws(() => parseArgs(["s.json", "--baseline"]), /needs a file path/);
  assert.throws(() => parseArgs(["s.json", "--baseline-artifact"]), /needs an artifact name/);
});

test("parseArgs rejects passing both --baseline and --baseline-artifact", () => {
  assert.throws(
    () => parseArgs(["s.json", "--baseline", "b.json", "--baseline-artifact", "rust-coverage"]),
    /cannot be used together|either --baseline or --baseline-artifact/,
  );
});

function artifact(runId, { branch = "main", createdAt, expired = false } = {}) {
  return {
    name: "rust-coverage",
    expired,
    created_at: createdAt,
    workflow_run: runId == null ? { head_branch: branch } : { id: runId, head_branch: branch },
  };
}

test("selectBaselineArtifact picks the newest unexpired artifact on the base branch", () => {
  const newest = artifact(30, { createdAt: "2026-03-03T10:00:00Z" });
  const artifacts = [
    artifact(10, { createdAt: "2026-03-01T10:00:00Z" }),
    newest,
    artifact(40, { createdAt: "2026-03-04T10:00:00Z", expired: true }),
    artifact(50, { branch: "feature", createdAt: "2026-03-05T10:00:00Z" }),
    artifact(null, { createdAt: "2026-03-06T10:00:00Z" }),
  ];
  assert.equal(selectBaselineArtifact(artifacts, "main"), newest);
});

test("selectBaselineArtifact returns null when no usable baseline exists", () => {
  const onlyOtherBranch = [artifact(50, { branch: "feature", createdAt: "2026-03-05T10:00:00Z" })];
  const onlyExpired = [artifact(40, { createdAt: "2026-03-04T10:00:00Z", expired: true })];
  assert.equal(selectBaselineArtifact([], "main"), null);
  assert.equal(selectBaselineArtifact(onlyExpired, "main"), null);
  assert.equal(selectBaselineArtifact(onlyOtherBranch, "main"), null);
  assert.equal(selectBaselineArtifact([artifact(10, { createdAt: "2026-03-01T10:00:00Z" })], ""), null);
});

test("parseArgs rejects an unknown option", () => {
  assert.throws(() => parseArgs(["--base", "b.json"]), /unknown option --base/);
});

test("the gate passes, and writes the report to the job summary", () => {
  const dir = fixtureDir({
    "summary.json": SUMMARY,
    "floor.json": { lines: 87, branches: 71 },
    "baseline.json": SUMMARY,
  });
  const stepSummary = path.join(dir, "step-summary.md");
  const run = runGate(
    [path.join(dir, "summary.json"), path.join(dir, "floor.json")],
    { GITHUB_STEP_SUMMARY: stepSummary },
  );
  assert.equal(run.status, 0);
  assert.match(run.stdout, /## Rust coverage/);
  assert.match(run.stdout, /Coverage gate passed\./);
  assert.match(fs.readFileSync(stepSummary, "utf8"), /## Rust coverage/);
});

test("the gate fails when a total is below its floor", () => {
  const dir = fixtureDir({ "summary.json": SUMMARY, "floor.json": { lines: 88 } });
  const run = runGate([path.join(dir, "summary.json"), path.join(dir, "floor.json")]);
  assert.equal(run.status, 1);
  assert.match(run.stderr, /Coverage gate FAILED:/);
  assert.match(run.stderr, /below the floor of 88%/);
});

test("the gate fails when a total falls below the baseline", () => {
  const dir = fixtureDir({
    "summary.json": summaryWith(87, 71),
    "floor.json": { lines: 0, branches: 0 },
    "baseline.json": summaryWith(91, 71),
  });
  const run = runGate([
    path.join(dir, "summary.json"),
    "--baseline",
    path.join(dir, "baseline.json"),
    path.join(dir, "floor.json"),
  ]);
  assert.equal(run.status, 1);
  assert.match(run.stderr, /below the baseline of 91\.00%/);
});

test("the gate passes when the fall comes from a smaller total, not from lost tests", () => {
  const dir = fixtureDir({
    "summary.json": summaryOf([940, 970], [50, 50]),
    "floor.json": { lines: 0, branches: 0 },
    "baseline.json": summaryOf([960, 990], [50, 50]),
  });
  const run = runGate([
    path.join(dir, "summary.json"),
    "--baseline",
    path.join(dir, "baseline.json"),
    path.join(dir, "floor.json"),
  ]);
  assert.equal(run.status, 0);
  assert.match(run.stdout, /Coverage gate passed\./);
});

test("the gate fails an istanbul fall that leaves more uncovered", () => {
  const dir = fixtureDir({
    "summary.json": istanbulSummaryOf([79, 90], [50, 50], [25, 25], [79, 90]),
    "baseline.json": istanbulSummaryOf([90, 100], [50, 50], [25, 25], [90, 100]),
  });
  const run = runGate([
    path.join(dir, "summary.json"),
    "--baseline",
    path.join(dir, "baseline.json"),
  ]);
  assert.equal(run.status, 1);
  assert.match(run.stderr, /lines coverage 87\.78% is below the baseline of 90\.00%/);
  assert.match(run.stderr, /11 against 10/);
});

test("the gate passes an istanbul fall that follows a smaller total", () => {
  const dir = fixtureDir({
    "summary.json": istanbulSummaryOf([78, 88], [50, 50], [25, 25], [78, 88]),
    "baseline.json": istanbulSummaryOf([90, 100], [50, 50], [25, 25], [90, 100]),
  });
  const run = runGate([
    path.join(dir, "summary.json"),
    "--baseline",
    path.join(dir, "baseline.json"),
  ]);
  assert.equal(run.status, 0);
  assert.match(run.stdout, /Coverage gate passed\./);
});

test("the gate exits 2 when summary and baseline formats differ", () => {
  const dir = fixtureDir({
    "summary.json": ISTANBUL_SUMMARY,
    "baseline.json": SUMMARY,
  });
  const run = runGate([
    path.join(dir, "summary.json"),
    "--baseline",
    path.join(dir, "baseline.json"),
  ]);
  assert.equal(run.status, 2);
  assert.match(run.stderr, /istanbul\/v8/);
  assert.match(run.stderr, /llvm-cov/);
});

test("the gate exits 2 with usage when it is given no summary", () => {
  const run = runGate([]);
  assert.equal(run.status, 2);
  assert.match(run.stderr, /Usage: node scripts\/coverage-gate\.mjs/);
});

test("the gate exits 2 on an unreadable summary", () => {
  const run = runGate([path.join(os.tmpdir(), "no-such-coverage-summary.json")]);
  assert.equal(run.status, 2);
  assert.match(run.stderr, /Coverage gate input error:/);
});

test("the gate applies no default floor when no floor file is given", () => {
  const repoFloor = path.join(path.dirname(SCRIPT), "..", "coverage-floor.json");
  const lowLlvm = fixtureDir({ "summary.json": summaryOf([96, 100], [96, 100]) });
  const noFloor = runGate([path.join(lowLlvm, "summary.json")]);
  assert.equal(noFloor.status, 0);

  const withRepoFloor = runGate([path.join(lowLlvm, "summary.json"), repoFloor]);
  assert.equal(withRepoFloor.status, 1);
  assert.match(withRepoFloor.stderr, /lines coverage 96\.00% is below the floor of 97%/);

  const istanbulDir = fixtureDir({ "summary.json": ISTANBUL_SUMMARY });
  const istanbulRun = runGate([path.join(istanbulDir, "summary.json")]);
  assert.equal(istanbulRun.status, 0);
});

/** Call `main` in-process with `env` and a fake `runGh`, capturing its output. */
function runMainInProcess(args, { env = {}, runGh }) {
  const savedEnv = { ...process.env };
  Object.assign(process.env, env);
  if (!("GITHUB_STEP_SUMMARY" in env)) {
    delete process.env.GITHUB_STEP_SUMMARY;
  }
  const stdout = [];
  const stderr = [];
  const log = console.log;
  const error = console.error;
  console.log = (...lines) => stdout.push(lines.join(" "));
  console.error = (...lines) => stderr.push(lines.join(" "));
  try {
    const status = main(args, { runGh });
    return { status, stdout: stdout.join("\n"), stderr: stderr.join("\n") };
  } finally {
    console.log = log;
    console.error = error;
    for (const key of Object.keys(process.env)) {
      if (!(key in savedEnv)) {
        delete process.env[key];
      }
    }
    Object.assign(process.env, savedEnv);
  }
}

/** A fake `gh` that serves `artifacts` on `gh api` and writes `downloadFiles` into the `-D` dir. */
function fakeGh({ artifacts = [], downloadError = null, downloadFiles = { "coverage-summary.json": SUMMARY } } = {}) {
  const calls = [];
  const runGh = (args) => {
    calls.push(args);
    if (args[0] === "api") {
      return JSON.stringify({ artifacts });
    }
    if (args[0] === "run" && args[1] === "download") {
      if (downloadError != null) {
        throw downloadError;
      }
      const dir = args[args.indexOf("-D") + 1];
      for (const [name, contents] of Object.entries(downloadFiles)) {
        fs.writeFileSync(path.join(dir, name), JSON.stringify(contents));
      }
      return "";
    }
    throw new Error(`unexpected gh call: ${args.join(" ")}`);
  };
  return { calls, runGh };
}

test("main downloads the newest unexpired base-branch artifact and compares against it", () => {
  const dir = fixtureDir({
    "summary.json": summaryWith(87, 71),
    "floor.json": { lines: 0, branches: 0 },
  });
  const gh = fakeGh({
    artifacts: [
      artifact(11, { createdAt: "2026-03-01T10:00:00Z" }),
      artifact(12, { createdAt: "2026-03-02T10:00:00Z" }),
      artifact(13, { createdAt: "2026-03-03T10:00:00Z", expired: true }),
      artifact(14, { branch: "feature", createdAt: "2026-03-04T10:00:00Z" }),
    ],
    downloadFiles: { "coverage-summary.json": summaryWith(88, 71) },
  });
  const result = runMainInProcess(
    [
      path.join(dir, "summary.json"),
      "--baseline-artifact",
      "rust-coverage",
      path.join(dir, "floor.json"),
    ],
    { env: { GITHUB_REPOSITORY: "andrewthetechie/flakeradar", BASE_REF: "main" }, runGh: gh.runGh },
  );
  assert.equal(result.status, 1);
  assert.match(result.stderr, /below the baseline of 88\.00%/);
  assert.deepEqual(gh.calls[0], [
    "api",
    "repos/andrewthetechie/flakeradar/actions/artifacts?name=rust-coverage&per_page=100",
  ]);
  assert.equal(gh.calls.length, 2);
  assert.deepEqual(gh.calls[1].slice(0, 6), [
    "run",
    "download",
    "12",
    "--repo",
    "andrewthetechie/flakeradar",
    "-n",
  ]);
  assert.equal(gh.calls[1][6], "rust-coverage");
  assert.equal(gh.calls[1][7], "-D");
});

test("main passes with a notice and floors only when no baseline matches", () => {
  for (const [label, artifacts, baseRef] of [
    ["none", [], "main"],
    ["all expired", [artifact(40, { createdAt: "2026-03-04T10:00:00Z", expired: true })], "main"],
    ["wrong branch", [artifact(50, { branch: "feature", createdAt: "2026-03-05T10:00:00Z" })], "main"],
    ["empty BASE_REF", [artifact(10, { createdAt: "2026-03-01T10:00:00Z" })], ""],
  ]) {
    const dir = fixtureDir({
      "summary.json": summaryWith(87, 71),
      "floor.json": { lines: 85, branches: 70 },
    });
    const stepSummary = path.join(dir, "step-summary.md");
    const gh = fakeGh({ artifacts });
    const result = runMainInProcess(
      [
        path.join(dir, "summary.json"),
        "--baseline-artifact",
        "rust-coverage",
        path.join(dir, "floor.json"),
      ],
      {
        env: {
          GITHUB_REPOSITORY: "andrewthetechie/flakeradar",
          BASE_REF: baseRef,
          GITHUB_STEP_SUMMARY: stepSummary,
        },
        runGh: gh.runGh,
      },
    );
    assert.equal(result.status, 0, label);
    assert.match(result.stdout, /::notice::No rust-coverage baseline for .* yet; only the floors apply\./);
    assert.match(result.stdout, /Coverage gate passed\./);
    const summaryText = fs.readFileSync(stepSummary, "utf8");
    assert.match(summaryText, /No rust-coverage baseline for .* yet; only the floors apply\./);
    assert.match(summaryText, /## Rust coverage/);
    assert.ok(
      gh.calls.every((call) => call[0] !== "run"),
      `${label}: must not download when no baseline matches`,
    );
  }
});

test("main skips gh entirely and passes when BASE_REF is empty or unset", () => {
  const dir = fixtureDir({ "summary.json": summaryWith(87, 71) });
  for (const env of [{ BASE_REF: "" }, {}]) {
    const throwingGh = () => {
      throw new Error("gh must not be called without BASE_REF");
    };
    const result = runMainInProcess(
      [path.join(dir, "summary.json"), "--baseline-artifact", "rust-coverage"],
      { env, runGh: throwingGh },
    );
    assert.equal(result.status, 0);
    assert.match(result.stdout, /::notice::No rust-coverage baseline for .* yet; only the floors apply\./);
  }
});

test("main still fails the floors when no baseline artifact exists", () => {
  const dir = fixtureDir({
    "summary.json": summaryWith(87, 71),
    "floor.json": { lines: 90 },
  });
  const gh = fakeGh({ artifacts: [] });
  const result = runMainInProcess(
    [path.join(dir, "summary.json"), "--baseline-artifact", "rust-coverage", path.join(dir, "floor.json")],
    { env: { GITHUB_REPOSITORY: "andrewthetechie/flakeradar", BASE_REF: "main" }, runGh: gh.runGh },
  );
  assert.equal(result.status, 1);
  assert.match(result.stderr, /below the floor of 90%/);
});

test("main exits 2 naming the artifact and run id when the download fails", () => {
  const dir = fixtureDir({ "summary.json": SUMMARY });
  for (const [label, gh] of [
    [
      "gh exits non-zero",
      fakeGh({
        artifacts: [artifact(42, { createdAt: "2026-03-01T10:00:00Z" })],
        downloadError: new Error("gh: HTTP 404"),
      }),
    ],
    [
      "download lacks coverage-summary.json",
      fakeGh({
        artifacts: [artifact(42, { createdAt: "2026-03-01T10:00:00Z" })],
        downloadFiles: {},
      }),
    ],
  ]) {
    const result = runMainInProcess(
      [path.join(dir, "summary.json"), "--baseline-artifact", "rust-coverage"],
      { env: { GITHUB_REPOSITORY: "andrewthetechie/flakeradar", BASE_REF: "main" }, runGh: gh.runGh },
    );
    assert.equal(result.status, 2, label);
    assert.match(result.stderr, /rust-coverage/, label);
    assert.match(result.stderr, /42/, label);
    assert.match(result.stderr, /download/, label);
  }
});

test("the gate exits 2 when given both --baseline and --baseline-artifact", () => {
  const dir = fixtureDir({ "summary.json": SUMMARY, "baseline.json": SUMMARY });
  const run = runGate([
    path.join(dir, "summary.json"),
    "--baseline",
    path.join(dir, "baseline.json"),
    "--baseline-artifact",
    "rust-coverage",
  ]);
  assert.equal(run.status, 2);
  assert.match(run.stderr, /Coverage gate input error:/);
  assert.match(run.stderr, /--baseline/);
});

test("the gate refuses a floor metric from the other format with exit 2", () => {
  const istanbulDir = fixtureDir({
    "summary.json": ISTANBUL_SUMMARY,
    "floor.json": { regions: 90 },
  });
  const istanbulRun = runGate([
    path.join(istanbulDir, "summary.json"),
    path.join(istanbulDir, "floor.json"),
  ]);
  assert.equal(istanbulRun.status, 2);
  assert.match(istanbulRun.stderr, /regions/);
  assert.match(istanbulRun.stderr, /istanbul\/v8/);

  const llvmDir = fixtureDir({
    "summary.json": SUMMARY,
    "floor.json": { statements: 90 },
  });
  const llvmRun = runGate([
    path.join(llvmDir, "summary.json"),
    path.join(llvmDir, "floor.json"),
  ]);
  assert.equal(llvmRun.status, 2);
  assert.match(llvmRun.stderr, /statements/);
  assert.match(llvmRun.stderr, /llvm-cov/);
});
