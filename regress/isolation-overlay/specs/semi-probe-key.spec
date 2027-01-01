# The planner may take an upper hash key from the probing side of a Hash Right Semi Join.
# The first matching row supplies that value, even when many probes hit the same build row.
# Expected output from PostgreSQL 19.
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

session s
step nested { select o.k from spk_o o where o.k in (select u.v % 7 from spk_u u where exists (select 1 from spk_b b where b.v % 5 = u.v % 7)); }
step filtered { select o.k from spk_o o where o.k in (select u.v % 7 from spk_u u where u.v is not null and exists (select 1 from spk_b b where b.v is distinct from (select v from spk_u) and b.v % 5 = u.v % 7)); }
step anti { select coalesce(o.k, -1) as k from spk_o o where not exists (select 1 from spk_u u where u.v % 7 = o.k and exists (select 1 from spk_b b where b.v % 5 = u.v % 7)) order by 1; }
step limited { select o.k from spk_o o where o.k in (select u.v % 7 from spk_u u where exists (select 1 from spk_b b where b.v % 5 = u.v % 7)) limit 1; }
step folded { select any_value(o.k) from spk_o o where o.k in (select u.v % 7 from spk_u u where exists (select 1 from spk_b b where b.v % 5 = u.v % 7)); }
step stored { with x as materialized (select o.k from spk_o o where o.k in (select u.v % 7 from spk_u u where exists (select 1 from spk_b b where b.v % 5 = u.v % 7))) select sum(k) from x; }
step more { insert into spk_u values (9), (10), (12), (null); insert into spk_o values (2); analyze spk_u; analyze spk_o; }
step repeated { select o.k, count(*) from spk_o o where o.k in (select u.v % 7 from spk_u u where exists (select 1 from spk_b b where b.v % 5 = u.v % 7)) group by o.k order by 1; }
step emptyprobe { select o.k from spk_o o where o.k in (select u.v % 7 from spk_u u where exists (select 1 from spk_b b where b.v % 5 = u.v % 7 and b.v is null)); }

permutation nested filtered anti limited folded stored more repeated emptyprobe
