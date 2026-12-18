"""Exercise bounded btree walks through unnamed portals on a disposable database."""
import uuid

import psycopg


def check(db):
    name = "index_page_" + uuid.uuid4().hex
    db.execute("begin")
    try:
        db.execute(f"create table {name}(id int primary key, val text, flag boolean)")
        db.execute(f"""insert into {name}
            select i, case when i = 5 then null else repeat(i::text, 5000) end, i % 2 = 1
            from generate_series(71, 1, -1) as g(i)""")
        db.execute(f"analyze {name}")
        db.execute("set local enable_seqscan = off")
        db.execute("set local plan_cache_mode = force_custom_plan")
        query = f"select id as ident, id as row_id, id, val, flag from {name}"
        for direction, ids in (("asc", list(range(1, 72))), ("desc", list(range(71, 0, -1)))):
            ordered = f"{query} order by id {direction} limit %s"
            plan = db.execute("explain (format json) " + ordered, (50,)).fetchone()[0][0]["Plan"]
            assert plan["Node Type"] == "Limit"
            assert plan["Plans"][0]["Node Type"] == "Index Scan"
            for n, offset in ((1, 0), (50, 0), (256, 0), (0, 0), (2, 5), (257, 0)):
                for binary in (True, False):
                    with db.cursor() as cur:
                        cur.execute(ordered + (f" offset {offset}" if offset else ""),
                                    (n,), binary=binary, prepare=False)
                        assert [col.name for col in cur.description] == ["ident", "row_id", "id", "val", "flag"]
                        assert [col.type_code for col in cur.description] == [23, 23, 23, 25, 16]
                        assert cur.fetchall() == [(i, i, i, None if i == 5 else str(i) * 5000, i % 2 == 1)
                                                  for i in ids[offset:offset + n]]
        top = f"select id, flag from {name} order by id limit %s"
        assert db.execute(top, (3,), prepare=True).fetchall() == [(1, True), (2, False), (3, True)]
        db.execute(f"update {name} set flag = true where id = 2")
        db.execute(f"delete from {name} where id = 1")
        assert db.execute(top, (3,), prepare=True).fetchall() == [(2, True), (3, True), (4, False)]
        db.execute("set local plan_cache_mode = force_generic_plan")
        assert db.execute(top, (1,), prepare=True).fetchall() == [(2, True)]
        assert db.execute(top, (0,), prepare=True).fetchall() == []
        filtered = f"select id, flag from {name} where not flag order by id limit %s"
        assert db.execute(filtered, (2,), prepare=False).fetchall() == [(4, False), (6, False)]
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("Index page portal checks passed")
