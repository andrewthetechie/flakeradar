--------------------------- MODULE ProviderLogin ---------------------------
(* Provider callbacks of ONE person (one issuer and subject) that arrive at the
   same time: state replay, two first logins, and a first login beside a link
   login that turns a local User into a federated one.
   db = crates/flakeradar-db/src, srv = crates/flakeradar/src.

   Left out: the token exchange (nonce and PKCE verifier are columns of the
   claimed row, so they are used as often as the state is), Group mapping,
   disabled Users, expiry, the browser cookie, and lock_timeout: a wait for
   the User or identity row that times out ends the callback with an error
   (federated.rs), which the model has no step for. NoOrphanUser is true by
   the shape of Commit (one transaction writes the User and its identity), so
   it is not checked. *)
EXTENDS Naturals, FiniteSets

CONSTANTS Callbacks, States, Names,
          AtomicClaim,      \* oidc_login::claim is one UPDATE ... used_at IS NULL
          UniqueIdentity,   \* uq_user_identities_issuer_subject
          LinkRollsBack     \* link path rolls back on a unique violation

Local == "local"            \* a User with a password and a live link
Nobody == "nobody"

VARIABLES linkState,        \* the States that were started through the link
          used,             \* oidc_login_requests.used_at is set
          claims,           \* history: successful claims per State
          users,            \* committed Users created by first logins
          owners,           \* committed user_identities rows for the identity
          identPending,     \* transactions holding an uncommitted identity row
          namePending,      \* uncommitted users row per username
          taken,            \* committed usernames
          pc, st, name,
          serverError

vars == <<linkState, used, claims, users, owners, identPending, namePending, taken,
          pc, st, name, serverError>>

Init ==
  /\ linkState \in {{}} \cup {{s} : s \in States}
  /\ used = {} /\ claims = [s \in States |-> 0]
  /\ users = {} /\ owners = {} /\ identPending = {}
  /\ namePending = [n \in Names |-> Nobody] /\ taken = {}
  /\ pc = [c \in Callbacks |-> "new"]
  /\ st \in [Callbacks -> States]
  /\ name \in [Callbacks -> Names]   \* preferred_username of this token
  /\ serverError = FALSE

Goto(c, l) == pc' = [pc EXCEPT ![c] = l]

\* routes/oidc.rs callback -> oidc_login.rs claim
ReadState(c) ==
  /\ pc[c] = "new" /\ ~AtomicClaim /\ st[c] \notin used /\ Goto(c, "claiming")
  /\ UNCHANGED <<linkState, used, claims, users, owners, identPending, namePending, taken, st, name, serverError>>
Claim(c) ==
  /\ \/ pc[c] = "new" /\ AtomicClaim /\ st[c] \notin used
     \/ pc[c] = "claiming"
  /\ used' = used \cup {st[c]}
  /\ claims' = [claims EXCEPT ![st[c]] = @ + 1]
  /\ Goto(c, "claimed")
  /\ UNCHANGED <<linkState, users, owners, identPending, namePending, taken, st, name, serverError>>

\* federated.rs sign_in_with_wait: identity_owner without a lock
ReadOwner(c) ==
  /\ pc[c] = "claimed" /\ st[c] \notin linkState
  /\ Goto(c, IF owners = {} THEN "insertUser" ELSE "done")  \* known identity: signs in
  /\ UNCHANGED <<linkState, used, claims, users, owners, identPending, namePending, taken, st, name, serverError>>

\* create_first_login_user: INSERT users ... ON CONFLICT (username_key) DO
\* NOTHING waits for an uncommitted row with the same name, and takes a suffix
\* after a committed one (a suffixed name collides with nobody here)
InsertUser(c) ==
  /\ pc[c] = "insertUser"
  /\ IF name[c] \in taken THEN UNCHANGED namePending
     ELSE /\ namePending[name[c]] = Nobody
          /\ namePending' = [namePending EXCEPT ![name[c]] = c]
  /\ Goto(c, "insertIdentity")
  /\ UNCHANGED <<linkState, used, claims, users, owners, identPending, taken, st, name, serverError>>

Release(c) == namePending' = [n \in Names |-> IF namePending[n] = c THEN Nobody ELSE namePending[n]]

\* A unique insert waits for an uncommitted row with the same key, and fails
\* after a committed one.
IdentityBlocked == UniqueIdentity /\ identPending # {}
IdentityTaken(u) == UniqueIdentity /\ owners \ {u} # {}

\* INSERT user_identities; a violation rolls the savepoint back (IdentityInUse)
InsertIdentity(c) ==
  /\ pc[c] = "insertIdentity" /\ ~IdentityBlocked
  /\ IF IdentityTaken(c)
     THEN Release(c) /\ Goto(c, "done") /\ UNCHANGED identPending
     ELSE identPending' = identPending \cup {c} /\ Goto(c, "commit") /\ UNCHANGED namePending
  /\ UNCHANGED <<linkState, used, claims, users, owners, taken, st, name, serverError>>

Commit(c) ==
  /\ pc[c] = "commit"
  /\ users' = users \cup {c}
  /\ owners' = owners \cup {c}
  /\ identPending' = identPending \ {c}
  /\ taken' = taken \cup {name[c]}
  /\ Release(c) /\ Goto(c, "done")
  /\ UNCHANGED <<linkState, used, claims, st, name, serverError>>

\* Link path: identity_owner FOR UPDATE locks no row that is not there yet
LinkReadOwner(c) ==
  /\ pc[c] = "claimed" /\ st[c] \in linkState
  /\ Goto(c, IF owners \ {Local} # {} THEN "done" ELSE "linkInsert")
  /\ UNCHANGED <<linkState, used, claims, users, owners, identPending, namePending, taken, st, name, serverError>>

\* The INSERT of the link path rolls back to a savepoint and refuses
\* IdentityInUse on a unique violation; LinkRollsBack = FALSE is the old error.
LinkInsert(c) ==
  /\ pc[c] = "linkInsert" /\ ~IdentityBlocked
  /\ IF IdentityTaken(Local)
     THEN
       /\ Goto(c, "done")
       /\ IF LinkRollsBack
          THEN UNCHANGED serverError
          ELSE serverError' = TRUE
       /\ UNCHANGED <<identPending, owners>>
     ELSE
       /\ identPending' = identPending \cup {c}
       /\ Goto(c, "linkCommit")
       /\ UNCHANGED <<owners, serverError>>
  /\ UNCHANGED <<linkState, used, claims, users, namePending, taken, st, name>>

LinkCommit(c) ==
  /\ pc[c] = "linkCommit"
  /\ owners' = owners \cup {Local}
  /\ identPending' = identPending \ {c}
  /\ Goto(c, "done")
  /\ UNCHANGED <<linkState, used, claims, users, namePending, taken, st, name, serverError>>

Next == \E c \in Callbacks :
  \/ ReadState(c) \/ Claim(c) \/ ReadOwner(c) \/ InsertUser(c) \/ InsertIdentity(c)
  \/ Commit(c) \/ LinkReadOwner(c) \/ LinkInsert(c) \/ LinkCommit(c)

Spec == Init /\ [][Next]_vars

StateOnce == \A s \in States : claims[s] <= 1
\* one person never ends up as two Users, nor as a new User beside the linked one
OneUserPerIdentity == Cardinality(owners) <= 1
\* no first login commits a User without the identity
NoOrphanUser == users \subseteq owners
NoServerError == ~serverError
=============================================================================
