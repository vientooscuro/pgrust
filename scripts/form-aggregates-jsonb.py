"""Check reusable JSONB images and exact text extraction through the aggregate context."""

import psycopg


def check(db):
    db.execute("begin")
    db.execute("create temporary table values_to_wrap(i int, body jsonb, label text, instant timestamptz)")
    db.execute("alter table values_to_wrap alter column body set storage external")
    db.execute("alter table values_to_wrap alter column label set storage external")
    db.execute("""insert into values_to_wrap values
        (1, '{"x":[1,null,{"a":"b"}],"b":false}', 'ключ', '-infinity'),
        (2, '12.500', '', 'infinity'),
        (3, 'null', null, null),
        (4, '"test"', 'a', '2014-10-25 21:30:00+00'),
        (5, null, 'b', '2014-10-25 22:30:00+00'),
        (6, '[]', 'emoji🙂', null),
        (7, '{}', 'misc', null),
        (8, 'true', 'short', null),
        (9, '[1,2,3]', 'array', null)""")
    db.execute("""insert into values_to_wrap
        select 10, ('{"long":"' || repeat('bc',6000) || '"}')::jsonb, repeat('д',6000), null""")
    expected = [
        {"x": [1, None, {"a": "b"}], "b": False}, 12.5, None, "test", None,
        [], {}, True, [1, 2, 3], {"long": "bc" * 6000},
    ]
    labels = ["ключ", "", None, "a", "b", "emoji🙂", "misc", "short", "array", "д" * 6000]
    db.execute("set local plan_cache_mode=force_generic_plan")
    db.execute("""prepare aggregate_test(int) as
        select jsonb_agg(body order by i), jsonb_agg_strict(body order by i),
            jsonb_agg(jsonb_build_object('label'::text, label, 'body'::text, body) order by i)
        from values_to_wrap where i<=$1""")
    for n in (10, 2, 0, 10):
        arr, strict, objs = db.execute(f"execute aggregate_test({n})").fetchone()
        assert arr == (expected[:n] or None)
        assert strict == ([x for k, x in enumerate(expected[:n]) if k != 4] or None)
        assert objs == ([{"label": l, "body": v} for l, v in zip(labels[:n], expected)] or None)
    db.execute("deallocate aggregate_test")

    # Exercise both the JEntry stride and a group reset with an input that
    # changes on every row. One deep value needs the ordinary building path.
    db.execute("create temporary table wrapped(g int, n int, v jsonb)")
    db.execute("""insert into wrapped
        select i / 40, i, jsonb_build_object('x'::text, i, 'nested'::text, '[1,2,3]'::jsonb)
        from generate_series(0,119) as s(i)""")
    db.execute("""update wrapped set v='[[[[[{"k":10}]]]]]' where n=80""")
    query = """select g, jsonb_agg(v order by n), jsonb_agg(jsonb_build_object(
        'item'::text,v, 'item'::text,jsonb_build_array(v)) order by n)
        from wrapped group by g order by g"""
    groups = db.execute(query).fetchall()
    assert len(groups) == 3
    for g, values, objects in groups:
        items = [{"x": i, "nested": [1, 2, 3]} for i in range(g*40, g*40 + 40)]
        if g == 2:
            items[0] = [[[[[{"k": 10}]]]]]
        assert values == items
        assert objects == [{"item": [v]} for v in items]

    db.execute("set local timezone='Europe/Moscow'")
    stamps = db.execute("""select jsonb_build_array(instant, label)
        from values_to_wrap where i<=5 order by i""").fetchall()
    assert [e[0][0] for e in stamps] == [
        "-infinity", "infinity", None, "2014-10-26T01:30:00+04:00", "2014-10-26T01:30:00+03:00"
    ]
    assert db.execute("""select jsonb_build_object('key'::text, label, 'key'::text, 'last'::text)
        from values_to_wrap where i=3""").fetchone() == ({"key": "last"},)
    assert db.execute("select jsonb_agg_strict(body) from values_to_wrap where i=5").fetchone() == ([],)
    for expression in ("jsonb_build_object(null::text,label)", "jsonb_build_object(label,body,label)"):
        db.execute("savepoint fault")
        try:
            db.execute("select " + expression + " from values_to_wrap where i=2").fetchall()
        except psycopg.errors.InvalidParameterValue:
            db.execute("rollback to savepoint fault")
        else:
            raise AssertionError("invalid object key or argument list ignored")
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
    print("jsonb aggregate checks passed")
