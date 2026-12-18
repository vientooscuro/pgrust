"""A late IS NOT NULL may reject a complete heap tuple before its variable-width prefix."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("set local plan_cache_mode=force_generic_plan")
    db.execute("""
        create temporary table tags (
            id int, enabled bool, hidden bool, category text not null,
            a text, legacy text, b text, c text, d text, e text, f text,
            g text, h text, i text, j text)
    """)
    db.execute("insert into tags values (0,true,false,'x',null,'old')")
    db.execute("alter table tags drop column legacy")
    db.execute("alter table tags add column token text default 'present'")
    db.execute("alter table tags add column extra text")
    db.execute("""
        insert into tags
        select n, n%13<>0, case when n%11<>0 then n%7=0 end,
            case when n%2=0 then 'x' else 'y' end, 'a', 'b',
            case when n%5=0 then repeat('x',10000) end,
            case when n%3=0 then '' else repeat('d', n%263) end,
            'e', null, 'g', 'h', null, 'j',
            case when n%17=0 then n::text end,
            case when n%19=0 then 'after' end
        from generate_series(1,1536) as g(n)
    """)
    db.execute("analyze tags")
    tag = "enabled and not hidden and token is not null and category=$1"
    db.execute(f"prepare list(text) as select id,token,category,extra from tags where {tag} order by id")

    def expected(category):
        out = [(0, "present", "x", None)] if category == "x" else []
        out += [(i, str(i), category, "after" if i%19==0 else None)
                for i in range(17, 1537, 17) if i%13 and i%11 and i%7 and category==("x" if i%2==0 else "y")]
        return out

    for cat in ("x", "y", "x"):
        assert db.execute(f"execute list('{cat}')").fetchall() == expected(cat)
    assert not db.execute("execute list(null)").fetchall()
    db.execute("deallocate list")
    for col, count in (("token", 1+1536//17), ("extra", 1536//19)):
        q = f"select count(*),sum(id) from tags where {col} is not null"
        step = 17 if col == "token" else 19
        assert db.execute(q).fetchone() == (count, sum(range(step,1537,step)))
        plan = db.execute("explain (analyze,format json,timing off) "+q).fetchone()[0][0]["Plan"]
        scan = next(x for x in plan["Plans"] if x["Node Type"]=="Seq Scan")
        assert scan["Actual Rows"] == count
        assert scan["Rows Removed by Filter"] == 1537-count
    # Branches other than a top-level null test still need their values.
    assert db.execute("select count(*) from tags where token is not null or id=1").fetchone() == (2+1536//17,)
    assert db.execute("select count(*) from tags where coalesce(token, 'x') is not null").fetchone() == (1537,)
    db.execute("create temporary sequence seen")
    assert db.execute("""
        select count(*) from tags where
          case when nextval('seen')>0 then token is not null else false end
    """).fetchone() == (1+1536//17,)
    assert db.execute("select last_value from seen").fetchone() == (1537,)
    db.execute("savepoint raises")
    try:
        db.execute("select count(*) from tags where case when token is null then 1/(id-id)=0 else token is not null end")
    except psycopg.Error as e:
        assert e.sqlstate == "22012"
    else:
        raise AssertionError("division by zero did not run")
    db.execute("rollback to raises")
    # Both the guarded datum and the following cell must be decoded at
    # their true offsets for short, aligned and external varlenas.
    db.execute("alter table tags alter column token set storage external")
    sizes = (0, 1, 126, 127, 240, 14001)
    for i, size in enumerate(sizes):
        db.execute("""
            insert into tags(id, category, a, j, token, extra)
            values (%s, 'z', 'a', 'xyz', repeat('v',%s), %s)
        """, (2000+i, size, f"after{i}"))
    db.execute("insert into tags(id,category,token,extra) values(2100,'z',null,'ignored')")
    for projection in ("token", "token,extra"):
        rows = db.execute(
            f"select {projection} from tags where token is not null and category='z' order by id"
        ).fetchall()
        count = 1 if projection == "token" else 2
        assert rows == [("v"*size, f"after{i}")[:count] for i, size in enumerate(sizes)]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
    print("heap presence checks passed")
