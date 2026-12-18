"""Run against an isolated database. Only temporary objects are used."""
import psycopg


def walk(node):
    yield node
    for child in node.get("Plans", []):
        yield from walk(child)


def check(db, plans):
    def nodes(q):
        return list(walk(db.execute("explain (format json) " + q).fetchone()[0][0]["Plan"]))

    def rows(q):
        return db.execute(q).fetchall()

    missing = set()
    db.execute("begin")
    try:
        db.execute("create temporary table slots(id int primary key, block int, flag boolean)")
        db.execute("create temporary table visits(id int primary key, slot int, action int, token text)")
        db.execute("create index visits_slot on visits(slot)")
        db.execute("create index visits_action on visits(action)")
        db.execute("insert into slots values (1, 5, true), (2, 6, false), (3, 5, null), (4, 6, true)")
        db.execute("""insert into visits values (1, 1, 6, null), (2, 1, 6, null), (3, 2, 5, 'a'),
                    (4, null, 5, 'a'), (5, null, 5, null), (6, 9, 7, 'a'), (7, null, null, null)""")
        db.execute("insert into visits select i, null, i, null from generate_series(101, 12100) i")
        for name in ("slots", "visits"):
            db.execute(f"analyze {name}")
        base = " from slots s full join visits v on v.slot = s.id "
        order = " order by s.id, v.id"
        hit = "v.action = 5 and v.slot is null and v.token is not null"
        for pred in (f"s.block = 5 or ({hit})", f"({hit}) or s.block = 5"):
            query = "select s.id, v.id" + base + "where " + pred + order
            assert rows(query) == [(1, 1), (1, 2), (3, None), (None, 4)]
            if plans and not any(n["Node Type"] == "BitmapOr" for n in nodes(query)):
                missing.add("full join scans unmatched null keys")
        assert rows("select count(*)" + base + "where s.block is null or v.action = 5") == [(12005,)]
        assert rows("select count(*)" + base + "where s.block = 5 or v.slot is null") == [(12007,)]
        on = base + f"and (s.block = 5 or ({hit}))"
        assert rows("select count(*)" + on) == [(12010,)]
        # The CASE belongs to the filter. Its null result remains visible
        # under NOT, in the projection, and with a true ELSE clause.
        join = " from visits v left join slots s on s.id = v.slot "
        guard = "case when v.slot is not null then s.flag end"
        q = "select v.id" + join + "where " + guard + " order by v.id"
        assert rows(q) == [(1,), (2,)]
        assert rows("select v.id" + join + "where not (" + guard + ")") == [(3,)]
        assert rows("select " + guard + join + "where v.id = 4") == [(None,)]
        assert rows("select count(*)" + join + "where case when v.slot is not null then s.flag else true end") == [(12005,)]
        if plans and not any("is not null" in n.get("Index Cond", "").lower() and n.get("Index Name") == "visits_slot"
                             for n in nodes(q)):
            missing.add("case guard did not reach scan")
        assert not missing, missing
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn, conn.execute("select current_setting('pgrust.point_path', true)").fetchone()[0] is not None)
    print("Null guard checks passed")
