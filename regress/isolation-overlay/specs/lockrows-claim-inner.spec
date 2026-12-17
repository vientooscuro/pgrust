# The locking mark is the inner index scan. The outer alias supplies the order.
setup
{
  create table claim_jobs (id int primary key, priority int, taken boolean);
  insert into claim_jobs select i, 100 - i, false from generate_series(1, 100) i;
  analyze claim_jobs;
  create table claim_groups (id int primary key);
  insert into claim_groups select i from generate_series(1, 31) i;
  analyze claim_groups;
}
teardown { drop table claim_jobs, claim_groups; }

session s1
setup { begin; }
step hold { select id from claim_jobs where id = 100 for update; }
step take { update claim_jobs set taken = true where id = 100; }
step finish { commit; }


session s2
setup { set enable_hashjoin = off; set enable_mergejoin = off; set join_collapse_limit = 1; }
step claim {
  with picked as (
    select j.id from claim_jobs as src join claim_jobs as j on j.id = src.id
    where src.priority < 4 and not j.taken
    order by src.priority limit 1 for update of j skip locked
  )
  update claim_jobs as t set taken = true from picked where t.id = picked.id returning t.id;
}
step waitclaim {
  with picked as (
    select j.id from claim_jobs as src join claim_jobs as j on j.id = src.id
    where src.priority < 4 and not j.taken
    order by src.priority limit 1 for update of j
  )
  update claim_jobs as t set taken = true from picked where t.id = picked.id returning t.id;
}

step claim_group {
  with picked as (
    select j.id, src.priority from claim_jobs as src join claim_jobs as j on j.id = src.id
    where src.priority < 4 and not j.taken
    order by src.priority limit 1 for update of j skip locked
  )
  update claim_jobs as t set taken = true from picked join claim_groups g on g.id = picked.priority
  where t.id = picked.id returning t.id, g.id;
}
step enable_hash { set enable_hashjoin = on; }

permutation enable_hash hold claim_group finish
permutation hold claim finish claim
permutation take waitclaim finish
