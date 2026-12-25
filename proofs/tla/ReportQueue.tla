---------------------------- MODULE ReportQueue ----------------------------
(* The Report queue of ADR 0002 as the code runs it: two servers, the leader
   advisory lock, the transaction-scoped processing lock, the claim with
   FOR UPDATE SKIP LOCKED, and the two manual writes.
   Files: db = crates/flakeradar-db/src, srv = crates/flakeradar/src.

   The session lock alone no longer carries OneProcessor: a processing
   transaction holds `work` from the claim through commit, and a second leader
   defers while `work` is held. The session lock stays because it elects the
   leader that starts and stops the leader tasks, and a leader that lost its
   session drops leadership before it processes another Report.

   Left out: score contents and rescoring, duplicate detection at accept (the
   code documents it as best effort), pruning, Repo and Project deletes, the
   standby waits and retry backoff (no clocks), a crashed client whose session
   PostgreSQL has not yet noticed, and deferred constraint errors at COMMIT
   (the schema has none). A crash or lost connection is never caused by the
   content of one Report: MaxFaults bounds them.

   EveryReportEnds also assumes that try_lock, check and process_next always
   return, and that no session outside Servers holds either the processor lock
   (`lock`) or the processing transaction lock (`work`). The code warns about
   the session lock holder (worker.rs watch_held_lock) and waits; it does not
   end the stall, so a foreign holder of either key stalls the queue for real. *)
EXTENDS Naturals, FiniteSets

CONSTANTS Servers, Reports, Requests,
          MaxRetries,    \* settings.max_report_retries
          MaxFaults,     \* crashes, lost lock sessions and process_next errors
          MaxManual,     \* manual retry and dismiss requests
          UseAdvisoryLock, UseRowLock, AtomicCommit,  \* guards of the code
          UseLoadLock,   \* load_failed locks the Report row FOR UPDATE
          UseProcessingLock, \* process_next takes the transaction processing lock
          GuardedWrite,  \* NOT in the code: manual writes re-check "failed"
          SpendRetry,    \* requeue_report adds one to retry_count
          ReleaseOnError, \* release() unlocks the lock session after an error
          FailedGuard    \* load_failed refuses every status but failed

None == 0            \* no Report (ids start at 1)
Nobody == "nobody"   \* no lock holder, no request

VARIABLES status,   \* reports.status, "new" before accept, "gone" after delete
          retries,  \* reports.retry_count
          runs,     \* committed Runs (with their Executions) per Report
          lock,     \* holder of pg_try_advisory_lock in PostgreSQL
          work,     \* holder of pg_try_advisory_xact_lock of the processing transaction
          pc,       \* where each server's worker loop is
          claim,    \* the Report a server's open transaction claimed
          req,      \* a manual request between its load and its write
          faults, manual,
          dismissedUnfailed  \* history: a delete removed a Report that was not failed

vars == <<status, retries, runs, lock, work, pc, claim, req, faults, manual, dismissedUnfailed>>

Init ==
  /\ status = [r \in Reports |-> "new"]
  /\ retries = [r \in Reports |-> 0]
  /\ runs = [r \in Reports |-> 0]
  /\ lock = Nobody
  /\ work = Nobody
  /\ pc = [s \in Servers |-> "standby"]
  /\ claim = [s \in Servers |-> None]
  /\ req = [q \in Requests |-> <<Nobody, None>>]
  /\ faults = 0 /\ manual = 0 /\ dismissedUnfailed = FALSE

ClaimLocked(r) == \E s \in Servers : claim[s] = r
RequestLocked(r) == \E q \in Requests : req[q][2] = r
RowLocked(r) == ClaimLocked(r) \/ (UseLoadLock /\ RequestLocked(r))

\* accept_junit_report / accept_pipeline_report (db/report_intake.rs): one commit.
\* Ids are taken in order.
Accept(r) ==
  /\ status[r] = "new"
  /\ \A o \in Reports : o < r => status[o] # "new"
  /\ status' = [status EXCEPT ![r] = "pending"]
  /\ UNCHANGED <<retries, runs, lock, work, pc, claim, req, faults, manual, dismissedUnfailed>>

\* AdvisoryLock::try_lock (srv/worker/lock.rs), ReportWorker::run (srv/worker.rs)
TryLock(s) ==
  /\ pc[s] = "standby"
  /\ UseAdvisoryLock => lock = Nobody
  /\ lock' = IF lock = Nobody THEN s ELSE lock
  /\ pc' = [pc EXCEPT ![s] = "leader"]
  /\ UNCHANGED <<status, retries, runs, work, claim, req, faults, manual, dismissedUnfailed>>

