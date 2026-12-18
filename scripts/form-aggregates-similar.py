"""Compare whole-match predicates, fallback and span semantics on changing inputs."""

import psycopg


def check(db):
    db.execute("begin")
    db.execute("set local plan_cache_mode=force_generic_plan")
    db.execute("""prepare test_match(text, text) as
        select $1 similar to $2,
            $1 collate "C" similar to $2,
            $1 not similar to $2""")
    cases = [
        ("ab", "%ab%", True),
        ("abc", "%ab[ =]*c%", True),
        ("aba=ab ==c", "%ab[ =]*c%", True),
        ("\nα\nabb  =c💡\n", "%ab[ =]*c%", False),
        ("\nα\nab  =c💡\n", "%ab[ =]*c%", True),
        ("\nα\nab\t=c💡\n", "%ab[ =]*c%", False),
        ("xxaxxx", "%a[x]*x%", True),
        ("ab\x01c", "%ab\x01c%", True),
        ("ж🙂x🙂", "%ж[🙂]*x%", True),
        ("underscore_", r"%score\_%", True),
        ("alpha", "%[a-c]*lpha%", True),
        ("xx", "%%", True),
        ("", "%abc%", False),
        ("", "%[ =]*%", True),
        ("sss", "%(s|d)%", True),
        (None, "%ab%", None),
        ("abc", None, None),
    ]
    for i, (data, pattern, expected) in enumerate(cases + cases[1:3]):
        result = db.execute(
            "execute test_match(%s,%s)", (data, pattern)
        ).fetchone()
        assert result == (expected, expected, None if expected is None else not expected), i

    db.execute("savepoint broken")
    try:
        db.execute("execute test_match('ab','%a[unterminated%')").fetchone()
    except psycopg.errors.InvalidRegularExpression:
        db.execute("rollback to savepoint broken")
    else:
        raise AssertionError("invalid class accepted")
    assert db.execute("execute test_match('abc','%ab[ =]*c%')").fetchone() == (True, True, False)
    db.execute("deallocate test_match")
    query = """select v ~ '^(?:.*ab[ =]*c.*)$', v ~* '^(?:.*ab[ =]*c.*)$',
        substring(v from '^(?:.*ab[ =]*c.*)$')
        from (values ('xxab = c!'), ('xxAB===c!')) as inp(v)"""
    assert db.execute(query).fetchall() == [(True, True, 'xxab = c!'), (False, True, None)]
    if db.execute("select exists(select from pg_collation where collprovider='i')").fetchone()[0]:
        db.execute("create collation pg_temp.nondet (provider=icu, locale='und', deterministic=false)")
        db.execute("savepoint nondeterministic")
        try:
            db.execute("select 'abc' collate pg_temp.nondet similar to '%ab[ =]*c%'").fetchone()
        except psycopg.errors.FeatureNotSupported:
            db.execute("rollback to savepoint nondeterministic")
        else:
            raise AssertionError("nondeterministic collation accepted")
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, cursor_factory=psycopg.ClientCursor, prepare_threshold=None) as db:
        check(db)
    print("similar predicate checks passed")
