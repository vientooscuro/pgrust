"""Exercise PostgreSQL 19 tie permutations, including the bounded sort switch.

Run on an isolated database with psycopg 3 and the usual libpq environment.
The temp table has no index, so the sort receives the rows in insertion order.
"""
import os

import psycopg


def check(db):
    db.execute("set local statement_timeout='12s'")
    db.execute("set local work_mem='16MB'")
    db.execute("create temporary table sort_order_sample (i int, k int, s text collate \"C\", b bool)")
    db.execute("""insert into sort_order_sample
        select i, case when i%8<>0 then (i*11)%7 end,
               case when i%9<>0 then 'prefix-12345678_' || ((i*17)%13)::text end, i%5=0
        from generate_series(1,6811) i""")
    db.execute("analyze sort_order_sample")
    cases = [
        ("under", 13, "k", "limit 7"),
        ("twice", 14, "k", "limit 7"),
        ("heap", 15, "k", "limit 7"),
        ("offset", 83, "k desc nulls last", "limit 5 offset 6"),
        ("all", 29, "k", "limit 50"),
        ("equal", 128, "i%1", "limit 7"),
        ("text", 91, "b desc, s nulls first", "limit 13"),
        ("multi", 6811, "b desc, s, k", "limit 11 offset 2"),
        ("caps", 6811, "k desc nulls first", "limit 13"),
        ("unique", 6811, "k, i desc", "limit 9"),
        ("before_radix", 39, "k nulls first", "limit 22"),
        ("radix", 40, "i%5", "limit 20"),
        ("radix_desc", 41, "i%7 - 3 desc", "limit 21"),
        ("radix_multi", 75, "k nulls first, b desc", "limit 38"),
        ("radix_time", 62, "timestamp '2000-01-01' + (i%9 - 4) * interval '3 days'", "limit 31"),
        ("radix_large", 100, "(i::bigint * 1000000) % 12000000", "limit 50"),
        ("radix_signed", 100, "(i%2)*2000000000-1000000000, i%7", "limit 50"),
        ("radix_deep", 100, "(i%3-1)::bigint * 1099511627776 + i%7", "limit 50"),
        ("radix_nulls_last", 96, "k nulls last, i%3", "limit 48"),
        ("radix_date", 100, "date '2000-01-01' + (i%7-3)", "limit 50"),
        ("radix_timeofday", 84, "time '09:10' + i%7 * interval '3 seconds'", "limit 42"),
        ("radix_short", 60, "(i%7-3)::smallint", "limit 30"),
        ("radix_oid", 60, "(i%7)::oid desc", "limit 30"),
        ("full", 28, "k nulls first", ""),
        ("with_ties", 38, "k", "fetch first 5 rows with ties"),
    ]
    failed = []
    for label, n, key, page in cases:
        statement = f"select i from sort_order_sample where i <= {n} order by {key} {page}"
        actual = tuple(r[0] for r in db.execute(statement))
        if os.environ.get("SORT_EMIT"):
            print(f'    "{label}": {actual},')
        elif actual != EXPECTED[label]:
            failed.append(label)
            print(label, 'expected', EXPECTED[label], 'got', actual[:31])
    assert not failed, failed
    db.rollback()


