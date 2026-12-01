# Test rescore: the score window, not the retained history (#20)

`EXPLAIN (ANALYZE, BUFFERS)` records for the window read that a Test rescore sends,
`test_window_rows_sql` in `crates/flakeradar-db/src/attribution.rs`.

## Why the read is shaped this way

Each arm of the `UNION` is a `LATERAL ... LIMIT` per Test, so it stops at the score window.
The overall arm walks `ix_exec_case_id` backward, and the Default-branch arm walks the same
index newest-first and joins each Execution to its Run until it has `score_window` Default
rows. The cost follows the window, not the retained history.

## The accepted worst case

Whether an Execution is on the Default branch lives in `test_runs`/`repos`, not on
`test_executions`, so no index can seek a Test's Default-branch Executions directly. A Test
with fewer than `score_window` Default-branch Executions in retention cannot fill the
Default-branch arm's `LIMIT`, so that arm walks all of the Test's Executions newest-first.
This worst case is accepted (issue #20): it applies only to Repos whose Default branch rarely
runs CI, and bounding it exactly would mean copying the Run's branch onto every Execution, a
new column and index on the largest table.

## The window read, measured

Measured on 2026-11-05, when the statement returned only the window's ids, with
`EXPLAIN (ANALYZE, BUFFERS)` on a fresh database migrated by the binary and seeded by SQL
(the seed is under "Seed for this measurement" below): Apple M4, macOS 26.6.2, PostgreSQL
17.11 in `postgres:17-alpine`, one warm run after `ANALYZE`.

| table | rows |
| --- | --- |
| `test_executions` | 100,000 |
| `test_runs` | 400 |
| `test_cases` | 500 (250 per Repo) |
| shape 1 (`acme/plentiful`) | 196 of 200 Runs on `main` |
| shape 2 (`acme/scarce`) | 3 of 200 Runs on `main` |

`score_window = 50`, one chunk of 250 Test ids per Repo.

| shape | chunk read | statement | execution time | plan |
| --- | --- | --- | --- | --- |
| 1, Defaults plentiful | 250 Tests x 200 Executions | window ids | 19.97 ms | one `Limit` per id over `Index Only Scan Backward using ix_exec_case_id` (250 loops), the Default-branch arm over `Index Scan Backward using ix_exec_case_id` plus `test_runs_pkey` |
| 2, Defaults scarce | the same, other Repo | window ids | the same plan shape and cost: every arm is capped by the `Limit`, so a Repo whose Default branch rarely runs pays the window, not its retained history | same |

Both arms stop at the window on
`ix_exec_case_id` (no sort of the retained history, no temp buffers), and `Limit` appears once
per id rather than once per chunk. The run read `shared hit=2,550` buffers and touched no
temp blocks: no arm spilled a sort.

The Job side is the same result; see `21-job-rescore-explain.md`.

### Seed for this measurement

```sql
INSERT INTO repos (id, name, created_at, default_branch) VALUES
  (1, 'acme/plentiful', now(), 'main'), (2, 'acme/scarce', now(), 'main');
INSERT INTO projects (id, repo_id, name, created_at) VALUES (1, 1, 'default', now()), (2, 2, 'default', now());
INSERT INTO test_cases (id, project_id, fingerprint, suite, classname, name, last_status, last_seen_at)
SELECT g, CASE WHEN g <= 250 THEN 1 ELSE 2 END, md5(g::text), 's', 'c', 'test_' || g, 'passed', now()
FROM generate_series(1, 500) AS g;
INSERT INTO test_runs (id, project_id, commit_sha, branch, ci_run_id, created_at, pipeline)
SELECT g, CASE WHEN g <= 200 THEN 1 ELSE 2 END, md5(g::text),
       CASE WHEN g <= 200 THEN (CASE WHEN g % 100 <= 2 THEN 'feat/x' ELSE 'main' END)
            ELSE (CASE WHEN g <= 3 THEN 'main' ELSE 'feat/x' END) END,
       g::text, now() - ((1000 - g) || ' hours')::interval, '.github/workflows/ci.yml'
FROM generate_series(1, 400) AS g;
INSERT INTO test_executions (test_case_id, test_run_id, status, duration, message, details, created_at, attempt)
SELECT t.id, r.id, CASE WHEN (t.id + r.id) % 16 = 0 THEN 'failed' ELSE 'passed' END, 0.1, '', '', r.created_at, 0
FROM test_cases t JOIN test_runs r ON r.project_id = t.project_id;
ANALYZE;
```

The plan is read with the 250 ids of one Repo bound as `$1`/`$3` and `50` as `$2`/`$4`.

## One read of each Execution

Measured on 2026-11-29, the window read that returned only the window's ids - after which the
chunk fetch read every picked Execution again from `test_executions` by primary key - against
`test_window_rows_sql`, whose arms return the columns the rescore reads, so the second fetch
is gone and the rows each statement answered were identical.

The machine is PostgreSQL 17 (`postgres:17-alpine`) with 128 MB `shared_buffers` and a warm
cache, on a 10-core laptop, seeded with 2,284,000 Executions in three Repos whose
Default-branch shares are 32%, 44% and 0% (the seed is under "Seed" below). One chunk per
Repo, Test ids 1-1000, 9001-10000 and 15701-16700, with `score_window = 50`. Every chunk was
planned under both `plan_cache_mode` values, `force_custom_plan` and `force_generic_plan`;
times are the median of 5 `EXPLAIN (ANALYZE, BUFFERS)` runs, and buffers are the `shared hit`
of the top plan node.

| Repo shape (Default share), rows | plan | buffers before | buffers after | ms before | ms after |
| --- | --- | --- | --- | --- | --- |
| 32%, 84,000 | custom | 570,273 | 234,276 | 579 | 497 |
| 32%, 84,000 | generic | 1,288,485 | 700,498 | 438 | 304 |
| 44%, 53,000 | custom | 323,041 | 111,044 | 419 | 387 |
| 44%, 53,000 | generic | 648,244 | 277,257 | 226 | 150 |
| 0%, 50,000 | custom | 311,041 | 111,044 | 400 | 364 |
| 0%, 50,000 | generic | 627,243 | 277,256 | 212 | 136 |

The three measured chunks answered the same rows as the statement they replace: one read
instead of two, not a different window.

These local timings do not explain the 12-16 s the live instance logged for a chunk of this
read (the report is in issue #327), so the remaining time is not a property of the query
shape measured here.

### Seed

Run on a freshly migrated database, before either statement was planned:

```sql
SELECT setseed(0.42);
INSERT INTO repos(id,name,created_at,default_branch) VALUES (1,'a/one',now(),'main'),(2,'a/two',now(),'main'),(3,'a/three',now(),'main');
INSERT INTO projects(id,repo_id,name,created_at) VALUES (1,1,'p0',now()),(2,1,'p1',now()),(3,1,'p2',now()),(4,2,'p0',now()),(5,2,'p1',now()),(6,3,'p0',now()),(7,3,'p1',now());
-- tests per project: first id, count
CREATE TEMP TABLE tp(project_id int, first int, n int, runs int, main_share float);
INSERT INTO tp VALUES (1,1,3000,178,0.32),(2,3001,3000,178,0.32),(3,6001,3000,178,0.32),(4,9001,3350,55,0.44),(5,12351,3350,55,0.44),(6,15701,2850,55,0.0),(7,18551,2850,55,0.0);
INSERT INTO test_cases(id,project_id,fingerprint,name,last_seen_at,first_seen_at)
 SELECT g, tp.project_id, md5(g::text), 'test_'||g, now(), now() FROM tp, generate_series(tp.first, tp.first+tp.n-1) g;
CREATE TEMP TABLE r AS
 SELECT row_number() OVER (ORDER BY random()) AS id, tp.project_id, tp.first, tp.n,
        tp.main_share
   FROM tp, generate_series(1,tp.runs) k;
INSERT INTO test_runs(id,project_id,commit_sha,branch,created_at)
 SELECT id, project_id, md5(id::text), CASE WHEN ('x'||substr(md5('b'||id::text),1,6))::bit(24)::int % 100 < round(main_share*100) THEN 'main' ELSE 'feat/'||(id % 50) END, now() FROM r ORDER BY id;
INSERT INTO test_executions(test_case_id,test_run_id,status,duration,created_at)
 SELECT g, r.id, CASE WHEN random() < 0.0001 THEN 'failed' ELSE 'passed' END, 0.1, now()
   FROM r, generate_series(r.first, r.first+r.n-1) g ORDER BY r.id, g;
VACUUM ANALYZE;
```

The plan is read with the chunk's Test ids bound as `$1`/`$3` and `50` as `$2`/`$4`.