\* AdvisoryLock::check: a session that no longer holds the lock drops leadership
Check(s) ==
  /\ pc[s] = "leader"
  /\ pc' = [pc EXCEPT ![s] = IF ~UseAdvisoryLock \/ lock = s THEN "checked" ELSE "standby"]
  /\ UNCHANGED <<status, retries, runs, lock, work, claim, req, faults, manual, dismissedUnfailed>>

\* claim_next_report (db/processing/intake.rs): one statement, lowest pending id,
\* skipping locked rows
Claimable(r) == status[r] = "pending" /\ (UseRowLock => ~RowLocked(r))

Claim(s) ==
  /\ pc[s] = "checked"
  /\ IF \E r \in Reports : Claimable(r)
     THEN IF UseProcessingLock /\ work # Nobody
          THEN /\ pc' = [pc EXCEPT ![s] = "leader"]
               /\ UNCHANGED <<claim, work>>
          ELSE LET r == CHOOSE r \in Reports :
                          Claimable(r) /\ \A o \in Reports : Claimable(o) => r <= o
               IN /\ claim' = [claim EXCEPT ![s] = r]
                  /\ pc' = [pc EXCEPT ![s] = "processing"]
                  /\ work' = IF UseProcessingLock THEN s ELSE work
     ELSE /\ pc' = [pc EXCEPT ![s] = "leader"]
          /\ UNCHANGED <<claim, work>>
  /\ UNCHANGED <<status, retries, runs, lock, req, faults, manual, dismissedUnfailed>>

Done(s) ==
  /\ claim' = [claim EXCEPT ![s] = None]
  /\ pc' = [pc EXCEPT ![s] = "leader"]
  /\ work' = IF work = s THEN Nobody ELSE work

\* process_next, success: finish_report and the COMMIT are one transaction.
\* With AtomicCommit = FALSE the Run commits first and the status later.
CommitOk(s) ==
  /\ pc[s] = "processing" /\ AtomicCommit
  /\ runs' = [runs EXCEPT ![claim[s]] = @ + 1]
  /\ status' = [status EXCEPT ![claim[s]] = "processed"]
  /\ Done(s)
  /\ UNCHANGED <<retries, lock, req, faults, manual, dismissedUnfailed>>

CommitRunOnly(s) ==
  /\ pc[s] = "processing" /\ ~AtomicCommit
  /\ runs' = [runs EXCEPT ![claim[s]] = @ + 1]
  /\ pc' = [pc EXCEPT ![s] = "marking"]
  /\ UNCHANGED <<status, retries, lock, work, claim, req, faults, manual, dismissedUnfailed>>

MarkProcessed(s) ==
  /\ pc[s] = "marking"
  /\ status' = [status EXCEPT ![claim[s]] = "processed"]
  /\ Done(s)
  /\ UNCHANGED <<retries, runs, lock, req, faults, manual, dismissedUnfailed>>

\* process_next, error arm: ROLLBACK TO SAVEPOINT, then requeue_report or
\* fail_report in the outer transaction
ProcessError(s, transient) ==
  /\ pc[s] = "processing"
  /\ LET r == claim[s] IN
       IF transient /\ retries[r] < MaxRetries
       THEN retries' = [retries EXCEPT ![r] = IF SpendRetry THEN @ + 1 ELSE @] /\ UNCHANGED status
       ELSE status' = [status EXCEPT ![r] = "failed"] /\ UNCHANGED retries
  /\ Done(s)
  /\ UNCHANGED <<runs, lock, req, faults, manual, dismissedUnfailed>>

\* process_next answers Err (claim, rollback or commit failed): PostgreSQL drops
\* the transaction, run() calls drop_leadership. No retry is spent.
CallError(s) ==
  /\ pc[s] \in {"processing", "checked", "marking"} /\ faults < MaxFaults
  /\ claim' = [claim EXCEPT ![s] = None]
  /\ pc' = [pc EXCEPT ![s] = "standby"]
  /\ lock' = IF ReleaseOnError /\ lock = s THEN Nobody ELSE lock
  /\ work' = IF work = s THEN Nobody ELSE work
  /\ faults' = faults + 1
  /\ UNCHANGED <<status, retries, runs, req, manual, dismissedUnfailed>>

