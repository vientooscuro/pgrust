# Rows moved out of a partitioned or inherited table by a data-modifying CTE that feeds an INSERT: the union over the leaves
# runs ahead of the INSERT, which only a function whose answer the INSERT moves (the transaction's id once assigned) could
# show (lowerv4 effects/visible/union.rs `reads_moves`). The CTE's own write is no such call.
setup
{
  CREATE TABLE mp(k int, g int, v int) PARTITION BY RANGE (k); CREATE TABLE mp0 PARTITION OF mp FOR VALUES FROM (0) TO (5); CREATE TABLE mp1 PARTITION OF mp FOR VALUES FROM (5) TO (100);
  CREATE TABLE mi(k int, v int); CREATE TABLE mi1() INHERITS (mi);
  CREATE TABLE ml(k int, v int); CREATE TABLE ms(id serial, k int, v int); CREATE TABLE mx(k int, v int, x xid8 DEFAULT pg_current_xact_id()); CREATE TABLE mb(k int, b boolean);
  INSERT INTO mp SELECT g, g % 3, g * 10 FROM generate_series(1, 9) g; INSERT INTO mi VALUES (1, 10); INSERT INTO mi1 VALUES (2, 20);
}
teardown { DROP TABLE mp, mi1, mi, ml, ms, mx, mb; }
session s1
step move { WITH d AS (DELETE FROM mp WHERE k < 7 RETURNING k, v) INSERT INTO ml SELECT k, v FROM d RETURNING *; }
step filtered { WITH d AS (DELETE FROM mp WHERE k < 7 AND v < 60 RETURNING k, v) INSERT INTO ml SELECT k, v FROM d; }
step serial { WITH d AS (DELETE FROM mp WHERE k < 7 RETURNING k, v) INSERT INTO ms(k, v) SELECT k, v FROM d RETURNING *; }
step update { WITH d AS (UPDATE mp SET v = v + 1 WHERE k < 7 RETURNING k, v) INSERT INTO ml SELECT k, v FROM d RETURNING *; }
step ownxid { WITH d AS (DELETE FROM mp WHERE k < 7 RETURNING k, v) INSERT INTO mx(k, v) SELECT k, v FROM d RETURNING k, x = pg_current_xact_id() AS own; }
step inherited { WITH d AS (DELETE FROM mi RETURNING k, v) INSERT INTO ml SELECT k, v FROM d RETURNING *; }
# the leaves' rows ask whether an id is assigned: answered as PostgreSQL does or refused (0A000)
step asked { WITH d AS (DELETE FROM mp WHERE k < 7 RETURNING k, pg_current_xact_id_if_assigned() IS NULL AS b) INSERT INTO mb SELECT k, b FROM d RETURNING *; }
step askedfirst { INSERT INTO mb SELECT k, pg_current_xact_id_if_assigned() IS NULL FROM mp WHERE k < 7; }
step rows { SELECT * FROM mp ORDER BY k; SELECT * FROM ml ORDER BY k; SELECT k, v FROM ms ORDER BY id; SELECT * FROM mi ORDER BY k; SELECT * FROM mb ORDER BY k; }
permutation move rows
permutation filtered rows
permutation serial rows
permutation update rows
permutation ownxid rows
permutation inherited rows
permutation asked rows
permutation askedfirst rows
