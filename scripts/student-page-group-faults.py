"""Plain grouping must preserve faults in unused non-unique LEFT inputs."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("create temporary table page_owner(id int primary key)")
    db.execute("create temporary table page_fact(id int primary key, owner_id int, label text)")
    db.execute("insert into page_owner select i from generate_series(1,64) g(i)")
    db.execute("insert into page_fact select i,i/4,case when i%2=0 then 'A' else 'B' end from generate_series(4,259) g(i)")
    db.execute("create index on page_fact(owner_id)")
    for table in ("page_owner", "page_fact"):
        db.execute("analyze " + table)
    # Force demand-driven lookups. An empty outer never opens a materialized CTE.
    for flag in ("hashjoin", "mergejoin", "material", "seqscan", "bitmapscan"):
        db.execute("set local enable_" + flag + " = off")

    def grouped(source, clause, prefix="", bounds="p.id between 1 and 3"):
        return prefix + f"""
            select p.id from page_owner p
            left join {source} f on f.owner_id=p.id and ({clause})
            where {bounds} group by p.id order by p.id
        """

    safe = grouped("page_fact", "f.id > 0")
    assert db.execute(safe).fetchall() == [(1,), (2,), (3,)]
    plan = db.execute("explain (format json) " + safe).fetchone()[0][0]["Plan"]
    assert "page_fact" not in str(plan)
    fault = "100/(id-4)>0"
    masked = "case when id>4 then 100/(id-4)>0 else false end"
    body = "(select id, owner_id from page_fact where " + fault + " offset 0)"
    cte = "with facts as materialized (select id, owner_id from page_fact where " + fault + ")"
    inputs = [
        ("join", "page_fact", "100/(f.id+p.id-5)>0", ""),
        ("filter", "page_fact", "100/(f.id-4)>0", ""),
        ("subquery", body, "true", ""),
        ("cte", "facts", "true", cte),
        ("initplan", "page_fact", "f.id>(select 100/(k.id-4) from page_fact k where k.id=4)", ""),
    ]
    # The consumer can belong to a child query of the WITH. An
    # unreferenced producer is harmless, but it must not be read.
    parent = """
        with facts as materialized (select owner_id,id from page_fact group by owner_id,id)
        select y.id from (
            select p.id from page_owner p left join facts f on f.owner_id=p.id
            where p.id<=3 group by p.id offset 0
        ) y order by y.id
    """
    assert db.execute(parent).fetchall() == [(1,), (2,), (3,)]
    plan = db.execute("explain (format json) " + parent).fetchone()[0][0]["Plan"]
    assert "CTE Scan" not in str(plan)

    # An unprocessed literal IN list in a sibling subquery used to keep
    # even the unrelated materialized producer in this join tree.
    members = """
        with facts as materialized (select owner_id,label from page_fact group by owner_id,label),
        allowed as (select owner_id,id from page_fact where label in ('A'::text,'B'::text) group by owner_id,id),
        rejected as (select owner_id,id from page_fact where not (label in ('A'::text,'B'::text)) group by owner_id,id)
        select y.id from (
            select p.id from page_owner p
            left join facts f on f.owner_id=p.id
            left join allowed a on a.owner_id=p.id and a.id>=null::int
            left join rejected b on b.owner_id=p.id and b.id<=null::int
            where p.id<=3 group by p.id offset 0
        ) y order by y.id
    """
    for bound in ("null::int", "2::int"):
        query = members.replace("null::int", bound)
        assert db.execute(query).fetchall() == [(1,), (2,), (3,)]
        plan = db.execute("explain (format json) " + query).fetchone()[0][0]["Plan"]
        assert "CTE Scan" not in str(plan)
        outer = [c for c in plan.get("Plans", []) if c.get("Parent Relationship") != "InitPlan"]
        assert all("page_fact" not in str(c) for c in outer)

    missed = []

    def require_fault(sql, name):
        db.execute("savepoint visible")
        try:
            db.execute(sql).fetchall()
        except psycopg.errors.DivisionByZero:
            db.execute("rollback to visible")
        else:
            missed.append(name)

    require_fault(parent.replace("from page_fact group", "from page_fact where " + fault + " group"), "parent CTE")
    for predicate in (
        "label in ('Z'::text,(100/(id-4))::text)",
        "(100/(id-4))::text in ('A'::text,'B'::text)",
    ):
        failing = "(select owner_id,id from page_fact where " + predicate + " group by owner_id,id)"
        require_fault(grouped(failing, "true"), predicate)
    for name, source, clause, prefix in inputs:
        assert db.execute(grouped(source, clause, prefix, "p.id<0")).fetchall() == []
        if name == "join":
            assert db.execute(grouped(source, clause, prefix, "p.id>=2 and p.id<=3")).fetchall() == [(2,), (3,)]
        if name in ("subquery", "cte"):
            guarded = grouped(source.replace(fault, masked), clause, prefix.replace(fault, masked))
            assert db.execute(guarded).fetchall() == [(1,), (2,), (3,)]
        elif name == "filter":
            guarded = grouped(source, masked.replace("id", "f.id"), prefix)
            assert db.execute(guarded).fetchall() == [(1,), (2,), (3,)]
        require_fault(grouped(source, clause, prefix), name)
    db.execute("rollback")
    assert not missed, missed


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
