------------------------------- MODULE Filing -------------------------------
(* Issue filing and the sync of linked issues.
   srv = crates/flakeradar/src, db = crates/flakeradar-db/src.
   Filers are TrackerWorker tasks. There is one while the Report processor lock
   holds; a second models a new leader after a lost lock session (ReportQueue).
   There is no claim column: nothing marks a candidate as being filed.

   Fail covers three crashes: before the create call, while it is in flight
   (the forge may have made the Issue, and a keyed plugin remembers it), and
   after it answered but before the link was stored.

   HumanLink is a first link, or a replace (link_issue with replace = true,
   which issue_links.rs check_conflict otherwise refuses). A replace leaves the
   old Issue open by the person's choice, so NoDoubleIssue is checked with
   Replace = FALSE only.

   EveryCandidateLinked assumes the forge always answers and that no rate
   limit stops a batch; the code stops a batch on a rate limit and files that
   Test again only when a later Report touches it. Left out: reopening,
   comments, rate limits and verdicts, admin deletes of the row or Tracker,
   more than one Tracker. The plugin is assumed to honour its idempotency key;
   the built-in clients send none. *)
EXTENDS Naturals, FiniteSets

CONSTANTS Tests, Filers,
          MaxFaults,    \* crashes, lost responses, failed link commits
          MaxHuman,     \* links a person or MCP client writes
          MaxCloses,    \* issues closed on the forge
          Keyed,        \* requires_idempotency_key (a plugin Tracker)
          KeyFirst,     \* the key is stored before the forge call
          KeepLive,     \* store_filed_link's ON CONFLICT ... WHERE state='closed'
          GuardSync,    \* record_check's guard on Tracker and issue id
          Recheck,      \* NOT in the code: re-read the gate before each create
          Replace,      \* link_issue with replace = true
          FilerKeepsRunning \* the filer takes the next candidate (WF Pick)

None == 0
Nokey == 0
Issues == 1..6

VARIABLES link,    \* the live Issue link of a Test, or None
          next,    \* next issue number on the forge
          filed,   \* issues the filer created per Test
          byKey,   \* the forge's answer per idempotency key
          key,     \* tracker_write_keys row per Test
          keys,    \* next fresh key
          f,       \* filer state
          closed,  \* closed on the forge
          sync,    \* the link a sync pass read: <<test, issue>>
          faults, humans,
          lost,    \* history: a create for the Test whose link was never stored
          clobbered, wrongClear,
          startedLinked  \* history: filing began for an already linked Test

vars == <<link, next, filed, byKey, key, keys, f, closed, sync, faults, humans, lost, clobbered, wrongClear, startedLinked>>
Idle == [pc |-> "idle", batch |-> {}, t |-> None, issue |-> None, key |-> Nokey]
Stall == "stall"   \* the filer sits between two candidates and makes no step

Init ==
  /\ link = [t \in Tests |-> None] /\ next = 1
  /\ filed = [t \in Tests |-> {}] /\ byKey = [k \in Issues |-> None]
  /\ key = [t \in Tests |-> Nokey] /\ keys = 1
  /\ f = [x \in Filers |-> Idle] /\ closed = {} /\ sync = <<None, None>>
  /\ faults = 0 /\ humans = 0 /\ lost = {} /\ clobbered = FALSE /\ wrongClear = FALSE
  /\ startedLinked = FALSE

\* trackers/filing.rs requests -> db/filing.rs test_candidates: one read of
\* every candidate of the batch, gated on "no link that is not closed"
ReadBatch(x) ==
  LET cands == {t \in Tests : link[t] = None} IN
  /\ f[x].pc = "idle" /\ cands # {}
  /\ f' = [f EXCEPT ![x] = [Idle EXCEPT !.pc = "pick", !.batch = cands]]
  /\ UNCHANGED <<link, next, filed, byKey, key, keys, closed, sync, faults, humans, lost, clobbered, wrongClear, startedLinked>>

