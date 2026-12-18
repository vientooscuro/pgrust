"""Price an ordered input when a skewed index probe exceeds the join estimate."""
from collections import Counter

import psycopg


def check(db):
    db.execute("begin")
    db.execute("create temporary table page_owner(id int primary key, label text)")
    db.execute("create temporary table page_purchase(id int primary key, owner_id int, deleted bool, stamp int, debit int, credit int, partner int)")
    db.execute("create temporary table page_item(id int primary key, label text)")
    db.execute("insert into page_owner select i, 'label/' || i::text from generate_series(1,2048) g(i)")
    db.execute("""
        insert into page_purchase
        select i, case when i<=1600 then 10 else i%509+1 end, i%7=0, i%43,
               i%1024+1, (i*31)%1024+1, case when i%11<>0 then i%513+1 end
        from generate_series(1,7500) g(i)
    """)
    db.execute("insert into page_item select i, 'item/' || i::text from generate_series(1,1024) g(i) where i%19<>0")
    db.execute("create index on page_purchase(owner_id)")
    for table in ("page_owner", "page_purchase", "page_item"):
        db.execute("analyze " + table)
    query = """
        select t.id, d.label, c.label, p.label
        from page_purchase t join page_owner o on o.id=t.owner_id
        left join page_item d on d.id=t.debit
        left join page_item c on c.id=t.credit
        left join page_item p on p.id=t.partner
        where o.label='label/10'
    """
    sort = " order by t.deleted, t.stamp desc"
    order = sort + ", t.id desc limit 17 offset 5"

    def label(i):
        return f"item/{i}" if i and i%19 else None

    ids = sorted([i for i in range(1, 7501) if i <= 1600 or i%509 == 9],
                 key=lambda i: (i%7 == 0, -(i%43), -i))
    rows = [(i, label(i%1024+1), label((i*31)%1024+1), label(i%513+1) if i%11 else None) for i in ids]
    explain = "explain (analyze, timing off, summary off, buffers, format json) "
    for bitmap in ("on", "off"):
        db.execute("set local enable_bitmapscan = " + bitmap)
        assert db.execute(query + order).fetchall() == rows[5:22]
        plan = db.execute(explain + query + order).fetchone()[0][0]["Plan"]
        assert 0 < plan["Local Hit Blocks"] < 500, plan["Local Hit Blocks"]
        node = plan["Plans"][0]
        for _ in range(3):
            assert node["Node Type"] == "Nested Loop" and node["Join Type"] == "Left"
            node = node["Plans"][0]
        assert node["Node Type"] == "Sort" and node["Plans"][0]["Join Type"] == "Inner"

    # Without a unique last key compare two entire peer groups. Their
    # order is specified, the relative order inside each group is not.
    peers = [r for r in rows if r[0]%7 and r[0]%43 >= 41]
    actual = db.execute(query + sort + " limit " + str(len(peers))).fetchall()
    assert Counter(actual) == Counter(peers)
    assert [r[0]%43 for r in actual] == [r[0]%43 for r in peers]
    missing = [r for r in rows if r[3] is None]
    assert db.execute(query + " and p.id is null" + order).fetchall() == missing[5:22]

    # An error or a sequence call in a later lookup requires the whole
    # original input. Sorting before that lookup could suppress it.
    db.execute("create temporary sequence page_calls")
    for extra in ("100/(d.id-1)>0", "nextval('page_calls')>0"):
        guarded = query.replace("d.id=t.debit", "d.id=t.debit and " + extra)
        plan = db.execute("explain (format json) " + guarded + order).fetchone()[0][0]["Plan"]
        assert plan["Plans"][0]["Node Type"] == "Sort"
    # A cheap target may also run below the original sort. Check errors
    # on an otherwise unrequested row on both sides of the lookup.
    for expr, error in [
        ("100/(d.id-1)", psycopg.errors.DivisionByZero),
        ("100/(t.id-1)", psycopg.errors.DivisionByZero),
        ("case when t.id=1 then date '5874897-12-31' + t.stamp end", psycopg.errors.DatetimeFieldOverflow),
        ("case when t.id=1 then p.label::int end", psycopg.errors.InvalidTextRepresentation),
    ]:
        db.execute("savepoint projection")
        try:
            db.execute(query.replace("t.id, d.label", "t.id, " + expr + ", d.label") + order).fetchall()
        except error:
            db.execute("rollback to projection")
        else:
            raise AssertionError("the original target must still report its error")

    # A volatile InitPlan in the projection is still first demanded
    # by a source row outside the page and must run exactly once.
    lazy = "case when t.id=1 then (select nextval('page_calls')) end"
    skipped = query.replace("t.id, d.label", "t.id, " + lazy + ", d.label")
    assert all(row[1] is None for row in db.execute(skipped + order))
    assert db.execute("select currval('page_calls')").fetchone() == (1,)

    # A one-time false gate returns NULL and cannot observe the row.
    projected = "coalesce((select id from page_item where false), t.stamp+1)"
    hidden = query.replace("t.id, d.label", f"t.id, {projected}, d.label")
    assert db.execute(hidden + order).fetchall() == [
        (i, i%43+1, *rest) for i, *rest in rows[5:22]
    ]
    plan = db.execute(explain + hidden + order).fetchone()[0][0]["Plan"]
    assert 0 < plan["Local Hit Blocks"] < 500

    # A second lookup of the same unique row on the same strict key
    # sees the required owner. Preserve its old projection before sorting.
    lookup = query.replace("where o.label", """
        left join page_owner a on a.id=t.owner_id
        where o.label
    """)
    guard = "case when substr(a.label,1,5)='label' then t.stamp+1 else -1 end"
    visible = lookup.replace("t.id, d.label", f"t.id, {guard}, d.label")
    assert db.execute(visible + order).fetchall() == [
        (i, i%43+1, *rest) for i, *rest in rows[5:22]
    ]
    plan = db.execute(explain + visible + order).fetchone()[0][0]["Plan"]
    assert 0 < plan["Local Hit Blocks"] < 650, plan["Local Hit Blocks"]

    # An extra ON predicate allows NULL extension again. Evaluating
    # the unsafe branch against the inner alias would incorrectly throw.
    guarded = visible.replace("t.stamp+1", "100/(t.id-1)")
    unmatched = guarded.replace("a.id=t.owner_id", "a.id=t.owner_id and a.id<>10")
    assert db.execute(unmatched + order).fetchall() == [
        (i, -1, *rest) for i, *rest in rows[5:22]
    ]
    rejected = guarded + " and d.id<>2"
    assert len(db.execute(rejected + order).fetchall()) == 17
    db.execute("savepoint lookup")
    try:
        db.execute(guarded + order).fetchall()
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to lookup")
    else:
        raise AssertionError("the required lookup must retain the off-page error")
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
