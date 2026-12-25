------------------------------- MODULE OAuth -------------------------------
(* One MCP grant of one User, under concurrent token requests and a disable.
   db = crates/flakeradar-db/src. PostgreSQL at READ COMMITTED: a transaction
   sees another's writes only after its COMMIT, and row locks last until then.

   Left out: client, redirect URI, verifier, resource and scope checks, code and
   token expiry, pruning (which forgets expired spent tokens), refresh rate
   limits, the provider login age, must_change_password and Group mapping (both
   end grants as a disable does), and more than one grant.

   Not a property here: that a revoked access token stays revoked, and that a
   disabled User is issued nothing. The first is the WHERE clause of
   authenticate (a deleted row cannot resolve); the second follows in the code
   from the foreign key, because a disable deletes the grant and a token needs
   its grant row. Issue requires grant below, so NothingAfterDisable needs no
   flag for it. *)
EXTENDS Naturals, FiniteSets

CONSTANTS Requests,
          MaxTokens,        \* token pairs the grant can ever issue
          LockGrant,        \* lock_grant's FOR UPDATE OF g
          LockUserToApprove, \* decide's FOR SHARE on the User
          CheckPrevious     \* refresh: is_previous inside the grace window

Nobody == "nobody"

VARIABLES grant,      \* the oauth_grants row exists
          disabled,   \* users.disabled_at
          userLock,   \* holder of the User's row lock
          glock,      \* holder of the grant's row lock
          codeUsed,
          issued,     \* number of token pairs written; pair i = refresh i, access i
          spent,      \* refresh tokens with used_at
          aged,       \* spent tokens past REUSE_GRACE_SECONDS
          access,     \* access token rows
          r,          \* the request records
          \* history
          wins,       \* successful redemptions per secret (0 = the code)
          missedReuse \* a reused token was answered and the grant lived on

vars == <<grant, disabled, userLock, glock, codeUsed, issued, spent, aged, access,
          r, wins, missedReuse>>

Idle == [pc |-> "idle", op |-> "none", tok |-> 0, used |-> FALSE]

Init ==
  /\ grant = FALSE /\ disabled = FALSE /\ userLock = Nobody /\ glock = Nobody
  /\ codeUsed = FALSE /\ issued = 0 /\ spent = {} /\ aged = {} /\ access = {}
  /\ r = [q \in Requests |-> Idle]
  /\ wins = [t \in 0..MaxTokens |-> 0]
  /\ missedReuse = FALSE

\* oauth.rs decide + approve: read the User (FOR SHARE), then write grant and code
ApproveRead(q) ==
  /\ r[q].pc = "idle" /\ ~grant /\ ~codeUsed /\ ~disabled
  /\ \A o \in Requests : r[o].op # "approve"
  /\ LockUserToApprove => userLock = Nobody
  /\ userLock' = IF LockUserToApprove THEN q ELSE userLock
  /\ r' = [r EXCEPT ![q] = [Idle EXCEPT !.pc = "approve", !.op = "approve"]]
  /\ UNCHANGED <<grant, disabled, glock, codeUsed, issued, spent, aged, access, wins, missedReuse>>

ApproveCommit(q) ==
  /\ r[q].pc = "approve"
  \* the grant's foreign key takes a key share on the User row
  /\ userLock \in {Nobody, q}
  /\ grant' = TRUE
  /\ userLock' = IF userLock = q THEN Nobody ELSE userLock
  /\ r' = [r EXCEPT ![q].pc = "idle"]
  /\ UNCHANGED <<disabled, glock, codeUsed, issued, spent, aged, access, wins, missedReuse>>

\* A client sends the code, or any refresh token it has seen (exchange_code,
\* refresh), or gives a token back (revoke). First statement: lock_grant.
Send(q, op, tok) ==
  /\ r[q].pc = "idle"
  /\ CASE op = "exchange" -> tok = 0 /\ (grant \/ codeUsed)
       [] op \in {"refresh", "revoke"} -> tok \in 1..issued
       [] op = "revokeAccess" -> tok \in access
  /\ r' = [r EXCEPT ![q] = [Idle EXCEPT !.pc = "lock", !.op = op, !.tok = tok]]
  /\ UNCHANGED <<grant, disabled, userLock, glock, codeUsed, issued, spent, aged, access, wins, missedReuse>>

LockStep(q) ==
  /\ r[q].pc = "lock"
  /\ (grant /\ LockGrant) => glock = Nobody
  /\ IF grant
     THEN /\ r' = [r EXCEPT ![q].pc = "read"]
          /\ glock' = IF LockGrant THEN q ELSE glock
     ELSE /\ r' = [r EXCEPT ![q].pc = "idle"] /\ UNCHANGED glock  \* refused
  /\ UNCHANGED <<grant, disabled, userLock, codeUsed, issued, spent, aged, access, wins, missedReuse>>

\* Second statement: a new snapshot of the code or token row. `used` records
\* what it saw of used_at.
ReadStep(q) ==
  /\ r[q].pc = "read"
  /\ r' = [r EXCEPT ![q].pc = "write",
                    ![q].used = IF r[q].op = "exchange" THEN codeUsed ELSE r[q].tok \in spent]
  /\ UNCHANGED <<grant, disabled, userLock, glock, codeUsed, issued, spent, aged, access, wins, missedReuse>>

