------------------------------- MODULE ApiToken ------------------------------
(* One API token under concurrent rotate and revoke.
   crates/flakeradar-db/src/auth.rs, at READ COMMITTED.
   until[s] is the time left on secret s, in ticks: NoEnd (-1) is
   valid_until IS NULL, 0 is ended, a positive number is still live. A rotate
   ends every secret it sees at the sooner of the end it had and now + overlap
   (LEAST, auth.rs rotate_token). Expire is one tick of the clock.

   Left out: expires_at of the token, scope edits (update_token), last_used_at,
   deletion. A revoked token resolves no secret because the WHERE clause of
   resolve_token says so (auth.rs resolve_token); no statement writes
   revoked_at = NULL, so nothing here can show that, and no property claims it.
   API tokens belong to no User, so disabling a User leaves them alone. *)
EXTENDS Naturals

CONSTANTS Admins,
          MaxSecrets,
          MaxOverlap,  \* overlap_seconds, in ticks
          LockToken,   \* load_token_locked's FOR UPDATE
          Least,       \* LEAST(valid_until, $2) in rotate_token
          SkipEnded    \* `AND (valid_until IS NULL OR valid_until > $2)`

Nobody == "nobody"
NoEnd == 0 - 1      \* valid_until IS NULL
Secrets == 1..MaxSecrets
Idle == [pc |-> "idle", op |-> "none", overlap |-> 0, seen |-> {}]

VARIABLES revoked,  \* api_tokens.revoked_at
          count,    \* secrets inserted and committed
          until,    \* time left per secret
          lock, a   \* row lock holder; each admin request

vars == <<revoked, count, until, lock, a>>

Init ==
  /\ revoked = FALSE /\ count = 1 /\ until = [s \in Secrets |-> NoEnd]
  /\ lock = Nobody /\ a = [q \in Admins |-> Idle]

\* A secret with an end time that has not passed.
Live(s) == until[s] > 0
\* rotate_token's SET valid_until for a secret with `v` left and overlap `o`.
Sooner(v, o) ==
  IF ~Least THEN o
  ELSE IF v < 0 THEN o
  ELSE IF v < o THEN v ELSE o

\* rotate_token / revoke_token: load_token_locked
Lock(q, op, overlap) ==
  /\ a[q].pc = "idle" /\ overlap \in 0..MaxOverlap
  /\ IF op = "rotate" /\ (revoked \/ count >= MaxSecrets)
     THEN UNCHANGED <<a, lock>>                  \* Conflict: rolled back
     ELSE /\ LockToken => lock = Nobody
          /\ lock' = IF LockToken THEN q ELSE lock
          /\ a' = [a EXCEPT ![q] = [pc |-> "update", op |-> op, overlap |-> overlap, seen |-> {}]]
  /\ UNCHANGED <<revoked, count, until>>

\* The UPDATE of valid_until sees the secrets committed when it runs.
Update(q) ==
  /\ a[q].pc = "update"
  /\ a' = [a EXCEPT ![q].pc = "commit", ![q].seen = 1..count]
  /\ UNCHANGED <<revoked, count, until, lock>>

\* The UPDATE, the INSERT of the new secret and COMMIT, one transaction.
Commit(q) ==
  /\ a[q].pc = "commit"
  /\ IF a[q].op = "revoke"
     THEN revoked' = TRUE /\ UNCHANGED <<count, until>>
     ELSE /\ count < MaxSecrets
          /\ count' = count + 1
          /\ until' = [s \in Secrets |->
               IF s \in a[q].seen /\ (SkipEnded => until[s] # 0)
               THEN Sooner(until[s], a[q].overlap)
               ELSE IF s = count + 1 THEN NoEnd ELSE until[s]]
          /\ UNCHANGED revoked
  /\ a' = [a EXCEPT ![q] = Idle]
  /\ lock' = IF lock = q THEN Nobody ELSE lock

\* One tick of the clock: every dated secret is one tick nearer its end.
Expire ==
  /\ \E s \in Secrets : Live(s)
  /\ until' = [s \in Secrets |-> IF Live(s) THEN until[s] - 1 ELSE until[s]]
  /\ UNCHANGED <<revoked, count, lock, a>>

Next == \/ Expire
        \/ \E q \in Admins : Update(q) \/ Commit(q)
              \/ \E op \in {"rotate", "revoke"}, o \in 0..MaxOverlap : Lock(q, op, o)
Spec == Init /\ [][Next]_vars

\* After rotations only the newest secret has no end time.
OnlyNewestOpen == \A s \in 1..count : until[s] < 0 => s = count
\* The end a secret was given never moves later (LEAST).
EndNeverMovesLater ==
  [][\A s \in Secrets : until[s] >= 0 => (until'[s] >= 0 /\ until'[s] <= until[s])]_vars
\* An ended secret stays ended (SkipEnded, or LEAST alone).
EndedStaysEnded == [][\A s \in Secrets : until[s] = 0 => until'[s] = 0]_vars
=============================================================================
