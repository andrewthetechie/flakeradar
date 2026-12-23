# Reports are refused or fail

A report can be **refused** at upload, so FlakeRadar does not store it. An
accepted report can **fail** later, when FlakeRadar processes it.

## Symptom

- A CI upload step gets a status other than `202`.
- The dashboard header shows a count of failed reports.

## Confirm

Set a token with a Scope that covers the Repo. Retry and delete need `write`
access.

```bash
read -rsp 'Token secret: ' FLAKERADAR_TOKEN; export FLAKERADAR_TOKEN; echo
curl -sS -H "X-API-Key: $FLAKERADAR_TOKEN" http://127.0.0.1:8000/api/reports/summary
curl -sS -H "X-API-Key: $FLAKERADAR_TOKEN" "http://127.0.0.1:8000/api/reports?status=failed"
```

The `error` field of a failed report gives the cause.

## A refused upload

Read the `detail` field of the answer.

| Status and `detail` | Fix |
|---|---|
| `401`, `Authentication required` | The token is missing, wrong, expired or revoked. [Create or rotate a token](../access.md#api-tokens). |
| `403`, `This credential does not cover that Repo.` | Add the Repo to the token's Scope, or use the token for that Repo. |
| `403`, `Forbidden` | The token has `read` access. Use a `write` token. |
| `400`, `Empty report body` | The CI step sent no file. Check the path of the JUnit XML. |
| `413`, `Report exceeds 20 MB limit` | Split the test run, or remove captured output from the XML. |
| `422`, `Not a valid JUnit XML report` | The file is not JUnit XML, or it is cut off. Correct the file that your test runner writes. |
| `422`, a list of fields | A query parameter is missing or wrong. `loc` names it. See [Ingest](../api.md#ingest). |
| `400`, `Not a valid JUnit XML report: testcase time` | A `<testcase>` has a `time` that is not a number. | Correct the file that your test runner writes. |

After you fix the cause, run the CI job again. The server has no copy of a
refused report.

## A failed report

| `error` starts with | Cause | Fix |
|---|---|---|
| `OperationalError` | A temporary database error. FlakeRadar already tried again. | Repair the database, then retry. |
| `DBAPIError` or `DataError` | The database refused a value. | Read the server log. Retry after an upgrade or a correction, or delete the report. |
| `ParseError` or `ValidationError` | A stored report body that this server cannot read, for example one written by another version. | Retry after an upgrade, or delete the report. |
| `RuntimeError` | A parser run did not finish. | Retry the report. |

Retry one report. Replace `ID`:

```bash
curl -sS -X POST -H "X-API-Key: $FLAKERADAR_TOKEN" http://127.0.0.1:8000/api/reports/ID/retry
```

Delete one report that can never succeed:

```bash
curl -sS -X DELETE -H "X-API-Key: $FLAKERADAR_TOKEN" http://127.0.0.1:8000/api/reports/ID
```

These commands are the same for Docker Compose and for a release binary.

## Check that it worked

```bash
curl -sS -H "X-API-Key: $FLAKERADAR_TOKEN" http://127.0.0.1:8000/api/reports/ID
```

Right after the retry the report is `pending`. It turns `processed` once the
processor handled it, or `failed` again. The summary shows fewer failed
reports once it is processed.

## Explanation

FlakeRadar keeps failed reports until a person retries or deletes them. See
`FLAKERADAR_FAILED_REPORT_RETENTION_DAYS` in
[Settings](../configuration.md#settings).
