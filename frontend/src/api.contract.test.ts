// The contract between the Rust answers and the hand-written TypeScript wire shapes:
// for every answer interface of `api.ts`, the property names must equal the `properties`
// keys of its schema in the recorded document (`openapi.json`, written by
// `crates/flakeradar/tests/contract.rs`). Names only: property types are not compared, and
// the TypeScript stays hand-written.
import { describe, expect, it } from "vitest";
import * as ts from "typescript";
import openapiRaw from "../openapi.json?raw";
import apiSource from "./api.ts?raw";

/** One row of the interface-to-schema table. */
interface Row {
  interface: string;
  schema: string;
}

/**
 * Every answer interface of `api.ts` and the component schema it mirrors. The schema
 * names are the Rust `pub struct` names of `crates/flakeradar-core/src/dto/answers.rs`:
 * none of them carries `schema_as`.
 */
const ANSWERS: ReadonlyArray<Row> = [
  { interface: "Issue", schema: "IssueOut" },
  { interface: "TestCase", schema: "TestOut" },
  { interface: "Job", schema: "JobOut" },
  { interface: "TestPage", schema: "TestPage" },
  { interface: "JobPage", schema: "JobPage" },
  { interface: "ScorePoint", schema: "ScorePointOut" },
  { interface: "Location", schema: "LocationOut" },
  { interface: "ProjectInfo", schema: "ProjectOut" },
  { interface: "RepoInfo", schema: "RepoOut" },
  { interface: "Execution", schema: "ExecutionOut" },
  { interface: "History", schema: "HistoryOut" },
  { interface: "TestJobLink", schema: "TestJobLinkOut" },
  { interface: "Summary", schema: "SummaryOut" },
  { interface: "JobSummary", schema: "JobSummaryOut" },
  { interface: "ExplainingTest", schema: "ExplainingTestOut" },
  { interface: "ExplainingJob", schema: "ExplainingJobOut" },
  { interface: "JobExecution", schema: "JobExecutionOut" },
  { interface: "RunnerStat", schema: "RunnerStatOut" },
  { interface: "JobHistory", schema: "JobHistoryOut" },
  { interface: "ReportInfo", schema: "ReportOut" },
  { interface: "ReportSummary", schema: "ReportSummaryOut" },
  { interface: "ReportCounts", schema: "ReportCountsOut" },
  { interface: "CiRunTestFailure", schema: "CiRunTestFailureOut" },
  { interface: "CiRunFailedJob", schema: "CiRunFailedJobOut" },
  { interface: "CiRunFailures", schema: "CiRunFailuresOut" },
];

/** Query and helper shapes declared in `api.ts` that are never served as answers. */
const NON_ANSWERS = ["Scope", "TestQuery", "JobQuery", "LatestWins"];

interface Component {
  properties?: Record<string, unknown>;
}

const served: { components: { schemas: Record<string, Component> } } = JSON.parse(openapiRaw);

/**
 * The exported interfaces of a TypeScript source, each with the names of its
 * declared properties, quoted (`"wire_name": string`) as well as plain. No interface of
 * the table extends another (`TestQuery extends Scope` is the only `extends` in the file,
 * and it is not an answer), so a member walk without a heritage clause is enough.
 */
function interfaces(text: string): Map<string, string[]> {
  const sourceFile = ts.createSourceFile(
    "api.ts",
    text,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TS,
  );
  const declared = new Map<string, string[]>();
  for (const statement of sourceFile.statements) {
    if (!ts.isInterfaceDeclaration(statement)) continue;
    const exported = ts
      .getModifiers(statement)
      ?.some((modifier) => modifier.kind === ts.SyntaxKind.ExportKeyword);
    if (!exported) continue;
    const props: string[] = [];
    for (const member of statement.members) {
      const name = ts.isPropertySignature(member) ? member.name : undefined;
      if (
        name &&
        (ts.isIdentifier(name) || ts.isStringLiteral(name) || ts.isNumericLiteral(name))
      ) {
        props.push(name.text);
      }
    }
    declared.set(statement.name.text, props);
  }
  return declared;
}

