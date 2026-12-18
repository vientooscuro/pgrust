"""Check bounded, filtered heap portals in the extended query protocol."""
import uuid

import psycopg


def check(db):
    name = "heap_page_" + uuid.uuid4().hex
    db.execute("begin")
    try:
        db.execute(f"create table {name}(id int, payload text, k int)")
        db.execute(f"""insert into {name}
            select i, case when i <> 5 then repeat(i::text, 4500) end,
                   case when i % 4 <> 0 then i % 2 end
            from generate_series(1, 32) i""")
        db.execute(f"analyze {name}")
        select = f"select k as key_value, payload, id, id as row_id, 'value'::text as label from {name}"
        query = select + " where k = %s::int limit 7"
        plan = db.execute("explain (format json) " + query, (1,)).fetchone()[0][0]["Plan"]
        assert plan["Node Type"] == "Limit" and plan["Plans"][0]["Node Type"] == "Seq Scan"
        for mode in ("force_custom_plan", "force_generic_plan"):
            db.execute(f"set local plan_cache_mode = {mode}")
            for binary in (False, True):
                with db.cursor() as cur:
                    for k in (1, 0, None, -1):
                        cur.execute(query, (k,), binary=binary, prepare=mode == "force_generic_plan")
                        assert [c.name for c in cur.description] == ["key_value", "payload", "id", "row_id", "label"]
                        assert [c.type_code for c in cur.description] == [23, 25, 23, 23, 25]
                        ids = [i for i in range(1, 33) if i % 4 and i % 2 == k][:7]
                        assert cur.fetchall() == [(k, None if i == 5 else str(i) * 4500, i, i, "value") for i in ids]
        # Same prepared statement, new snapshots, and rows discarded by rollback.
        ids = f"select id from {name} where k = %s::int limit 256"
        def get():
            return sorted(i for (i,) in db.execute(ids, (0,), prepare=True))
        original = list(range(2, 33, 4))
        assert get() == original
        db.execute("savepoint changed")
        db.execute(f"update {name} set k = 1 where id = 2")
        db.execute(f"insert into {name}(id, k) values (33, 0)")
        assert get() == original[1:] + [33]
        db.execute("rollback to changed")
        assert get() == original
        db.execute(f"alter table {name} add column extra int")
        assert get() == original
        for condition, tail, expected in (
            ("k = 1", "limit 2 offset 2", [5, 7]),
            ("k is distinct from 1", "limit 4", [2, 4, 6, 8]),
            ("k = 1 and id > 5", "limit 2", [7, 9]),
            ("k = 0", "limit 0", []),
            ("k = 1", "limit 257", list(range(1, 33, 2))),
        ):
            sql = f"select id from {name} where {condition} {tail}"
            assert [i for (i,) in db.execute(sql, prepare=True)] == expected
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("Heap page portal checks passed")