\* file_batch takes the next candidate; create_write_key -> key_for, autocommit
PickStep(x) ==
  /\ f[x].pc = "pick"
  /\ IF f[x].batch = {}
     THEN f' = [f EXCEPT ![x] = Idle] /\ UNCHANGED <<key, keys, startedLinked>>
     ELSE \E t \in f[x].batch :
            LET rest == f[x].batch \ {t} IN
            IF Recheck /\ link[t] # None
            THEN f' = [f EXCEPT ![x].batch = rest] /\ UNCHANGED <<key, keys, startedLinked>>
            ELSE /\ keys < 6
                 /\ startedLinked' = (startedLinked \/ link[t] # None)
                 /\ LET k == IF ~Keyed THEN Nokey
                             ELSE IF key[t] # Nokey THEN key[t] ELSE keys
                    IN /\ f' = [f EXCEPT ![x] = [pc |-> "call", batch |-> rest, t |-> t,
                                                  issue |-> None, key |-> k]]
                       /\ key' = IF Keyed /\ KeyFirst THEN [key EXCEPT ![t] = k] ELSE key
                       /\ keys' = IF Keyed /\ k = keys THEN keys + 1 ELSE keys
  /\ UNCHANGED <<link, next, filed, byKey, closed, sync, faults, humans, lost, clobbered, wrongClear>>

Unstall(x) ==
  /\ f[x].pc = Stall /\ f[x].batch # {}
  /\ f' = [f EXCEPT ![x].pc = "pick"]
  /\ UNCHANGED <<link, next, filed, byKey, key, keys, closed, sync, faults, humans, lost, clobbered, wrongClear, startedLinked>>

