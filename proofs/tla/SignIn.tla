------------------------------- MODULE SignIn -------------------------------
(* The second login step of one User under concurrent requests.
   srv = crates/flakeradar/src, db = crates/flakeradar-db/src.
   routes/login.rs `exchange`: the outer transaction locks the User
   (login::lock_user), a savepoint spends ticket and code, and a failure rolls
   the savepoint back and may count a wrong code. READ COMMITTED; a conditional
   UPDATE is one step that waits for the row's writer and re-checks.

   Left out: the password step, ticket and code expiry, password change between
   the steps (sign_in_on re-reads the hash under the same lock), throttles,
   re-enrolment (claim_step also compares the secret's ciphertext), and the
   FAILED_CODES_HOURS window (totp.rs window_start): a wrong code never ages
   here, so WrongCodesBounded is about a window that does not end. *)
EXTENDS Naturals, FiniteSets

CONSTANTS Requests,
          Tickets, Steps,  \* login tickets; TOTP time steps (numbers)
          Recovery,        \* recovery codes, one row each
          MaxAttempts,     \* TICKET_ATTEMPTS
          MaxWrong,        \* FAILED_CODES_MAX
          LockUser,        \* lock_user before the budget check
          CheckTicket,     \* consume_ticket's `AND used_at IS NULL`
          CheckStep,       \* claim_step's `last_step < $2`
          StrictStep,      \* ... strictly: `<`, not `<=`
          CheckRecovery    \* claim_recovery_code's `AND used_at IS NULL`

Nobody == "nobody"
Wrong == <<"wrong", 0>>
Proofs == ({"step"} \X Steps) \cup ({"rc"} \X Recovery) \cup {Wrong}

VARIABLES attempts, usedTicket, lastStep, usedRecovery, wrong,
          lock, r,
          codeWins, ticketWins, over
vars == <<attempts, usedTicket, lastStep, usedRecovery, wrong, lock, r, codeWins, ticketWins, over>>

Idle == [pc |-> "idle", ticket |-> Nobody, proof |-> Wrong]

Init ==
  /\ attempts = [t \in Tickets |-> 0] /\ usedTicket = {} /\ lastStep = 0
  /\ usedRecovery = {} /\ wrong = 0 /\ lock = Nobody
  /\ r = [q \in Requests |-> Idle]
  /\ codeWins = [p \in Proofs |-> 0] /\ ticketWins = [t \in Tickets |-> 0]
  /\ over = FALSE

\* db/login.rs attempt_ticket: one autocommitted UPDATE ... RETURNING
Attempt(q, t, p) ==
  /\ r[q].pc = "idle"
  /\ attempts[t] < MaxAttempts /\ (CheckTicket => t \notin usedTicket)
  /\ attempts' = [attempts EXCEPT ![t] = @ + 1]
  /\ r' = [r EXCEPT ![q] = [pc |-> "lock", ticket |-> t, proof |-> p]]
  /\ UNCHANGED <<usedTicket, lastStep, usedRecovery, wrong, lock, codeWins, ticketWins, over>>

Is(q, pc) == r[q].pc = pc
Go(q, pc) == r' = [r EXCEPT ![q].pc = pc]

LockStep(q) ==
  /\ Is(q, "lock")
  /\ LockUser => lock = Nobody
  /\ lock' = IF LockUser THEN q ELSE lock
  /\ Go(q, "budget")
  /\ UNCHANGED <<attempts, usedTicket, lastStep, usedRecovery, wrong, codeWins, ticketWins, over>>

End(q) == /\ r' = [r EXCEPT ![q] = Idle]
          /\ lock' = IF lock = q THEN Nobody ELSE lock

\* db/totp.rs codes_blocked: only for authenticator codes
Budget(q) ==
  /\ Is(q, "budget")
  /\ IF r[q].proof[1] # "rc" /\ wrong >= MaxWrong
     THEN End(q)
     ELSE Go(q, "spend") /\ UNCHANGED lock
  /\ UNCHANGED <<attempts, usedTicket, lastStep, usedRecovery, wrong, codeWins, ticketWins, over>>

Good(p) ==
  CASE p[1] = "step" -> (CheckStep => IF StrictStep THEN lastStep < p[2] ELSE lastStep <= p[2])
    [] p[1] = "rc" -> (CheckRecovery => p[2] \notin usedRecovery)
    [] OTHER -> FALSE

\* The savepoint: consume_ticket, claim_step or claim_recovery_code, then
\* sign_in_on and COMMIT. Each UPDATE locks its row until then, so a second
\* writer of the same row waits and sees the result: one step.
Spend(q) ==
  LET t == r[q].ticket
      p == r[q].proof
      ticketOk == CheckTicket => t \notin usedTicket
  IN /\ Is(q, "spend")
     /\ IF ticketOk /\ Good(p)
        THEN /\ usedTicket' = usedTicket \cup {t}
             /\ lastStep' = IF p[1] = "step" THEN p[2] ELSE lastStep
             /\ usedRecovery' = IF p[1] = "rc" THEN usedRecovery \cup {p[2]} ELSE usedRecovery
             /\ codeWins' = [codeWins EXCEPT ![p] = @ + 1]
             /\ ticketWins' = [ticketWins EXCEPT ![t] = @ + 1]
             /\ End(q)
             /\ UNCHANGED <<wrong, over>>
        ELSE /\ IF ticketOk /\ p[1] # "rc"
                THEN Go(q, "count") /\ UNCHANGED lock
                ELSE End(q)
             /\ UNCHANGED <<usedTicket, lastStep, usedRecovery, codeWins, ticketWins, wrong, over>>
     /\ UNCHANGED attempts

\* db/totp.rs count_wrong_code, then COMMIT of the outer transaction
Count(q) ==
  /\ Is(q, "count")
  /\ wrong' = wrong + 1
  /\ over' = (over \/ wrong >= MaxWrong)
  /\ End(q)
  /\ UNCHANGED <<attempts, usedTicket, lastStep, usedRecovery, codeWins, ticketWins>>

Next == \E q \in Requests :
  \/ \E t \in Tickets, p \in Proofs : Attempt(q, t, p)
  \/ LockStep(q) \/ Budget(q) \/ Spend(q) \/ Count(q)
Spec == Init /\ [][Next]_vars

CodeSignsInOnce == \A p \in Proofs : codeWins[p] <= 1
TicketSignsInOnce == \A t \in Tickets : ticketWins[t] <= 1
AttemptsBounded == \A t \in Tickets : attempts[t] <= MaxAttempts
WrongCodesBounded == ~over /\ wrong <= MaxWrong
=============================================================================