/** The property names of a schema, failing by name when the schema is absent. */
function schemaProperties(schema: string): string[] {
  const component = served.components.schemas[schema];
  expect(component, `schema ${schema} is missing from the document`).toBeDefined();
  const properties = component?.properties;
  expect(properties, `schema ${schema} has no properties`).toBeDefined();
  return Object.keys(properties ?? {});
}

/** The exported properties of an interface, failing by name when it is absent. */
function interfaceProperties(declared: Map<string, string[]>, name: string): string[] {
  const props = declared.get(name);
  expect(props, `interface ${name} is missing from api.ts`).toBeDefined();
  return props ?? [];
}

/**
 * Throws when the two name sets differ, naming the interface and both diffs. Returns
 * nothing when they are the same set.
 */
function compare(name: string, declared: string[], servedNames: string[]): void {
  const missing = servedNames.filter((prop) => !declared.includes(prop)).sort();
  const extra = declared.filter((prop) => !servedNames.includes(prop)).sort();
  if (missing.length > 0 || extra.length > 0) {
    throw new Error(
      `${name}: missing from TypeScript: [${missing.join(", ")}]; extra in TypeScript: [${extra.join(", ")}]`,
    );
  }
}

const apiInterfaces = interfaces(apiSource);

describe("the api.ts interfaces match the recorded OpenAPI document", () => {
  it.each(ANSWERS)("$interface matches $schema", ({ interface: name, schema }) => {
    const declared = interfaceProperties(apiInterfaces, name);
    expect(() => compare(name, declared, schemaProperties(schema))).not.toThrow();
  });

  it("every exported interface of api.ts is classified", () => {
    const claimed = [...ANSWERS.map((row) => row.interface), ...NON_ANSWERS];
    const names = [...apiInterfaces.keys()];
    const unclassified = names.filter((name) => !claimed.includes(name)).sort();
    const unknown = claimed.filter((name) => !names.includes(name)).sort();
    expect(
      unclassified,
      `exported interfaces in neither the table nor the non-answer list: [${unclassified.join(", ")}]`,
    ).toEqual([]);
    expect(
      unknown,
      `names in the table or the non-answer list without an exported interface: [${unknown.join(", ")}]`,
    ).toEqual([]);
  });

  it("a quoted property name is the name it quotes", () => {
    const real = interfaceProperties(apiInterfaces, "TestCase");
    const [quotedReal, quotedExtra] = ["first_seen_at", "not_in_the_document"];
    // The real interface, declared entirely with quoted names, plus one property the
    // document never serves: the quoted extra must be seen as a mismatch, and the quoted
    // real one must still be seen as its name.
    const text = `export interface TestCase {\n${[
      ...real.filter((prop) => prop !== quotedReal),
      quotedReal,
      quotedExtra,
    ]
      .map((prop) => `  "${prop}": unknown;`)
      .join("\n")}\n}\n`;
    const declared = interfaceProperties(interfaces(text), "TestCase");
    expect(declared).toContain(quotedReal);
    expect(declared).toContain(quotedExtra);
    const servedNames = schemaProperties("TestOut");
    const run = () => compare("TestCase", declared, servedNames);
    expect(run).toThrow(quotedExtra);
    expect(run).not.toThrow(quotedReal);
  });

  it("a synthetic interface without one property fails the comparison", () => {
    const real = interfaceProperties(apiInterfaces, "TestCase");
    const dropped = "first_seen_at";
    const invented = "not_in_the_document";
    // A copy of the real interface, as source text, with one property removed and one
    // the document never serves added: both diffs must appear in the message.
    const copy = interfaces(
      `export interface TestCase {\n${[...real.filter((prop) => prop !== dropped), invented]
        .map((prop) => `  ${prop}: unknown;`)
        .join("\n")}\n}\n`,
    );
    const declared = interfaceProperties(copy, "TestCase");
    expect(declared).not.toContain(dropped);
    const servedNames = schemaProperties("TestOut");
    expect(servedNames).toContain(dropped);
    const run = () => compare("TestCase", declared, servedNames);
    expect(run).toThrow(/TestCase/);
    expect(run).toThrow(dropped);
    expect(run).toThrow(invented);
  });
});