\* The process dies anywhere; PostgreSQL ends its sessions. It restarts as standby.
Crash(s) ==
  /\ faults < MaxFaults
  /\ claim' = [claim EXCEPT ![s] = None]
  /\ pc' = [pc EXCEPT ![s] = "standby"]
  /\ lock' = IF lock = s THEN Nobody ELSE lock
  /\ work' = IF work = s THEN Nobody ELSE work
  /\ faults' = faults + 1
  /\ UNCHANGED <<status, retries, runs, req, manual, dismissedUnfailed>>

\* Only the dedicated lock connection dies; the pool connection that carries the
\* open transaction lives on (idle_session_timeout, pg_terminate_backend, a proxy).
LoseLockSession(s) ==
  /\ lock = s /\ faults < MaxFaults
  /\ lock' = Nobody
  /\ faults' = faults + 1
  /\ UNCHANGED <<status, retries, runs, work, pc, claim, req, manual, dismissedUnfailed>>

\* load_failed (db/report_intake.rs): SELECT ... WHERE status = 'failed' FOR
\* UPDATE OF reports, then an unlocked read separates NotFound, OutOfScope and
\* NotFailed when no Failed row is locked
ManualLoad(q, r, op) ==
  /\ req[q] = <<Nobody, None>> /\ manual < MaxManual
  /\ (FailedGuard => status[r] = "failed") /\ status[r] # "gone"
  /\ (UseLoadLock => ~RowLocked(r))
  /\ req' = [req EXCEPT ![q] = <<op, r>>]
  /\ manual' = manual + 1
  /\ UNCHANGED <<status, retries, runs, lock, work, pc, claim, faults, dismissedUnfailed>>

\* retry_failed_report: UPDATE every column WHERE id = r (write_report).
\* dismiss_failed_report: DELETE WHERE id = r. Both wait for a row lock and
\* neither names the status it expects.
ManualWrite(q) ==
  LET op == req[q][1]
      r == req[q][2]
  IN /\ op # Nobody /\ ~ClaimLocked(r)
     /\ IF status[r] = "gone" \/ (GuardedWrite /\ status[r] # "failed")
        THEN UNCHANGED <<status, retries, dismissedUnfailed>>
        ELSE IF op = "retry"
             THEN /\ status' = [status EXCEPT ![r] = "pending"]
                  /\ retries' = [retries EXCEPT ![r] = 0]
                  /\ UNCHANGED dismissedUnfailed
             ELSE /\ status' = [status EXCEPT ![r] = "gone"]
                  /\ dismissedUnfailed' = (dismissedUnfailed \/ status[r] # "failed")
                  /\ UNCHANGED retries
     /\ req' = [req EXCEPT ![q] = <<Nobody, None>>]
     /\ UNCHANGED <<runs, lock, work, pc, claim, faults, manual>>

Worker(s) == TryLock(s) \/ Check(s) \/ Claim(s) \/ CommitOk(s)
             \/ CommitRunOnly(s) \/ MarkProcessed(s)
             \/ \E t \in BOOLEAN : ProcessError(s, t)

Next ==
  \/ \E r \in Reports : Accept(r)
  \/ \E s \in Servers : Worker(s) \/ CallError(s) \/ Crash(s) \/ LoseLockSession(s)
  \/ \E q \in Requests, r \in Reports, op \in {"retry", "dismiss"} : ManualLoad(q, r, op)
  \/ \E q \in Requests : ManualWrite(q)

\* Fairness: each worker loop keeps running, and a standby that keeps seeing a
\* free lock takes it (strong, because the other server can take it in between).
Fairness ==
  \A s \in Servers :
    /\ SF_vars(TryLock(s))
    /\ WF_vars(Check(s)) /\ WF_vars(Claim(s))
    /\ WF_vars(CommitOk(s) \/ \E t \in BOOLEAN : ProcessError(s, t))
    /\ WF_vars(CommitRunOnly(s)) /\ WF_vars(MarkProcessed(s))

Spec == Init /\ [][Next]_vars /\ Fairness

NeverCountedTwice == \A r \in Reports : runs[r] <= 1
\* Accepted Reports only leave by a dismiss of a failed Report, and "processed"
\* means the Run exists.
NeverLost == /\ ~dismissedUnfailed
             /\ \A r \in Reports : status[r] = "processed" => runs[r] >= 1
OneProcessor == Cardinality({s \in Servers : claim[s] # None}) <= 1
EveryReportEnds ==
  \A r \in Reports : (status[r] = "pending") ~> (status[r] \in {"processed", "failed", "gone"})
=============================================================================
