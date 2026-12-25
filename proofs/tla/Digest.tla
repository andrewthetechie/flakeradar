------------------------------- MODULE Digest -------------------------------
(* The weekly digest claim: crates/flakeradar-db/src/digest.rs
   claim_digest_slot and crates/flakeradar/src/digest.rs DigestShared::check.
   More than one server runs it at a time only while two believe they lead
   (ReportQueue.broken-no-processing-lock); the claim has to hold then too.

   Left out: several endpoints (each gets one POST, not retried), a schedule
   that differs between servers, a failed build (the slot stays claimed).
   PostNothing is the normal return of build_and_post for an empty digest
   (src/digest.rs: "a week in which nothing happened has nothing to send"):
   the slot stays claimed and nothing is sent, so ClaimedIsSent is a finding,
   not a pass, even without a crash. *)
EXTENDS Naturals

CONSTANTS Servers, Slots,   \* slots are numbers in time order
          MaxCrashes,
          AtomicClaim       \* one INSERT ... ON CONFLICT ... WHERE last < slot

VARIABLES last,    \* digest_state.last_sent_at
          pc, slot,
          sends,   \* posts per slot
          claimed, \* history: slots that were claimed
          crashes

vars == <<last, pc, slot, sends, claimed, crashes>>

Init ==
  /\ last = 0
  /\ pc = [s \in Servers |-> "idle"]
  /\ slot = [s \in Servers |-> 0]
  /\ sends = [n \in Slots |-> 0]
  /\ claimed = {} /\ crashes = 0

\* each server computes its slot from its own clock, which may lag
Wake(s, n) ==
  /\ pc[s] = "idle" /\ n >= slot[s]
  /\ slot' = [slot EXCEPT ![s] = n]
  /\ pc' = [pc EXCEPT ![s] = "check"]
  /\ UNCHANGED <<last, sends, claimed, crashes>>

Claim(s) ==
  /\ pc[s] = "check" /\ AtomicClaim
  /\ IF last < slot[s]
     THEN /\ last' = slot[s] /\ claimed' = claimed \cup {slot[s]}
          /\ pc' = [pc EXCEPT ![s] = "post"]
     ELSE pc' = [pc EXCEPT ![s] = "idle"] /\ UNCHANGED <<last, claimed>>
  /\ UNCHANGED <<slot, sends, crashes>>

\* the broken shape: read, then write
Read(s) ==
  /\ pc[s] = "check" /\ ~AtomicClaim
  /\ pc' = [pc EXCEPT ![s] = IF last < slot[s] THEN "write" ELSE "idle"]
  /\ UNCHANGED <<last, slot, sends, claimed, crashes>>
Write(s) ==
  /\ pc[s] = "write"
  /\ last' = slot[s] /\ claimed' = claimed \cup {slot[s]}
  /\ pc' = [pc EXCEPT ![s] = "post"]
  /\ UNCHANGED <<slot, sends, crashes>>

\* weekly_digest and WebhookSender::post, one attempt
Post(s) ==
  /\ pc[s] = "post"
  /\ sends' = [sends EXCEPT ![slot[s]] = @ + 1]
  /\ pc' = [pc EXCEPT ![s] = "idle"]
  /\ UNCHANGED <<last, slot, claimed, crashes>>

\* build_and_post returns without a POST: the digest is empty or failed to build.
PostNothing(s) ==
  /\ pc[s] = "post"
  /\ pc' = [pc EXCEPT ![s] = "idle"]
  /\ UNCHANGED <<last, slot, sends, claimed, crashes>>

Crash(s) ==
  /\ crashes < MaxCrashes /\ pc[s] # "idle"
  /\ crashes' = crashes + 1
  /\ pc' = [pc EXCEPT ![s] = "idle"]
  /\ UNCHANGED <<last, slot, sends, claimed>>

Next == \E s \in Servers :
  \/ \E n \in Slots : Wake(s, n)
  \/ Claim(s) \/ Read(s) \/ Write(s) \/ Post(s) \/ PostNothing(s) \/ Crash(s)

Spec == Init /\ [][Next]_vars

AtMostOnce == \A n \in Slots : sends[n] <= 1
\* a claimed slot is sent or somebody is still about to send it
ClaimedIsSent ==
  \A n \in claimed : sends[n] >= 1 \/ \E s \in Servers : pc[s] = "post" /\ slot[s] = n
=============================================================================
