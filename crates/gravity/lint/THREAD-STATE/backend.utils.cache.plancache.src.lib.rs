backend/utils/cache/plancache/src/lib.rs	CACHE	pgport	at:ReleaseAllCachedPlansAtExit	leader	plans are the leader's; cached plan sources / plans, freed by ReleaseAllCachedPlansAtExit at backend exit
backend/utils/cache/plancache/src/lib.rs	PLAN_CACHE_MODE	pgport	at:init_seams	leader	plans are the leader's; plan_cache_mode GUC storage, written by the set accessor init_seams installs (SET / RESET / revert)
backend/utils/cache/plancache/src/lib.rs	INVAL_COUNTER	pgport	exit	leader	plans are the leader's; monotonic plancache invalidation counter
backend/utils/cache/plancache/src/lib.rs	DISCARD_BUMPS	pgport	exit	leader	plans are the leader's; the moves of INVAL_COUNTER by a DISCARD ALL that kept the parked unnamed statements
backend/utils/cache/plancache/src/lib.rs	DISCARDED_AT	pgport	exit	leader	plans are the leader's; the plan settings' generation at the last DISCARD ALL (a new registry moves it, so the next session's first one resets whole)
