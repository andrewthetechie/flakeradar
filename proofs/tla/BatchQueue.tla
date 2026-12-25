----------------------------- MODULE BatchQueue -----------------------------
(* The bounded queue of a leader task and the Tracker task that drains it.
   crates/flakeradar/src/queue.rs, tracker_worker.rs, worker/leader_task.rs.

   Left out: the sync pass (it only drains the same queue between slices), the
   sync timer (a lost wake-up would only delay until it fires, so the model has
   none), the process exit, which loses the queue by design, and the durable
   hand-back of an interrupted filing batch through tracker_write_keys rows,
   which the model does not carry. Notify is assumed
   to do what tokio documents for notify_one: wake the waiter, or else store one
   permit that the next wait consumes. (The order of notified() and pop() in
   next_outcome does not matter for that: a stored permit is consumed by the
   next wait whenever it was stored.)

   Drains rests on two assumptions the code does not give:
   - RegainLeadership: a stopped task runs again only inside take_leadership,
     when this process takes the processor lock again (worker.rs). A standby
     holds its queued outcomes until then, with no bound.
     BatchQueue.finding-standby-never-leads shows the stall.
   - BoundLoadErrors: an unreadable Tracker registry pushes the outcome back
     and waits RETRY_DELAY for as long as it stays unreadable
     (tracker_worker.rs file, run). BatchQueue.finding-registry-unreadable
     shows that stall. *)

EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Batches,        \* number of outcomes the processor hands over
          Capacity,       \* QUEUE_MAX
          MaxStops,       \* leadership lost and regained
          MaxLoadErrors,  \* the Tracker registry cannot be read
          StorePermit,    \* notify_one stores a permit when nobody waits
          HandBack,       \* file() pushes back what it did not file
          MidBatchHandBack, \* file() hands back an outcome whose batch a stop interrupted
          RegainLeadership, \* LeaderRun::start runs the loop again after a stop
          BoundLoadErrors \* MaxLoadErrors bounds the unreadable registry

VARIABLES pushed, queue, permit, pc, held, cancel, stops, errors,
          finished, dropped, abandoned
vars == <<pushed, queue, permit, pc, held, cancel, stops, errors, finished, dropped, abandoned>>

Init == pushed = 0 /\ queue = <<>> /\ permit = FALSE /\ pc = "pop" /\ held = 0
        /\ cancel = FALSE /\ stops = 0 /\ errors = 0
        /\ finished = {} /\ dropped = {} /\ abandoned = {}

\* BatchQueue::push: append (dropping the oldest when full), then notify_one
Put(b) ==
  LET full == Len(queue) >= Capacity IN
  /\ queue' = Append(IF full THEN Tail(queue) ELSE queue, b)
  /\ dropped' = IF full THEN dropped \cup {Head(queue)} ELSE dropped
  /\ IF pc = "wait" THEN pc' = "woken" /\ UNCHANGED permit
     ELSE permit' = (permit \/ StorePermit) /\ UNCHANGED pc

\* TrackerWorker::enqueue: the processor, at any time
Enqueue ==
  /\ pushed < Batches /\ pushed' = pushed + 1
  /\ Put(pushed + 1)
  /\ UNCHANGED <<held, cancel, stops, errors, finished, abandoned>>

Same == UNCHANGED <<pushed, stops, errors>>

\* run: `while !cancel.is_cancelled()`, then next_outcome: pop ...
Pop ==
  /\ pc = "pop" /\ Same
  /\ IF cancel THEN pc' = "exited" /\ UNCHANGED <<queue, held>>
     ELSE IF queue # <<>>
     THEN held' = Head(queue) /\ queue' = Tail(queue) /\ pc' = "file"
     ELSE pc' = "await" /\ UNCHANGED <<queue, held>>
  /\ UNCHANGED <<permit, cancel, finished, dropped, abandoned>>

\* ... and only then the select on the Notified future
Await ==
  /\ pc = "await" /\ Same
  /\ IF permit THEN pc' = "pop" /\ permit' = FALSE ELSE pc' = "wait" /\ UNCHANGED permit
  /\ UNCHANGED <<queue, held, cancel, finished, dropped, abandoned>>

Wake ==
  /\ pc = "woken" \/ (pc = "wait" /\ cancel)
  /\ pc' = "pop" /\ Same
  /\ UNCHANGED <<queue, permit, held, cancel, finished, dropped, abandoned>>

Finish == finished' = finished \cup {held} /\ held' = 0 /\ pc' = "pop"
          /\ UNCHANGED <<queue, permit, dropped>>

\* file(): cancelled, or the registry is unreadable, pushes the outcome back
Back ==
  /\ held' = 0
  /\ IF HandBack
     THEN LET full == Len(queue) >= Capacity IN
          /\ queue' = Append(IF full THEN Tail(queue) ELSE queue, held)
          /\ dropped' = IF full THEN dropped \cup {Head(queue)} ELSE dropped
          /\ permit' = (permit \/ StorePermit)
     ELSE UNCHANGED <<queue, permit, dropped>>
  /\ pc' = "pop" /\ UNCHANGED <<finished, abandoned>>

File ==
  /\ pc = "file"
  /\ IF cancel THEN Back /\ UNCHANGED errors
     ELSE \/ ( (BoundLoadErrors => errors < MaxLoadErrors)              \* registry unreadable
               /\ errors' = (IF BoundLoadErrors THEN errors + 1 ELSE errors) /\ Back )
          \/ pc' = "filing" /\ UNCHANGED <<queue, permit, held, errors, finished, dropped, abandoned>>
  /\ UNCHANGED <<pushed, cancel, stops>>

\* on_report_processed_with: a stop between candidates returns false, so file()
\* hands the outcome back instead of counting it finished
Filed ==
  /\ pc = "filing" /\ Same /\ UNCHANGED cancel
  /\ IF ~cancel
     THEN /\ Finish /\ UNCHANGED abandoned
     ELSE IF MidBatchHandBack
          THEN Back
          ELSE /\ Finish /\ abandoned' = abandoned \cup {held}

\* LeaderRun::stop, and LeaderRun::start when this process leads again
Stop ==
  /\ ~cancel /\ stops < MaxStops /\ cancel' = TRUE /\ stops' = stops + 1
  /\ UNCHANGED <<pushed, queue, permit, pc, held, errors, finished, dropped, abandoned>>
Restart ==
  /\ RegainLeadership /\ pc = "exited" /\ cancel' = FALSE /\ pc' = "pop"
  /\ UNCHANGED <<pushed, queue, permit, held, stops, errors, finished, dropped, abandoned>>

Consumer == Pop \/ Await \/ Wake \/ File \/ Filed
Next == Enqueue \/ Consumer \/ Stop \/ Restart
Spec == Init /\ [][Next]_vars /\ WF_vars(Consumer) /\ WF_vars(Restart)

InQueue == {queue[i] : i \in DOMAIN queue}
\* a sleeping consumer never sits on a waiting batch
NoLostWakeup == pc = "wait" => queue = <<>>
\* every batch handed over is waiting, held, finished or counted as dropped
NothingVanishes == \A b \in 1..pushed :
  b \in InQueue \cup finished \cup dropped \/ b = held
\* a stopped task holds nothing, and what it held is queued, finished or counted
StopHandsBack == pc = "exited" => (held = 0 /\ \A b \in 1..pushed : b \in InQueue \cup finished \cup dropped)
NothingAbandoned == abandoned = {}
Drains == \A b \in 1..Batches : (b <= pushed) ~> (b \in finished \cup dropped)
=============================================================================
