------------------------------ MODULE LoginLink ------------------------------
(* One single-use login link finished by concurrent provider logins, while an
   admin withdraws it. db = crates/flakeradar-db/src, READ COMMITTED.
   Cancel is the DELETE of an unused link (link.rs create and cancel_unused);
   the model has no action that issues a new link after Init, so "a new one
   replaces it" is not modeled, only "the old one never signs in after".
   Left out: expiry, the provider checks, and the User row lock of the login
   transaction (the model shows the link's own guards are enough). *)
EXTENDS Naturals

CONSTANTS Requests,
          LockRow,   \* link::claim's FOR UPDATE
          CheckMark  \* mark_used's `AND used_at IS NULL`

Nobody == "nobody"
VARIABLES used, present, lock, r, wins
vars == <<used, present, lock, r, wins>>

Init == used = FALSE /\ present = TRUE /\ lock = Nobody
        /\ r = [q \in Requests |-> "idle"] /\ wins = 0

\* link.rs claim (federated.rs, the link path): SELECT ... FOR UPDATE
Claim(q) ==
  /\ r[q] = "idle"
  /\ (LockRow /\ present) => lock = Nobody
  /\ IF present /\ ~used
     THEN r' = [r EXCEPT ![q] = "claimed"] /\ lock' = IF LockRow THEN q ELSE lock
     ELSE r' = [r EXCEPT ![q] = "done"] /\ UNCHANGED lock     \* refused
  /\ UNCHANGED <<used, present, wins>>

\* link.rs mark_used, then COMMIT of the session
Finish(q) ==
  /\ r[q] = "claimed"
  /\ lock \in {Nobody, q}
  /\ IF CheckMark => (present /\ ~used)
     THEN used' = TRUE /\ wins' = wins + 1
     ELSE UNCHANGED <<used, wins>>                             \* rolled back
  /\ r' = [r EXCEPT ![q] = "done"]
  /\ lock' = IF lock = q THEN Nobody ELSE lock
  /\ UNCHANGED present

\* link.rs create and cancel_unused: delete the unused link (waits for its lock)
Cancel ==
  /\ present /\ ~used /\ lock = Nobody
  /\ present' = FALSE
  /\ UNCHANGED <<used, lock, r, wins>>

Next == Cancel \/ \E q \in Requests : Claim(q) \/ Finish(q)
Spec == Init /\ [][Next]_vars

LinkSignsInOnce == wins <= 1
\* A step property: nothing signs in with a link that was withdrawn.
NoSignInAfterCancel == [][~present => wins' = wins]_vars
=============================================================================
