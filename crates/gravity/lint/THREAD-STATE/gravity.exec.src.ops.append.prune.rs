gravity/exec/src/ops/append/prune.rs	DECIDING	admission	scope:Decided	leader	initial pruning: DECISIONS' length; Decided's drop stores it
gravity/exec/src/ops/append/prune.rs	DECISIONS	admission	scope:Decided	leader	initial pruning: the running executions' initial pruning by plan address and params handle (D2578); each run's Decided takes its own out on return or unwind; at most one per running execution, session_end clears the rest
gravity/exec/src/ops/append/prune.rs	NEXT_DECISION	admission	exit	leader	initial pruning: monotonic decision id; never reset
gravity/exec/src/ops/append/prune.rs	PINNED	admission	at:session_end	leader	initial pruning: PINS' length; pin_key / unpin_key store it, session_end zeroes it
gravity/exec/src/ops/append/prune.rs	PINS	admission	at:session_end	leader	initial pruning: EXPLAIN ANALYZE's pins by plan address; unpinned at the desc's finish, end or free; at most PRUNE_PINS_MAX (64), session_end clears the rest
gravity/exec/src/ops/append/prune.rs	LEFT	admission	test	test	initial pruning: a decision the test leaves to the thread's end (cfg(test) module)
