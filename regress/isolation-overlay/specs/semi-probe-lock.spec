# A recheck must keep the original reference rows, even if a changed key would
# match a different row in the original inner table. Expected output from PostgreSQL 19.
setup
{
  create table spk_o (k int);
  insert into spk_o values (1), (2), (3), (4), (5), (null);
  create table spk_u (v int);
  insert into spk_u values (2);
  create table spk_b (v int);
  insert into spk_b select generate_series(0, 60);
  insert into spk_b values (null), (null);
  analyze spk_o;
  analyze spk_u;
  analyze spk_b;
}
teardown { drop table spk_o, spk_u, spk_b; }

session writer
step larger { insert into spk_o select i + 6 from generate_series(1, 100) i; analyze spk_o; }
step addkey { insert into spk_u values (10); analyze spk_u; }
step keep { begin; update spk_o set k = k where k = 2; update spk_u set v = 3; update spk_b set v = v + 1; }
step move { begin; update spk_o set k = 3 where k = 2; }
step done { commit; }
step undo { rollback; }

session reader
setup { set enable_nestloop = off; set enable_mergejoin = off; set enable_hashagg = off; }
step rc { begin isolation level read committed; }
step ser { begin isolation level serializable; }
step getrow { select o.k from spk_o o where o.k in (select u.v % 7 from spk_u u where exists (select 1 from spk_b b where b.v % 5 = u.v % 7)) for update of o; }
step checked { select o.k from spk_o o where o.k <> 3 and o.k in (select u.v % 7 from spk_u u where exists (select 1 from spk_b b where b.v % 5 = u.v % 7)) for update of o; }
step finish { rollback; }

permutation keep rc getrow done finish
permutation keep ser getrow done finish
permutation keep rc getrow undo finish
permutation keep ser getrow undo finish
permutation addkey move rc getrow done finish
permutation addkey move ser getrow done finish
permutation larger move rc checked done finish
permutation larger keep rc checked done finish
