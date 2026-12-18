"""Only costed btrees need to read their metapages during planning."""
import psycopg


def explain(db, clause=""):
    result = db.execute(
        "explain (format json, buffers) select payload from heights" + clause,
        prepare=False,
    ).fetchone()[0][0]
    blocks = sum(result["Planning"].get(f"Local {kind} Blocks", 0) for kind in ("Hit", "Read"))
    return result["Plan"], blocks


with psycopg.connect() as conn:
    conn.execute("create temporary table heights (a int, b int, c int, d int, payload text)")
    for key in "abcd":
        conn.execute(f"create index heights_{key} on heights({key})")
    conn.execute("set local enable_seqscan = off")
    conn.execute("set local enable_bitmapscan = off")
    costs = []
    for size in (0, 3, 16000):
        if size:
            conn.execute(f"""insert into heights select i, i%2, i*3, i%100, 'ok'
                             from generate_series(1, {size}) i""")
        conn.execute("analyze heights")
        plan, reads = explain(conn)
        assert plan["Node Type"] == "Seq Scan" and reads == 0, (size, reads)
        clause = " where a = 3"
        plan, reads = explain(conn, clause)
        assert plan["Index Name"] == "heights_a" and reads <= 1, (size, reads)
        again, repeated = explain(conn, clause)
        assert plan == again and repeated == (1 if size == 0 else 0), (size, repeated)
        costs.append(plan["Startup Cost"])
        rows = conn.execute("select payload from heights" + clause).fetchall()
        assert rows == [("ok",)] * (len(costs) - 1), (size, rows)
    # The final index requires another level of descent.
    assert costs[-1] - costs[-2] >= 0.12, costs
    conn.rollback()
print("Unused btrees, empty and multi-level indexes passed")
