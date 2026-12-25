------------------------------ MODULE Sessions ------------------------------
(* Session creation of one User against everything that must end sessions.
   db = crates/flakeradar-db/src, srv = crates/flakeradar/src.

   Creators: password sign-in (login.rs sign_in_on), the second step (srv
   routes/login.rs exchange) and the provider login (federated.rs, known
   identity). Enders: disable_user, set_password_hash (reset), change_password,
   totp::confirm, totp::reset, totp::disable and the link login that converts
   a local User. Every ender locks the User row before its write and its
   DELETE of sessions (oauth::end_grants or lock_user) and commits both
   together. totp::disable keeps the sessions (totp.rs disable), so a
   second-step session may outlive the 2FA it was made under.

   Left out: expiry, throttles, the session an ender keeps for its own caller,
   a request that passed resolve_session before the ender committed, enable,
   sign-out (it names one session). *)
EXTENDS Naturals, FiniteSets

CONSTANTS Creators, Enders,
          UseUserLock,     \* sign_in_on and lock_user take FOR UPDATE
          FreshRead,       \* sign_in_on reads in a statement after the lock
          IdentityRecheck  \* the provider login re-reads the identity FOR UPDATE

Nobody == "nobody"
Ops == {"disable", "reset", "change", "confirm", "totpReset", "totpDisable", "convert"}
Ways == {"password", "second", "provider"}

VARIABLES disabled,
          pw,        \* password version; 0 = no password (federated)
          totp,      \* version of the confirmed secret; 0 = 2FA off
          ident,     \* version of the provider identity; 0 = none
          gen,       \* fresh versions
          lock,      \* holder of the User's row lock
          pc,        \* per creator
          way, cred, \* how a creator signs in and what it checked
          snap,      \* `totp` as the locking statement's snapshot saw it
          sessions,  \* live sessions: <<creator, way, cred>>
          epc, op, old

vars == <<disabled, pw, totp, ident, gen, lock, pc, way, cred, snap, sessions, epc, op, old>>

Init ==
  /\ disabled = FALSE
  /\ \/ pw = 1 /\ ident = 0 /\ totp \in {0, 1}
     \/ pw = 0 /\ ident = 1 /\ totp = 0
  /\ gen = 2 /\ lock = Nobody
  /\ pc = [c \in Creators |-> "new"]
  /\ way \in [Creators -> Ways]
  /\ cred = [c \in Creators |-> 0]
  /\ snap = [c \in Creators |-> 0]
  /\ sessions = {}
  /\ epc = [e \in Enders |-> "new"]
  /\ op \in [Enders -> Ops]
  /\ old = [e \in Enders |-> 0]

User == <<disabled, pw, totp, ident, gen>>
Ending == <<epc, op, old>>

\* What happens before the transaction: the password check, ticket_holder and
\* the code match, or identity_owner without a lock. A second-step ticket holds
\* the password it followed and the code one secret.
Check(c) ==
  /\ pc[c] = "new" /\ ~disabled
  /\ CASE way[c] = "password" -> pw # 0 /\ cred' = [cred EXCEPT ![c] = pw]
       [] way[c] = "second"   -> pw # 0 /\ totp # 0 /\ cred' = [cred EXCEPT ![c] = <<pw, totp>>]
       [] way[c] = "provider" -> ident # 0 /\ cred' = [cred EXCEPT ![c] = ident]
  /\ snap' = [snap EXCEPT ![c] = totp]
  /\ pc' = [pc EXCEPT ![c] = "checked"]
  /\ UNCHANGED <<User, lock, way, sessions, Ending>>

Lock(c) ==
  /\ pc[c] = "checked"
  /\ UseUserLock => lock = Nobody
  /\ lock' = IF UseUserLock THEN c ELSE lock
  /\ pc' = [pc EXCEPT ![c] = "locked"]
  /\ UNCHANGED <<User, way, cred, snap, sessions, Ending>>

