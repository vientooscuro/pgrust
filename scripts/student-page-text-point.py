"""Exercise the in-window copy of interleaved short text point results."""
import sys

import psycopg


def walk(n):
    yield n["Node Type"]
    for p in n.get("Plans", []):
        yield from walk(p)


def check(db):
    db.execute("begin")
    try:
        for setting in ("enable_memoize", "enable_mergejoin", "enable_hashjoin"):
            db.execute(f"set local {setting} = off")
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute("create temporary table words(k int primary key, v text, t int, s varchar)")
        db.execute("alter table words alter column v set storage external")
        db.execute("""insert into words
                      select i, case i when 1 then null when 2 then '' when 3 then repeat('и',7)||'x'
                        when 4 then repeat('и',8) when 5 then repeat('z',7000)
                        else repeat('q',i%16) end,
                      case when i%11<>0 then i*10 end, case i when 5 then repeat('я',5000) else i::text end
                      from generate_series(1,4096) i""")
        db.execute("analyze words")
        join = """ from generate_series(0,4095) g(i) left join words w on w.k = i%64 + 1"""
        q = "select i, w.v, w.t" + join
        plan = db.execute("explain (analyze, buffers, timing off, format json) " + q).fetchone()[0][0]["Plan"]
        kinds = list(walk(plan))
        assert "Index Scan" in kinds and "Nested Loop" in kinds and "Memoize" not in kinds, kinds
        reads = sum(plan.get(f"{kind} {op} Blocks", 0)
                    for kind in ("Local", "Shared") for op in ("Hit", "Read"))

        def verify():
            expected = dict((i, (v, t, s)) for i, v, t, s in db.execute("select k,v,t,s from words where k<=64"))
            values = [expected.get(i%64+1, (None, None, None)) for i in range(4096)]
            rows = [(i, v, t) for i, (v, t, _) in enumerate(values)]
            assert sorted(db.execute(q, prepare=True).fetchall()) == rows
            assert sorted(db.execute("select i,w.t,w.s" + join, prepare=True).fetchall()) == [
                (i, t, s) for i, (_, t, s) in enumerate(values)]
            assert sorted(db.execute("select i,w.v" + join, prepare=True).fetchall()) == [
                (i, v) for i, (v, _, _) in enumerate(values)]

            return rows

        before = verify()
        db.execute("declare old_words no scroll cursor for " + q)
        seen = db.execute("fetch forward 300 from old_words").fetchall()
        db.execute("savepoint text_probe")
        db.execute("update words set v = 'новое', t = 0, s = null where k=3")
        db.execute("delete from words where k=2")
        changed = verify()
        assert changed != before
        seen += db.execute("fetch all from old_words").fetchall()
        assert sorted(seen) == before
        db.execute("close old_words")
        db.execute("rollback to text_probe")
        assert verify() == before
        return reads
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        reads = check(db)
        print("Short text point blocks", reads)
        if "--expect-reuse" in sys.argv:
            assert reads < 2600, reads