Pick(x) == PickStep(x) \/ (~FilerKeepsRunning /\ f[x].pc = "pick" /\ f' = [f EXCEPT ![x].pc = Stall] /\ UNCHANGED <<link, next, filed, byKey, key, keys, closed, sync, faults, humans, lost, clobbered, wrongClear, startedLinked>>)
\* create_call. `answered` = FALSE: the forge made the issue and the response
\* was lost (a timeout), which the code reads as Unreachable.
Create(x, answered) ==
  LET t == f[x].t
      k == f[x].key
      known == k # Nokey /\ byKey[k] # None
      i == IF known THEN byKey[k] ELSE next
  IN /\ f[x].pc = "call" /\ i \in Issues
     /\ next' = IF known THEN next ELSE next + 1
     /\ filed' = [filed EXCEPT ![t] = @ \cup {i}]
     /\ byKey' = IF k = Nokey THEN byKey ELSE [byKey EXCEPT ![k] = i]
     /\ IF answered
        THEN f' = [f EXCEPT ![x].pc = "store", ![x].issue = i] /\ UNCHANGED <<faults, lost>>
        ELSE /\ faults < MaxFaults /\ faults' = faults + 1 /\ lost' = lost \cup {t}
             /\ f' = [f EXCEPT ![x] = Idle]
     /\ UNCHANGED <<link, key, keys, closed, sync, humans, clobbered, wrongClear, startedLinked>>

\* commit_filed_link: store_filed_link and clear_matching, one transaction
Store(x) ==
  LET t == f[x].t IN
  /\ f[x].pc = "store"
  /\ IF link[t] = None \/ ~KeepLive
     THEN /\ link' = [link EXCEPT ![t] = f[x].issue]
          /\ clobbered' = (clobbered \/ link[t] \notin {None, f[x].issue})
     ELSE UNCHANGED <<link, clobbered>>      \* AlreadyLinked: the issue stays open
  /\ key' = IF key[t] = f[x].key THEN [key EXCEPT ![t] = Nokey] ELSE key
  /\ f' = [f EXCEPT ![x].pc = "pick"]
  /\ UNCHANGED <<next, filed, byKey, keys, closed, sync, faults, humans, lost, wrongClear, startedLinked>>

\* A crash, or FiledLink::StoreFailed: the batch is gone
Fail(x) ==
  /\ f[x].pc # "idle" /\ faults < MaxFaults
  /\ faults' = faults + 1
  /\ IF f[x].pc = "call"
     THEN LET k == f[x].key
              known == k # Nokey /\ byKey[k] # None
              made ==            \* the forge made the Issue; a known key answers the old one
            /\ ~known /\ next \in Issues /\ next' = next + 1
            /\ filed' = [filed EXCEPT ![f[x].t] = @ \cup {next}]
            /\ byKey' = IF k = Nokey THEN byKey ELSE [byKey EXCEPT ![k] = next]
            /\ lost' = lost \cup {f[x].t}
              notMade ==
            /\ UNCHANGED <<next, filed, byKey, lost>>
          IN made \/ notMade
     ELSE /\ lost' = IF f[x].pc = "store" THEN lost \cup {f[x].t} ELSE lost
          /\ UNCHANGED <<next, filed, byKey>>
  /\ f' = [f EXCEPT ![x] = Idle]
  /\ UNCHANGED <<link, key, keys, closed, sync, humans, clobbered, wrongClear, startedLinked>>

\* db/issue_links.rs link_issue (REST and MCP)
HumanLink(t) ==
  /\ humans < MaxHuman /\ next \in Issues
  /\ (link[t] = None \/ Replace)
  /\ link' = [link EXCEPT ![t] = next] /\ next' = next + 1 /\ humans' = humans + 1
  /\ UNCHANGED <<filed, byKey, key, keys, f, closed, sync, faults, lost, clobbered, wrongClear, startedLinked>>

Close(i) ==
  /\ i < next /\ i \notin closed /\ Cardinality(closed) < MaxCloses
  /\ closed' = closed \cup {i}
  /\ UNCHANGED <<link, next, filed, byKey, key, keys, f, sync, faults, humans, lost, clobbered, wrongClear, startedLinked>>

\* trackers/sync.rs reads linked rows, asks the forge, then record_check
SyncRead(t) ==
  /\ sync = <<None, None>> /\ link[t] # None
  /\ sync' = <<t, link[t]>>
  /\ UNCHANGED <<link, next, filed, byKey, key, keys, f, closed, faults, humans, lost, clobbered, wrongClear, startedLinked>>
SyncApply ==
  LET t == sync[1]
      i == sync[2]
  IN /\ t # None
     /\ IF i \in closed /\ link[t] # None /\ (GuardSync => link[t] = i)
        THEN /\ link' = [link EXCEPT ![t] = None]
             /\ wrongClear' = (wrongClear \/ link[t] \notin closed)
        ELSE UNCHANGED <<link, wrongClear>>
     /\ sync' = <<None, None>>
     /\ UNCHANGED <<next, filed, byKey, key, keys, f, closed, faults, humans, lost, clobbered, startedLinked>>

Next ==
  \/ \E x \in Filers : ReadBatch(x) \/ Pick(x) \/ Unstall(x) \/ Store(x) \/ Fail(x)
        \/ \E a \in BOOLEAN : Create(x, a)
  \/ \E t \in Tests : HumanLink(t) \/ SyncRead(t)
  \/ \E i \in Issues : Close(i)
  \/ SyncApply

\* A later Report keeps touching an unlinked Test, so the filer reads again.
Spec == Init /\ [][Next]_vars
        /\ \A x \in Filers : WF_vars(ReadBatch(x)) /\ WF_vars(Pick(x)) /\ WF_vars(Unstall(x))
                             /\ WF_vars(Create(x, TRUE)) /\ WF_vars(Store(x))

OpenFor(t) == (filed[t] \cup (IF link[t] = None THEN {} ELSE {link[t]})) \ closed
\* at most one open issue per Test, counting a person's link
NoDoubleIssue == \A t \in Tests : Cardinality(OpenFor(t)) <= 1
\* at most one open issue created by the filer
FilerFilesOnce == \A t \in Tests : Cardinality(filed[t] \ closed) <= 1
\* and when it is more than one, a create went unrecorded first
DuplicateOnlyAfterLoss == \A t \in Tests : Cardinality(filed[t] \ closed) > 1 => t \in lost
NeverFilesLinked == ~startedLinked
LiveLinkKept == ~clobbered
SyncClearsOnlyClosed == ~wrongClear
\* meaningful with MaxCloses = 0: every Test ends up linked
EveryCandidateLinked == \A t \in Tests : <>(link[t] # None)
=============================================================================