Finish(q) ==
  /\ r' = [r EXCEPT ![q] = Idle]
  /\ glock' = IF glock = q THEN Nobody ELSE glock

\* end_grant: DELETE FROM oauth_grants, which cascades to codes and tokens
EndGrant == grant' = FALSE /\ access' = {}

Issue(q) ==
  /\ issued < MaxTokens
  /\ issued' = issued + 1
  /\ access' = access \cup {issued + 1}
  /\ wins' = [wins EXCEPT ![r[q].tok] = @ + 1]
  /\ UNCHANGED grant

\* The writes and COMMIT of exchange_code. The blocked flag came from
\* lock_grant; a disable cannot pass the grant lock in between.
ExchangeStep(q) ==
  /\ r[q].pc = "write" /\ r[q].op = "exchange"
  /\ IF ~grant THEN UNCHANGED <<grant, access, codeUsed, issued, wins>>
     ELSE IF r[q].used \/ disabled
     THEN EndGrant /\ UNCHANGED <<codeUsed, issued, wins>>
     ELSE codeUsed' = TRUE /\ Issue(q)
  /\ Finish(q)
  /\ UNCHANGED <<disabled, userLock, spent, aged, missedReuse>>

\* refresh: a spent token inside the grace window that is still the previous one
\* is refused; any other spent token ends the grant.
Previous(t) == ~\E u \in spent : u > t
RefreshStep(q) ==
  LET t == r[q].tok IN
  /\ r[q].pc = "write" /\ r[q].op = "refresh"
  /\ IF ~grant THEN UNCHANGED <<grant, access, spent, issued, wins, missedReuse>>
     ELSE IF r[q].used
     THEN IF t \notin aged /\ (CheckPrevious => Previous(t))
          THEN UNCHANGED <<grant, access, spent, issued, wins, missedReuse>>
          ELSE EndGrant /\ UNCHANGED <<spent, issued, wins, missedReuse>>
     ELSE IF disabled
     THEN UNCHANGED <<grant, access, spent, issued, wins, missedReuse>>
     ELSE /\ spent' = spent \cup {t}
          /\ missedReuse' = (missedReuse \/ t \in spent)
          /\ Issue(q)
  /\ Finish(q)
  /\ UNCHANGED <<disabled, userLock, codeUsed, aged>>

\* revoke: a refresh token ends the grant, an access token ends alone
RevokeStep(q) ==
  /\ r[q].pc = "write" /\ r[q].op \in {"revoke", "revokeAccess"}
  /\ IF r[q].op = "revoke" /\ grant THEN EndGrant
     ELSE access' = access \ {r[q].tok} /\ UNCHANGED grant
  /\ Finish(q)
  /\ UNCHANGED <<disabled, userLock, codeUsed, issued, spent, aged, wins, missedReuse>>

Age == /\ spent \ aged # {}
       /\ \E t \in spent \ aged : aged' = aged \cup {t}
       /\ UNCHANGED <<grant, disabled, userLock, glock, codeUsed, issued, spent, access, r, wins, missedReuse>>

\* auth.rs disable_user: end_grants locks the User FOR UPDATE ...
DisableLock ==
  /\ ~disabled /\ userLock = Nobody
  /\ userLock' = "disable"
  /\ UNCHANGED <<grant, disabled, glock, codeUsed, issued, spent, aged, access, r, wins, missedReuse>>

\* ... then deletes the grant (waiting for its row lock), sets disabled_at (the
\* users_end_oauth_grants trigger deletes again) and commits.
DisableCommit ==
  /\ userLock = "disable" /\ glock = Nobody
  /\ disabled' = TRUE /\ userLock' = Nobody
  /\ EndGrant
  /\ UNCHANGED <<glock, codeUsed, issued, spent, aged, r, wins, missedReuse>>

Next ==
  \/ Age \/ DisableLock \/ DisableCommit
  \/ \E q \in Requests :
       \/ ApproveRead(q) \/ ApproveCommit(q) \/ LockStep(q) \/ ReadStep(q)
       \/ ExchangeStep(q) \/ RefreshStep(q) \/ RevokeStep(q)
       \/ \E op \in {"exchange", "refresh", "revoke", "revokeAccess"}, t \in 0..MaxTokens :
            Send(q, op, t)

\* a finished run has nothing left to do
Spec == Init /\ [][Next]_vars

CodeAndTokenOnce == \A t \in 0..MaxTokens : wins[t] <= 1
\* the refresh family never forks
OneLiveRefresh == grant => Cardinality((1..issued) \ spent) <= 1
NoMissedReuse == ~missedReuse
\* authenticate() reads oauth_tokens JOIN oauth_grants JOIN users
NothingAfterDisable == disabled => ~grant /\ access = {}
\* A step property: a request that ends having read a spent token that is aged
\* or superseded leaves no grant.
ReuseEndsGrant ==
  [][\A q \in Requests :
       (r[q].pc = "write" /\ r[q].op = "refresh" /\ r[q].used /\ r'[q].pc = "idle"
          /\ (r[q].tok \in aged \/ ~Previous(r[q].tok)))
       => ~grant']_vars=============================================================================
