# AND CHAIN after an error goes on with what the failed transaction ran with, not with the session's defaults.
# A savepoint's READ ONLY ends with the savepoint.
session s1
step serial	{ BEGIN ISOLATION LEVEL SERIALIZABLE, READ ONLY, DEFERRABLE; }
step plain	{ BEGIN; }
step late	{ SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY; }
step late0	{ BEGIN ISOLATION LEVEL REPEATABLE READ; }
step save	{ SAVEPOINT a; }
step subro	{ SET TRANSACTION READ ONLY; }
step back	{ ROLLBACK TO a; }
step err	{ SELECT 1/0; }
step rchain	{ ROLLBACK AND CHAIN; }
step cchain	{ COMMIT AND CHAIN; }
step show	{ SELECT current_setting('transaction_isolation') AS isolation, current_setting('transaction_read_only') AS read_only, current_setting('transaction_deferrable') AS deferrable; }
step rw	{ SET TRANSACTION READ WRITE; }
step end	{ COMMIT; }

permutation serial err rchain show err cchain show end show
permutation serial err err cchain rw show end
permutation plain late err rchain show end
permutation serial save err rchain show end
permutation serial save err back err cchain show end
permutation plain save subro err rchain show end
permutation serial err end plain err rchain show end
permutation plain save subro cchain show end
permutation late0 save subro rchain show end
