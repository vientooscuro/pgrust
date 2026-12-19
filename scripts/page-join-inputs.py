"""Pages over hash and merge joins. Exercise both ownerships and non-unique fallback."""

from uuid import uuid4
from hashlib import sha256
from collections import Counter
import psycopg


def check(c):
    a, b = ("j" + uuid4().hex for _ in range(2))
    c.execute("begin")
    digest = sha256()
    plans = Counter()
    try:
        c.execute("set local statement_timeout='6s'")
        c.execute(f"create table {a} (id int primary key, label text, grp int)")
        c.execute(f"create table {b} (id int primary key, fk int)")
        c.execute(f"insert into {a} select i,'cat'||i,i%13 from generate_series(1,288) i")
        c.execute(
            f"insert into {b} select i,case when i%5=0 then null when i%4=0 then i+288 else i%13 end from generate_series(1,34) i"
        )
        for t in (a, b):
            c.execute(f"analyze {t}")
        c.execute("set local enable_nestloop=off")
        for algo in ("hash", "merge"):
            c.execute("set local enable_mergejoin=" + ("on" if algo == "merge" else "off"))
            c.execute("set local enable_hashjoin=" + ("on" if algo == "hash" else "off"))
            for key in ("id", "grp"):
                for side in ["left", "inner"]:
                    q = f"select y.id,x.label,y.fk from {b} y {side} join {a} x on y.fk=x.{key} order by y.id,x.id limit %s offset %s"

                    def note(x):
                        if "Join Type" in x:
                            plans[(x["Node Type"], x["Join Type"])] += 1
                        for t in x.get("Plans", []):
                            note(t)

                    note(
                        c.execute("explain (format json) " + q, (48, 2), prepare=False).fetchone()[0][0][
                            "Plan"
                        ]
                    )
                    for mode in ("force_custom_plan", "force_generic_plan"):
                        c.execute("set local plan_cache_mode=" + mode)
                        for n, o in [(49, 2), (0, 0), (1, 0), (64, 0), (16, 77), (80, 2)]:
                            got = c.execute(q, (n, o), prepare=True).fetchall()
                            assert len(got) <= n
                            digest.update(repr(got).encode())
        assert {k[0] for k in plans} >= {"Merge Join", "Hash Join"}
        print("matches", digest.hexdigest())
        print("plans", sorted(plans.items()))
    finally:
        c.execute("rollback")


with psycopg.connect(autocommit=True) as c:
    check(c)
