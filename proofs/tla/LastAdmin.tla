----------------------------- MODULE LastAdmin ------------------------------
(* "No change leaves the instance without an active local admin."
   crates/flakeradar-db/src: auth.rs lock_active_admins, guard_last_admin,
   update_user, disable_user, delete_user, enable_user, set_password_hash, and
   the conversion in federated.rs sign_in_with_wait.

   lock_active_admins is SELECT ... WHERE <active local admin> ORDER BY id FOR
   UPDATE: the rows are chosen from the statement's snapshot, then locked one
   by one and checked again; a row that started to qualify meanwhile is never
   seen.

   Left out: the Group mapping save (it writes federated Users only), API
   tokens (they belong to no User and can administer).

   update_user, disable_user and delete_user lock their target row before
   load_user and hold it to the commit; the conversion in federated.rs
   sign_in_with_wait already holds the User row lock. LockTarget = FALSE is the
   old code that read the target before the lock; when it is FALSE the
   invariant holds for two transactions and fails for three
   (LastAdmin.broken-three-transactions, LastAdmin.broken-stale-target, whose
   stale remover is a delete). A violating trace needs the snapshot of the
   stale remover to precede the moment the other admin becomes active, both
   inside one statement of the code; by reading, not proven. *)
EXTENDS Naturals, FiniteSets

CONSTANTS Users,      \* numbers, the lock order
          Txns,
          LockAdmins, \* FOR UPDATE in lock_active_admins
          Ops,        \* the changes a transaction may make
          LockTarget  \* NOT in the code: lock the target before load_user

Nobody == 0

VARIABLES admin, off, local,   \* per User; a deleted User is none of the three
          rowLock,             \* per User: the transaction holding the row
          pc, target, op,
          todo,                \* snapshot rows still to lock
          got,                 \* ids the statement returned
  seenOff              \* disabled_at of the target as load_user read it

vars == <<admin, off, local, rowLock, pc, target, op, todo, got, seenOff>>

Active(u) == admin[u] /\ ~off[u] /\ local[u]

Init ==
  \* every User holds the admin level at first; demote and delete take it away
  /\ admin = [u \in Users |-> TRUE] /\ off \in [Users -> BOOLEAN] /\ local \in [Users -> BOOLEAN]
  /\ \E u \in Users : Active(u)
  /\ rowLock = [u \in Users |-> Nobody]
  /\ pc = [t \in Txns |-> "new"]
  /\ target \in [Txns -> Users]
  /\ op \in [Txns -> Ops]
  /\ todo = [t \in Txns |-> {}] /\ got = [t \in Txns |-> {}]
  /\ seenOff = [t \in Txns |-> FALSE]

Facts == <<admin, off, local>>

Unlock(t) == rowLock' = [u \in Users |-> IF rowLock[u] = t THEN Nobody ELSE rowLock[u]]

Snapshot(t) ==
  /\ pc[t] = "new"
  /\ todo' = [todo EXCEPT ![t] = {u \in Users : Active(u)}]
  /\ pc' = [pc EXCEPT ![t] = "locking"]
  /\ UNCHANGED <<Facts, rowLock, target, op, got, seenOff>>

LockNext(t) ==
  /\ pc[t] = "locking" /\ todo[t] # {}
  /\ LET u == CHOOSE u \in todo[t] : \A v \in todo[t] : u <= v IN
       /\ LockAdmins => rowLock[u] \in {Nobody, t}
       /\ IF Active(u)
          THEN /\ rowLock' = IF LockAdmins THEN [rowLock EXCEPT ![u] = t] ELSE rowLock
               /\ got' = [got EXCEPT ![t] = @ \cup {u}]
          ELSE UNCHANGED <<rowLock, got>>
       /\ todo' = [todo EXCEPT ![t] = @ \ {u}]
  /\ UNCHANGED <<Facts, pc, target, op, seenOff>>

\* lock the target row when LockTarget is true, then guard_last_admin (delete
\* and disable ask is_local_user; the link login refuses when the set holds
\* nobody else); LockTarget = FALSE reads the target without its row lock
Guard(t) ==
  /\ pc[t] = "locking" /\ todo[t] = {}
  /\ (LockTarget \/ op[t] = "demote") => rowLock[target[t]] \in {Nobody, t}
  /\ rowLock' = IF (LockTarget \/ op[t] = "demote") THEN [rowLock EXCEPT ![target[t]] = t] ELSE rowLock
  /\ LET u == target[t]
         refused == Active(u) /\ got[t] \ {u} = {}
     IN pc' = [pc EXCEPT ![t] = IF refused THEN "abort" ELSE "write"]
  /\ seenOff' = [seenOff EXCEPT ![t] = off[target[t]]]
  /\ UNCHANGED <<Facts, target, op, todo, got>>

\* UPDATE or DELETE of the target (waits for its row lock) and COMMIT
Write(t) ==
  LET u == target[t] IN
  /\ pc[t] = "write" /\ rowLock[u] \in {Nobody, t}
  /\ admin' = [admin EXCEPT ![u] = IF op[t] \in {"demote", "delete"} THEN FALSE ELSE @]
  \* disable_user writes nothing for a target it loaded as disabled
  /\ off' = [off EXCEPT ![u] = IF op[t] = "disable" /\ ~seenOff[t] THEN TRUE ELSE @]
  /\ local' = [local EXCEPT ![u] = IF op[t] \in {"convert", "delete"} THEN FALSE ELSE @]
  /\ Unlock(t)
  /\ pc' = [pc EXCEPT ![t] = "done"]
  /\ UNCHANGED <<target, op, todo, got, seenOff>>

\* a refusal, or PostgreSQL ends a deadlock
Abort(t) ==
  /\ pc[t] \in {"locking", "write", "abort"}
  /\ Unlock(t)
  /\ pc' = [pc EXCEPT ![t] = "done"]
  /\ UNCHANGED <<Facts, target, op, todo, got, seenOff>>

\* enable_user and set_password_hash (federated to local) take no admin lock
Enable(u) ==
  /\ off[u] /\ rowLock[u] = Nobody
  /\ off' = [off EXCEPT ![u] = FALSE]
  /\ UNCHANGED <<admin, local, rowLock, pc, target, op, todo, got, seenOff>>
MakeLocal(u) ==
  /\ admin[u] /\ ~local[u] /\ rowLock[u] = Nobody
  /\ local' = [local EXCEPT ![u] = TRUE]
  /\ UNCHANGED <<admin, off, rowLock, pc, target, op, todo, got, seenOff>>

Next ==
  \/ \E t \in Txns : Snapshot(t) \/ LockNext(t) \/ Guard(t) \/ Write(t) \/ Abort(t)
  \/ \E u \in Users : Enable(u) \/ MakeLocal(u)

Spec == Init /\ [][Next]_vars

AnAdminRemains == \E u \in Users : Active(u)
=============================================================================
