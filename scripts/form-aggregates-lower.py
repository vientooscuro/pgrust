"""Case conversion on both sides of the short libc and text buffers."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("create temporary table case_samples (id integer,v text)")
    db.execute("alter table case_samples alter column v set storage external")
    values = [
        None, "", "AZaz_09", "Привет, ЁЖ", "ÄÉœ", "Σ ΣΟΣ ΟΣ!", "КИРИЛЛИЦА + İı",
        "ßẞ Ⱥɏ", "A\u0308 Σ\u0301", "AB\n\tCD", "⛄🚀A", "İ" * 63, "Xя" * 2048,
    ]
    for length in (62, 63, 64, 65, 126, 127, 128, 129):
        values.extend(["A" * length, "Я" * (length // 2) + "B" * (length % 2)])
    with db.cursor() as cur:
        cur.executemany("insert into case_samples values(%s,%s)", enumerate(values))
    names = {r[0] for r in db.execute("""
        select collname from pg_catalog.pg_collation
        where collname in ('C','POSIX','C.UTF-8','C.utf8','pg_c_utf8','pg_unicode_fast')
    """)}
    assert {"C", "POSIX"} <= names
    padding = " " * 256
    for locale in ["default"] + sorted(names):
        exprs = []
        for func in ("lower", "upper", "initcap"):
            exprs.extend([
                f'{func}(v collate "{locale}")',
                f'{func}((v || repeat(\' \',256)) collate "{locale}")',
            ])
        rows = db.execute("select id," + ",".join(exprs) + " from case_samples order by id").fetchall()
        assert len(rows) == len(values)
        for idx, *outputs in rows:
            for result, reference in zip(outputs[::2], outputs[1::2]):
                assert (result is None and reference is None) if values[idx] is None else result + padding == reference
            if locale in ("C", "POSIX") and values[idx] is not None:
                assert outputs[0] == values[idx].encode().lower().decode()
    db.execute("rollback")
    print("case conversion passed", len(values), "inputs", len(names) + 1, "collations")


with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
    check(db)
