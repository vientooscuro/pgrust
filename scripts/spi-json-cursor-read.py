"""A pinned cursor keeps the prior routine across replacement and subsequent reads."""

import json
import psycopg


def check(db):
    q = db.execute
    q("begin")
    try:
        q("set local statement_timeout = '6s'")
        q("set local plan_cache_mode = force_generic_plan")

        def install(order):
            assert order in ("asc", "desc")
            q(f"""create or replace function pg_temp.card_stream(items jsonb)
                returns refcursor language plpgsql as $$
                declare opened refcursor := 'card_probe';
                begin
                    open opened no scroll for
                        select s.k,s.v
                        from jsonb_to_recordset(items) as s(k int,v bigint)
                        order by s.k {order} nulls last, s.v;
                    return opened;
                end $$""")

        def start(items):
            got = q("select pg_temp.card_stream(%s::jsonb)", (json.dumps(items),), prepare=True).fetchone()[0]
            assert got == "card_probe", got

        def read(n, expected):
            got = q(f"fetch forward {int(n)} from card_probe").fetchall()
            assert got == expected, (n, got, expected)

        def end():
            read(3, [])
            read(1, [])
            q("close card_probe")

        data = [{"k": 3, "v": 30}, {"k": 1, "v": 10}, {"k": 2, "v": 20}]
        asc = [(1, 10), (2, 20), (3, 30)]
        install("asc")
        start(data)
        read(4, asc)
        end()
        start(data)
        read(1, asc[:1])
        install("desc")
        read(5, asc[1:])
        end()
        start(data)
        read(3, asc[::-1])
        end()
        q("discard plans")
        start(data)
        # Leave the entire plan pinned across replacement before the first fetch.
        install("asc")
        read(6, asc[::-1])
        end()
        start(data)
        read(6, asc)
        end()
        start([])
        end()
        print("ok partial reads, repeated EOF, function replacement, discard plans")
    finally:
        q("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