Allowed(c) ==
  LET totpNow == IF FreshRead THEN totp ELSE snap[c] IN
  CASE way[c] = "password" -> ~disabled /\ pw = cred[c] /\ totpNow = 0
    [] way[c] = "second"   -> ~disabled /\ pw = cred[c][1] /\ totp = cred[c][2]  \* claim_step checks the ciphertext
    [] way[c] = "provider" -> ~disabled /\ (IdentityRecheck => ident = cred[c])

Verify(c) ==
  /\ pc[c] = "locked"
  /\ pc' = [pc EXCEPT ![c] = IF Allowed(c) THEN "insert" ELSE "end"]
  /\ UNCHANGED <<User, lock, way, cred, snap, sessions, Ending>>

Free(who) == lock' = IF lock = who THEN Nobody ELSE lock

Insert(c) ==
  /\ pc[c] = "insert"
  /\ sessions' = sessions \cup {<<c, way[c], cred[c]>>}
  /\ pc' = [pc EXCEPT ![c] = "done"]
  /\ Free(c)
  /\ UNCHANGED <<User, way, cred, snap, Ending>>

Refuse(c) ==
  /\ pc[c] = "end"
  /\ pc' = [pc EXCEPT ![c] = "done"]
  /\ Free(c)
  /\ UNCHANGED <<User, way, cred, snap, sessions, Ending>>

\* change_password checked the old password before its transaction
Begin(e) ==
  /\ epc[e] = "new"
  /\ op[e] = "change" => pw # 0 /\ ~disabled
  /\ old' = [old EXCEPT ![e] = pw]
  /\ epc' = [epc EXCEPT ![e] = "begun"]
  /\ UNCHANGED <<User, lock, pc, way, cred, snap, sessions, op>>

ELock(e) ==
  /\ epc[e] = "begun" /\ lock = Nobody
  /\ lock' = e
  /\ epc' = [epc EXCEPT ![e] = "locked"]
  /\ UNCHANGED <<User, pc, way, cred, snap, sessions, op, old>>

\* the write, DELETE FROM sessions and COMMIT
ECommit(e) ==
  /\ epc[e] = "locked"
  /\ LET applies == CASE op[e] = "change" -> pw = old[e] /\ ~disabled
                      [] op[e] = "confirm" -> pw # 0 /\ totp = 0
                      [] op[e] = "convert" -> pw # 0 /\ ~disabled
                      [] OTHER -> TRUE
     IN IF ~applies THEN UNCHANGED <<User, sessions>>
        ELSE /\ sessions' = IF op[e] = "totpDisable" THEN sessions ELSE {}
             /\ gen' = gen + 1
             /\ disabled' = (disabled \/ op[e] = "disable")
             /\ pw' = CASE op[e] \in {"reset", "change"} -> gen
                        [] op[e] = "convert" -> 0
                        [] OTHER -> pw
             /\ totp' = CASE op[e] = "confirm" -> gen
                          [] op[e] \in {"totpReset", "totpDisable", "convert"} -> 0
                          [] op[e] = "reset" /\ pw = 0 -> 0
                          [] OTHER -> totp
             /\ ident' = CASE op[e] = "reset" -> 0
                           [] op[e] = "convert" -> gen
                           [] OTHER -> ident
  /\ epc' = [epc EXCEPT ![e] = "done"]
  /\ lock' = Nobody
  /\ UNCHANGED <<pc, way, cred, snap, op, old>>

Next ==
  \/ \E c \in Creators : Check(c) \/ Lock(c) \/ Verify(c) \/ Insert(c) \/ Refuse(c)
  \/ \E e \in Enders : Begin(e) \/ ELock(e) \/ ECommit(e)

Spec == Init /\ [][Next]_vars

\* Every live session still rests on something that is current: a disabled User
\* has none, a password session needs that password and no 2FA, and so on.
NoStaleSession ==
  \A s \in sessions :
    /\ ~disabled
    /\ CASE s[2] = "password" -> pw = s[3] /\ totp = 0
         [] s[2] = "second"   -> pw = s[3][1] /\ (totp = s[3][2] \/ totp = 0)
         [] s[2] = "provider" -> ident = s[3]
=============================================================================
