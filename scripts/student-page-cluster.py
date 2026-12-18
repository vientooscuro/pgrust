"""Clustered late keys warrant a sort before lookups, early and dispersed keys do not."""
import psycopg


def walk(plan):
    yield plan
    for child in plan.get("Plans", ()):
        yield from walk(child)


def check(db):
    db.execute("begin")
    db.execute("create temp table dimensions(id int primary key, clustered int, spread int, inverse int)")
    db.execute("insert into dimensions select i,i/1000,i%8,7-i/1000 from generate_series(0,7999) g(i)")
    db.execute("create temp table facts(id int primary key, dimension int not null, display int not null, cost int)")
    db.execute("insert into facts select i,i/16,i%2048,i/23 from generate_series(0,127999) g(i)")
    db.execute("create index facts_dimension on facts(dimension)")
    db.execute("create temp table labels(id int primary key, label text)")
    db.execute("insert into labels select i,i::text from generate_series(0,2047) g(i)")
    db.execute("analyze facts")
    db.execute("analyze labels")

    def page(field, key, desc, expected, generic=False):
        order = "desc" if desc else "asc"
        sql = f"""
            select f.id, f.cost, c.id, l.label from facts f
            join dimensions c on c.id=f.dimension
            left join labels l on l.id=f.display
            where c.{field}={'$1' if generic else key} order by f.id {order} limit 50
        """
        if generic:
            db.execute("set local plan_cache_mode=force_generic_plan")
            db.execute("prepare page(int) as " + sql)
            sql = f"execute page({key})"

        rows = []
        for i in (reversed(range(128000)) if desc else range(128000)):
            c = i // 16
            if {"clustered": c // 1000, "spread": c % 8, "inverse": 7 - c // 1000}[field] == key:
                rows.append((i, i // 23, c, str(i % 2048)))
            if len(rows) == 50:
                break
        assert db.execute(sql).fetchall() == rows
        if expected is None:
            return
        plan = db.execute("explain (analyze, timing off, format json) " + sql).fetchone()[0][0]["Plan"]
        sort = next((n for n in walk(plan) if n["Node Type"] == "Sort"), None)
        if expected == "sort":
            assert sort and {n.get("Relation Name") for n in walk(sort) if "Relation Name" in n} == {"facts", "dimensions"}
        else:
            fact = next(n for n in walk(plan) if n.get("Relation Name") == "facts")
            assert sort is None and fact["Node Type"] == "Index Scan"
            assert fact["Actual Loops"] == 1 and fact["Actual Rows"] == expected

    page("clustered", 7, False, None)
    db.execute("analyze dimensions")
    for desc in (False, True):
        first, last = (7, 0) if desc else (0, 7)
        page("clustered", last, desc, "sort")
        page("inverse", first, desc, "sort")
        page("clustered", first, desc, 50)
        page("spread", last, desc, 498)
    # A generic parameter cannot identify the relevant end of the MCV distribution.
    page("clustered", 7, False, 112050, generic=True)
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
