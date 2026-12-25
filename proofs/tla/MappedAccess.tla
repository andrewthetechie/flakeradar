--------------------------- MODULE MappedAccess ----------------------------
(* Two provider logins of one federated User whose provider answers carry
   different groups. crates/flakeradar-db/src/federated.rs.

   lock_user locks the User row with SELECT ... FROM users WHERE id = $1 FOR
   UPDATE OF u, then reads user_repos in a second statement after the lock, so
   the Repo list is the committed one. FreshRead = FALSE models the old
   one-statement read: at READ COMMITTED a statement that waited for the row
   lock returns the new users row, but its user_repos subquery still reads the
   snapshot taken when the statement STARTED (checked against PostgreSQL, see
   the report).

   Left out: the Access level (a level that differs makes the login write, so
   the stale Repo list does no harm then), Group mapping saves (an advisory
   lock keeps them out), sessions, and lock_timeout: a wait for the User row
   that times out ends the login with an error, which the model has no step
   for. *)
EXTENDS Naturals

CONSTANTS Logins, Repos,
          FreshRead   \* NOT in the code: read user_repos after the lock is held

Nobody == "nobody"

VARIABLES repos,     \* user_repos (committed)
          groups,    \* user_identities.groups, as the Repo they map to
          lock, pc,
          seen,      \* `current` of the login
          target     \* the Repo this login's groups map to

vars == <<repos, groups, lock, pc, seen, target>>

Init ==
  /\ repos \in Repos /\ groups = repos
  /\ lock = Nobody
  /\ pc = [l \in Logins |-> "start"]
  /\ seen = [l \in Logins |-> repos]
  /\ target \in [Logins -> Repos]

\* the locking statement takes its snapshot ...
Start(l) ==
  /\ pc[l] = "start"
  /\ seen' = [seen EXCEPT ![l] = repos]
  /\ pc' = [pc EXCEPT ![l] = "waiting"]
  /\ UNCHANGED <<repos, groups, lock, target>>

\* ... and returns once it holds the row lock
Locked(l) ==
  /\ pc[l] = "waiting" /\ lock = Nobody
  /\ lock' = l
  /\ seen' = IF FreshRead THEN [seen EXCEPT ![l] = repos] ELSE seen
  /\ pc' = [pc EXCEPT ![l] = "apply"]
  /\ UNCHANGED <<repos, groups, target>>

\* store_identity_groups, apply_mapped_access (skips when unchanged), COMMIT
Apply(l) ==
  /\ pc[l] = "apply"
  /\ groups' = target[l]
  /\ repos' = IF seen[l] = target[l] THEN repos ELSE target[l]
  /\ lock' = Nobody
  /\ pc' = [pc EXCEPT ![l] = "done"]
  /\ UNCHANGED <<seen, target>>

Next == \E l \in Logins : Start(l) \/ Locked(l) \/ Apply(l)
Spec == Init /\ [][Next]_vars

\* the User holds the access that their stored groups map to
AccessMatchesGroups == repos = groups
=============================================================================
