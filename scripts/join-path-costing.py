"""Exercise join path selection and statistics on a disposable database."""

import json
from hashlib import sha256

import psycopg


def check(c):
    c.execute("begin")
    answers, plans = sha256(), sha256()
    checked = 0
    try:
        c.execute("set local statement_timeout = '12s'")
        c.execute("set local max_parallel_workers_per_gather = 0")
        c.execute("set local plan_cache_mode = force_custom_plan")
        c.execute("create temporary table chain_source(id integer primary key, k integer, v integer)")
        c.execute("""insert into chain_source
                     select i, case when i%9 <> 1 then (i%17)-10 end, i%4
                     from generate_series(1,512) x(i)""")
        c.execute("create index on chain_source(k)")
        c.execute("create index on chain_source(v, id)")
        c.execute("create temporary table chain_link(id integer primary key, k integer, label text)")
        c.execute("""insert into chain_link
                     select i, case when i%5 <> 1 then ((i+9)%13)-6 end, 'link' || i::text
                     from generate_series(-7,900) x(i)""")
        c.execute("create index on chain_link(k, id)")
        c.execute("create temporary table chain_multi(id integer, rev integer, unique (id, rev))")
        c.execute("insert into chain_multi select i/3, i from generate_series(-33,720) x(i)")
        for t in ("chain_link", "chain_source", "chain_multi"):
            c.execute("analyze " + t)

        def run(query, params):
            nonlocal checked
            plan = c.execute("explain (format json) " + query, params, prepare=False).fetchone()[0]
            plans.update(json.dumps(plan, sort_keys=True, separators=(",", ":")).encode())
            a = c.execute(query, params, prepare=True).fetchall()
            b = c.execute(query, params, prepare=False, binary=True).fetchall()
            assert a == b
            answers.update(json.dumps(a, separators=(",", ":")).encode())
            checked += 1
            return a

        for n in (2, 3, 4):
            for dependent in (True, False):
                cols, joins = ["s.id"], []
                for i in range(n):
                    ref = f"l{i - 1}.k" if dependent and i else ("s.k" if i % 2 == 0 else "s.v")
                    cols.append(f"l{i}.label")
                    joins.append(f"left join chain_link l{i} on l{i}.id = {ref}")
                for order, cutoff in [("asc", 14), ("desc", 502), ("asc", 768)]:
                    q = f"""select {", ".join(cols)} from chain_source s {" ".join(joins)}
                           where s.id >= %s::integer order by s.id {order} limit 50"""
                    rows = run(q, (cutoff,))
                    wanted = sorted(range(cutoff, 513), reverse=order == "desc")[:50]
                    assert [row[0] for row in rows] == wanted
        for policy in ("on", "off"):
            c.execute("set local enable_memoize = " + policy)
            for kind in ("left join", "inner join"):
                for op in ("<", "<=", "=", ">", ">=", "<>"):
                    q = f"""select s.id, m.rev, l.label from chain_source s
                        {kind} chain_multi m on m.id=s.k
                        left join chain_link l on l.id=s.v
                        where s.k {op} %s::integer
                        order by s.id, m.rev nulls last limit 61"""
                    run(q, (-4,))
                for comparison in ("exists", "not exists"):
                    run(
                        f"""select id from chain_source s where {comparison}
                         (select from chain_multi m where m.id=s.k and m.rev > %s::integer)
                         order by id""",
                        (-9,),
                    )
        c.execute("set local enable_nestloop = off")
        c.execute("set local enable_hashjoin = off")
        for cap in (1, 50, 2000):
            rows = run(
                """select s.id,l.id from chain_source s left join chain_link l
                         on s.k=l.id order by s.id limit %s::bigint""",
                (cap,),
            )
            assert len(rows) == min(cap, 512)
    finally:
        c.execute("rollback")
    print("join selection", checked, answers.hexdigest()[:18], plans.hexdigest()[:18])


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
