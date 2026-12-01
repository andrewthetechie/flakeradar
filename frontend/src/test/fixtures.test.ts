// The row builders' own test: it pins that each answers every property of its
// interface (33 for TestCase, 21 for Job) and that an override wins.
import { describe, expect, it } from "vitest";
import { aJob, aTest } from "./fixtures";

describe("row fixtures", () => {
  it("aTest answers all 33 properties of TestCase", () => {
    expect(Object.keys(aTest()).length).toBe(33);
  });

  it("aTest applies an override over the neutral value", () => {
    const test = aTest({ name: "x" });
    expect(test.name).toBe("x");
    expect(test.flakiness_score).toBe(0);
  });

  it("aJob answers all 21 properties of Job", () => {
    expect(Object.keys(aJob()).length).toBe(21);
  });

  it("aJob applies an override over the neutral value", () => {
    const job = aJob({ name: "x" });
    expect(job.name).toBe("x");
    expect(job.clean_streak).toBe(0);
  });
});
