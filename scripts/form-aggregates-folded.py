"""Sharing lower() across scalar lookups preserves scalar cardinality and ACLs."""
import psycopg
import sys


def nodes(p):
    yield p
    for child in p.get("Plans", []):
        yield from nodes(child)


def check(db, plans=True):
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("create temporary table fold_keys(id integer primary key,k text,other text)")
    db.execute("insert into fold_keys select i,'Code '||i,'Alias '||i from generate_series(1,400) i")
    db.execute("insert into fold_keys values (401,null,null),(402,'Dup',null),(403,'dUP',null),(404,'',null)")
    db.execute("analyze fold_keys")

    def scalar(key, col="k", rel="fold_keys"):
        return f"(select id from {rel} where lower({col})='{key}')"

    def statement(*cols):
        return "select " + ", ".join(cols)

    def plan(q, expected):
        if plans:
            root = db.execute("explain (format json) " + q).fetchone()[0][0]["Plan"]
            reads = sum(n["Node Type"] == "CTE Scan" for n in nodes(root))
            assert reads == expected, f"expected {expected} shared readers, got {reads}"
            if expected:
                assert sum(n["Node Type"] == "Seq Scan" for n in nodes(root)) == 1

    a, b, c, d = [scalar(k) for k in ("code 1", "code 2", "absent", "")]
    vals = statement(a, b, c, d)
    expected = (1, 2, None, 404)
    assert db.execute(vals).fetchone() == expected
    plan(vals, 4)
    obj = statement(a, b, f"jsonb_build_object('value'::text,{c})", d) + " limit 50"
    assert db.execute(obj).fetchone() == (1, 2, {"value": None}, 404)
    plan(obj, 4)
    dated = statement(a, b, f"jsonb_build_object('date'::text,$1,'value'::text,{c})", d)
    db.execute("set local plan_cache_mode=force_generic_plan")
    db.execute("prepare folded_date(date) as " + dated)
    plan("execute folded_date(null)", 4)
    for val in ("null", "'2000-02-29'", "'infinity'"):
        row = db.execute(f"execute folded_date({val})").fetchone()
        assert row == (1, 2, {"date": None if val == "null" else val[1:-1], "value": None}, 404)
    db.execute("deallocate folded_date")
    db.execute("set local plan_cache_mode=auto")
    for col in ('k collate "C"', 'k collate "POSIX"', "other"):
        mixed = statement(a, b, c, scalar("code 1", col))
        assert db.execute(mixed).fetchone() == (1, 2, None, None if col == "other" else 1)
        plan(mixed, 0)
    plan(statement(a, b), 0)
    plan(statement(a, b, c, "(select id from fold_keys where lower(k) is null)"), 0)
    dup = scalar("dup")
    skip = statement(a, b, c, f"case when false then {dup} end")
    assert db.execute(skip).fetchone() == (1, 2, None, None)
    plan(skip, 0)
    db.execute("create temporary sequence folded_calls")
    volatile = statement(a, b, c, "nextval('folded_calls')")
    plan(volatile, 0)
    assert db.execute(volatile).fetchone() == (1, 2, None, 1)
    empty = statement(a, b, dup) + " limit 0"
    plan(empty, 0)
    assert db.execute(empty).fetchall() == []
    plan(vals + " where false", 0)
    assert db.execute(vals + " where false").fetchall() == []
    db.execute("savepoint two_matches")
    try:
        db.execute(statement(a, b, dup)).fetchall()
    except psycopg.errors.CardinalityViolation:
        db.execute("rollback to savepoint two_matches")
    else:
        raise AssertionError("lost scalar cardinality error")

    db.execute("prepare folded_rebind as " + vals)
    assert db.execute("execute folded_rebind").fetchone() == expected
    db.execute("update fold_keys set k='absent' where id=1")
    assert db.execute("execute folded_rebind").fetchone() == (None, 2, 1, 404)
    db.execute("update fold_keys set k='Code 1' where id=1")
    db.execute("create index folded_idx on fold_keys(lower(k))")
    db.execute("analyze fold_keys")
    plan(vals, 0)
    assert db.execute("execute folded_rebind").fetchone() == expected
    db.execute("drop index folded_idx")
    db.execute("deallocate folded_rebind")
    db.execute("alter table fold_keys enable row level security")
    plan(vals, 0)
    db.execute("alter table fold_keys disable row level security")
    db.execute("truncate fold_keys")
    db.execute("analyze fold_keys")
    plan(vals, 0)
    assert db.execute(vals).fetchone() == (None, None, None, None)
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db, "oracle" not in sys.argv)
    print("folded scalar checks passed")