EXPECTED = {
    "under": (7, 2, 9, 11, 4, 13, 6),
    "twice": (7, 14, 9, 2, 11, 4, 6),
    "heap": (7, 14, 2, 9, 11, 4, 6),
    "offset": (19, 12, 5, 47, 82),
    "all": (28, 21, 14, 7, 9, 23, 2, 25, 18, 4, 11, 20, 13, 6, 27, 29, 15, 22, 1, 10, 17, 3, 5, 12, 26, 19, 8, 24, 16),
    "equal": (2, 3, 4, 5, 6, 7, 1),
    "text": (90, 45, 65, 75, 10, 35, 55, 85, 20, 30, 40, 50, 60),
    "multi": (4550, 5005, 3185, 5915, 910, 2730, 455, 1365, 1820, 2275, 2795),
    "caps": (88, 96, 64, 80, 48, 24, 8, 56, 40, 72, 32, 16, 104),
    "unique": (6811, 6804, 6797, 6790, 6783, 6769, 6762, 6755, 6748),
    "before_radix": (24, 8, 16, 32, 35, 21, 7, 14, 28, 9, 30, 23, 2, 37, 25, 11, 4, 39, 18, 20, 6, 13),
    "radix": (5, 15, 20, 30, 40, 10, 35, 25, 1, 6, 11, 16, 21, 31, 26, 36, 2, 7, 12, 22),
    "radix_desc": (6, 27, 41, 13, 34, 20, 12, 19, 33, 40, 5, 26, 25, 32, 11, 18, 4, 39, 31, 10, 17),
    "radix_multi": (40, 16, 24, 32, 48, 56, 64, 8, 72, 70, 35, 42, 63, 7, 49, 14, 28, 21, 30, 65, 44, 9, 23, 2, 58, 51, 37, 60, 25, 4, 46, 53, 74, 39, 11, 67, 18, 20),
    "radix_time": (27, 18, 54, 9, 36, 45, 28, 10, 19, 46, 55, 37, 1, 2, 47, 29, 56, 38, 20, 11, 30, 21, 48, 3, 39, 12, 57, 4, 13, 22, 49),
    "radix_large": (12, 24, 60, 84, 72, 36, 48, 96, 1, 13, 25, 49, 61, 37, 73, 97, 85, 2, 14, 26, 38, 50, 98, 74, 62, 86, 3, 15, 39, 51, 75, 99, 87, 63, 27, 4, 16, 40, 52, 64, 76, 100, 28, 88, 5, 17, 29, 41, 65, 53),
    "radix_signed": (56, 42, 70, 98, 14, 84, 28, 64, 92, 36, 8, 50, 22, 78, 2, 16, 30, 44, 86, 100, 72, 58, 24, 10, 80, 38, 66, 52, 94, 32, 4, 18, 60, 74, 88, 46, 54, 26, 82, 96, 12, 68, 40, 90, 76, 34, 20, 48, 62, 6),
    "radix_deep": (63, 21, 84, 42, 99, 78, 57, 36, 15, 72, 9, 30, 93, 51, 66, 24, 87, 45, 3, 39, 18, 60, 81, 33, 75, 96, 54, 12, 90, 69, 6, 27, 48, 28, 7, 49, 91, 70, 1, 43, 64, 85, 22, 100, 16, 58, 37, 79, 10, 94),
    "radix_nulls_last": (63, 84, 42, 21, 7, 49, 70, 91, 28, 14, 77, 35, 30, 93, 51, 9, 37, 58, 79, 44, 23, 65, 86, 2, 39, 60, 18, 81, 46, 25, 67, 4, 11, 95, 53, 74, 6, 27, 90, 69, 34, 76, 55, 13, 20, 41, 62, 83),
    "radix_date": (7, 14, 21, 28, 70, 77, 84, 63, 49, 42, 98, 91, 35, 56, 1, 8, 15, 22, 29, 71, 78, 85, 64, 50, 36, 43, 99, 57, 92, 2, 9, 16, 23, 30, 44, 72, 79, 86, 51, 58, 100, 93, 37, 65, 3, 10, 17, 24, 38, 73),
    "radix_timeofday": (21, 14, 77, 70, 63, 56, 7, 84, 49, 42, 35, 28, 1, 8, 15, 22, 29, 36, 43, 50, 57, 64, 71, 78, 9, 51, 30, 58, 16, 23, 2, 37, 72, 79, 44, 65, 59, 80, 38, 52, 17, 45),
    "radix_short": (42, 14, 49, 21, 56, 35, 7, 28, 36, 29, 8, 50, 15, 43, 22, 57, 1, 44, 23, 9, 30, 51, 2, 37, 16, 58, 38, 3, 10, 17),
    "radix_oid": (20, 48, 13, 27, 41, 6, 55, 34, 26, 33, 54, 12, 47, 19, 40, 5, 4, 18, 39, 53, 32, 11, 60, 25, 46, 38, 3, 10, 17, 24),
    "full": (24, 16, 8, 28, 14, 7, 21, 2, 23, 9, 18, 4, 25, 11, 13, 6, 27, 20, 15, 1, 22, 10, 17, 3, 19, 26, 5, 12),
    "with_ties": (28, 7, 21, 14, 35),
}


if __name__ == "__main__":
    with psycopg.connect() as conn:
        check(conn)
