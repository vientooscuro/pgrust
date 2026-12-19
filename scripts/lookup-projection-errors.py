"""Check a lookup below an ordered page, including errors outside the page."""
from decimal import Decimal
import sys

import psycopg


TIME = """case when x.deadline is null then null::numeric
          else round((date_part('epoch', x.stamp - x.deadline) / 3600::float8)::numeric, 2) end"""
JSON = """jsonb_build_array(jsonb_build_object('ref'::text, jsonb_build_object('id'::text, x.id),
           'txt'::text, '<' || x.label || '>'))"""
JOIN = " from projected_src x left join projected_dim d on x.fk = d.id"
ORDER = " order by x.id limit 20 offset 2"


def query(expr, where="", order=ORDER):
    return "select x.id, d.title, " + expr + JOIN + where + order


def plan(db, statement):
    p = db.execute("explain (verbose, format json) " + statement).fetchone()[0][0]["Plan"]
    def find(node, left=False):
        if node["Node Type"] == "Sort" and left:
            return True
        return any(find(c, left or (i == 0 and node["Node Type"] == "Nested Loop"))
                   for i, c in enumerate(node.get("Plans", [])))
    return int(find(p))


def error(db, s, expected):
    db.execute("savepoint projected")
    try:
        db.execute(s).fetchall()
    except psycopg.Error as e:
        assert e.sqlstate == expected, (e.sqlstate, expected)
    else:
        raise AssertionError("missed off-page error " + expected)
    finally:
        db.execute("rollback to projected")
        db.execute("release projected")


def check(db, reference):
    db.execute("begin")
    try:
        for k, v in [
            ("statement_timeout", "'8s'"), ("timezone", "'UTC'"),
            ("max_parallel_workers_per_gather", "0"),
            ("enable_hashjoin", "off"), ("enable_mergejoin", "off"),
        ]:
            db.execute(f"set local {k} = {v}")
        db.execute("create temp table projected_src(id int, fk int, stamp timestamptz, deadline timestamptz, label text)")
        db.execute("create temp table projected_dim(id int primary key, title text)")
        db.execute("insert into projected_dim select i, 'd' || i::text from generate_series(1, 2048) i")
        db.execute("""insert into projected_src
                      select i, case when i % 13 = 0 then null when i % 7 = 0 then -1 else (i % 997) + 1 end,
                             timestamptz '2024-01-02 01:00:00+00',
                             case when i % 3 <> 0 then timestamptz '2024-01-01 01:00:00+00' end,
                             'l' || i::text from generate_series(1200, 1, -1) i""")
        for t in ("projected_src", "projected_dim"):
            db.execute("analyze " + t)

        def title(i):
            return None if i % 13 == 0 or i % 7 == 0 else "d" + str(i % 997 + 1)
        expected = list(range(3, 23))
        assert db.execute(query(TIME)).fetchall() == [
            (i, title(i), Decimal(24) if i % 3 else None) for i in expected
        ]
        assert db.execute(query(JSON)).fetchall() == [
            (i, title(i), [{"ref": {"id": i}, "txt": f"<l{i}>"}]) for i in expected
        ]
        shapes = tuple(plan(db, query(expr)) for expr in (TIME, JSON))
        if not reference:
            assert shapes == (1, 1), shapes

        # A bad value late in sort order is still part of the pre-sort input.
        db.execute("""update projected_src set deadline = case when id = 1199 then stamp - interval '1 hour' end,
                        label = case when id <> 1199 then label end""")
        zero = TIME.replace("3600::float8", "0::float8")
        bad_key = "jsonb_build_object(x.label, x.id)"
        for expr, code in ((zero, "22012"), (bad_key, "22023")):
            error(db, query(expr), code)
            assert not db.execute(query(expr, order=" order by x.id limit 0")).fetchall()
            assert len(db.execute(query(expr, " where x.id <> 1199")).fetchall()) == 20
            # The bad row has a valid match; reject it only after joining.
            rows = db.execute(query(expr, " where d.id is null")).fetchall()
            assert len(rows) == 20 and all(r[1] is None for r in rows)
        db.execute("savepoint empty")
        db.execute("delete from projected_dim")
        error(db, query(bad_key), "22023")
        db.execute("delete from projected_src")
        assert db.execute(query(bad_key)).fetchall() == []
        db.execute("rollback to empty")
        db.execute("release empty")
        # A matching index can stop without ever seeing id=1199.
        db.execute("create unique index on projected_src(id)")
        db.execute("set local enable_seqscan = off")
        assert len(db.execute(query(zero)).fetchall()) == 20
        assert len(db.execute(query(bad_key)).fetchall()) == 20
    finally:
        db.execute("rollback")


def merge_order(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '5s'")
        db.execute("set local enable_hashjoin = off")
        db.execute("set local enable_nestloop = off")
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute("create temporary table merge_source(fk int, label text)")
        db.execute("create temporary table page_dim(id int primary key, value int)")
        db.execute("insert into merge_source select j, case when j <> 1023 then 'ok' end from generate_series(1024,1,-1) j")
        db.execute("insert into page_dim select j, -j from generate_series(1,1024) j where j % 5 <> 0")
        db.execute("analyze merge_source")
        db.execute("analyze page_dim")
        statement = """select x.fk, d.value, jsonb_build_object(x.label,x.fk)
            from merge_source x left join page_dim d on x.fk=d.id order by x.fk limit 20"""
        p = db.execute("explain (format json) " + statement).fetchone()[0][0]["Plan"]
        path = []
        while p:
            path.append(p["Node Type"])
            p = next(iter(p.get("Plans", ())), None)
        assert "Merge Join" in path and "Sort" in path and path.index("Sort") > path.index("Merge Join")
        assert db.execute(statement).fetchall() == [
            (i, -i if i % 5 else None, {"ok":i}) for i in range(1,21)
        ]
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db, "--reference" in sys.argv[1:])
        merge_order(db)
