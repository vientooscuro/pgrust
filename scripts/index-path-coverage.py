"""Compare complete plans (including costs) and actual rows for ordered lookups."""

import json
from hashlib import sha256

import psycopg


def fixture(db):
    db.execute("set local statement_timeout = '8s'")
    db.execute("set local max_parallel_workers_per_gather = 0")
    db.execute(
        "create temporary table fact_set(id int primary key,k int,v int,spare int,other int,keep int,b bool,payload text)"
    )
    db.execute("create temporary table dim_set(id int primary key,k int,v int,spare int,other int,label text)")
    db.execute(
        "insert into fact_set select i,case when i%7<>0 then i%19 end,i%13,case when i%5<>0 then i%5 end,i%11,i%3,i%2=0,i::text from generate_series(1,151) s(i)"
    )
    db.execute(
        "insert into dim_set select i,case when i%6<>0 then (i+3)%19 end,i%7,i%5,i%4,i::text from generate_series(1,17) r(i)"
    )
    for t in ("fact_set", "dim_set"):
        for c in ("k", "v", "spare", "other"):
            db.execute(f"create index {t}_{c} on {t}({c})")
        db.execute(f"analyze {t}")
    db.execute("create index fact_set_mixed on fact_set(v,spare desc nulls last,id asc)")
    db.execute("create index fact_set_only on fact_set(other) include (id,keep)")
    db.execute("create index fact_set_partial on fact_set((v+2)) where b")
    db.execute("create index fact_set_bool on fact_set(b)")


def request(depth, way="asc"):
    fields = "s.id,s.payload"
    body = " from fact_set s"
    left = "s"
    for i in range(depth):
        fields += f",r{i}.label"
        body += f" left join dim_set r{i} on r{i}.id={left}.k"
        left = f"r{i}"
    return f"select {fields}{body} where s.id>=3 order by s.id {way} limit 13"


def expected(depth, way):
    rows = []
    for i in range(3, 152) if way == "asc" else range(151, 2, -1):
        k = i % 19 if i % 7 else None
        row = [i, str(i)]
        for _ in range(depth):
            match = k is not None and 1 <= k <= 17
            row.append(str(k) if match else None)
            k = (k + 3) % 19 if match and k % 6 else None
        rows.append(tuple(row))
    return rows[:13]


def check(db):
    def observe(tag, sql):
        plan = db.execute("explain (format json, costs true) " + sql, prepare=False).fetchone()[0][0]["Plan"]
        rows = db.execute(sql, prepare=False).fetchall()
        raw = json.dumps([plan, rows], sort_keys=True, default=str).encode()
        print(tag, plan["Node Type"], len(rows), sha256(raw).hexdigest())
        return rows

    for depth in range(1, 5):
        way = "asc" if depth % 2 else "desc"
        assert observe(f"links_{depth}", request(depth, way)) == expected(depth, way)
    db.execute("set local enable_seqscan = off")
    db.execute("set local enable_bitmapscan = off")
    db.execute("set local enable_mergejoin = off")
    db.execute("set local enable_hashjoin = off")
    db.execute("set local enable_memoize = off")
    assert observe("nested", request(2)) == expected(2, "asc")
    assert observe(
        "lateral",
        "select s.id,s.payload,r.label from fact_set s left join lateral (select label from dim_set where id=s.k limit 1) r on true where s.id>=3 order by s.id asc limit 13",
    ) == expected(1, "asc")
    assert observe(
        "constant_ec", "select s.id,r.label from fact_set s join dim_set r on s.k=r.id where r.id=5 order by s.id"
    ) == [(i, "5") for i in range(1, 152) if i % 7 and i % 19 == 5]
    assert observe("covering", "select id,keep from fact_set order by other,id limit 10") == [
        (i, i % 3) for i in range(11, 111, 11)
    ]
    assert observe("partial_expr", "select id from fact_set where b and v+2=6 order by id") == [
        (i,) for i in range(1, 152) if i % 2 == 0 and i % 13 == 4
    ]
    assert observe("disjunct", "select id from fact_set where b or other=8 order by id") == [
        (i,) for i in range(1, 152) if i % 2 == 0 or i % 11 == 8
    ]
    asc = "select id,payload from fact_set where v=2 order by spare desc nulls last,id asc"
    desc = "select id,payload from fact_set where v=2 order by spare asc nulls first,id desc"
    rows = observe("forward", asc)
    assert rows == [(i, str(i)) for i in sorted(range(2, 152, 13), key=lambda i: (-(i % 5), i))]
    assert observe("backward", desc) == rows[::-1]
    db.execute("savepoint change")
    db.execute("drop index fact_set_mixed")
    assert observe("removed", asc) == rows
    db.execute("rollback to savepoint change")
    assert observe("restored", asc) == rows
    # Both 1 and 65 set the same bit. A collision must retain the full index search.
    db.execute("create temporary table wide_set(" + ",".join(f"c{i} int" for i in range(1, 67)) + ")")
    db.execute("insert into wide_set(c1,c65,c66) values (4,2,5),(2,null,9),(1,5,7)")
    for i in (1, 2, 3, 65):
        db.execute(f"create index wide_set_{i} on wide_set(c{i})")
    assert observe("collision", "select c1,c66 from wide_set order by c65 desc nulls last") == [
        (1, 7),
        (4, 5),
        (2, 9),
    ]


def check_edges(db):
    db.execute("set local statement_timeout = '8s'")
    db.execute("set local max_parallel_workers_per_gather = 0")
    db.execute("set local enable_seqscan = off")
    db.execute("set local enable_bitmapscan = off")
    db.execute("create temporary table edge_set(id int primary key, k int, v int, txt text)")
    for label, body in [("k", "(k desc nulls last,id)"), ("v", "(v) include(k)"), ("txt", '(txt collate "C")')]:
        db.execute(f"create index edge_set_{label} on edge_set{body}")

    def observe(tag, sql, bag=False):
        plan = db.execute("explain (format json, costs true) " + sql, prepare=False).fetchone()[0][0]["Plan"]
        rows = db.execute(sql, prepare=False).fetchall()
        if bag:
            rows.sort()
        raw = json.dumps([plan, rows], sort_keys=True, default=str).encode()
        print(tag, plan["Node Type"], len(rows), sha256(raw).hexdigest())
        return rows

    q = "select id,txt from edge_set order by k desc nulls last,id"
    rev = "select id,txt from edge_set order by k asc nulls first,id desc"
    assert not observe("empty_forward", q)
    assert not observe("empty_backward", rev)
    db.execute("insert into edge_set values(1,null,10,'a'),(2,3,20,'z'),(3,3,30,'r'),(4,1,40,'c')")
    db.execute("analyze edge_set")
    expect = [(2, "z"), (3, "r"), (4, "c"), (1, "a")]
    assert observe("order_only", q) == expect
    assert observe("order_only_reverse", rev) == expect[::-1]
    assert observe("cover_only", "select v,k from edge_set", True) == [(10, None), (20, 3), (30, 3), (40, 1)]
    assert observe("collation", 'select id from edge_set order by txt collate "C"') == [(1,), (4,), (3,), (2,)]
    assert observe("complex_ec", "select id from edge_set order by -(id+v)") == [(4,), (3,), (2,), (1,)]
    assert observe(
        "relabel",
        "select e.id,x.id from edge_set e left join edge_set x on e.txt::varchar(8)::text=x.txt order by e.id",
    ) == [(i, i) for i in range(1, 5)]


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        db.execute("begin")
        try:
            fixture(db)
            check(db)
            check_edges(db)
        finally:
            db.execute("rollback")
