"""Cross-check calendar projections at both PostgreSQL range limits and century seams."""

from hashlib import sha256
import psycopg
from psycopg import pq


def compare(db):
    ts = [
        "4714-11-24 BC",
        "0401-03-01 BC",
        "0001-02-29 BC",
        "0001-12-31 BC",
        "0001-01-01",
        "0004-02-29",
        "1500-03-01",
        "1582-10-15",
        "1600-02-29",
        "1899-12-31",
        "1900-02-28",
        "1900-03-01",
        "1999-12-31 23:59:59.999999",
        "2000-01-01",
        "2000-02-29",
        "2000-03-01",
        "2000-04-01",
        "2000-07-01",
        "2000-10-01",
        "2004-12-31",
        "2005-01-01",
        "2100-03-01",
        "2400-02-29",
        "294276-12-31 23:59:59.999999",
        "-infinity",
        "infinity",
        None,
    ]
    days = ["5874897-12-31", "5874896-02-29", "294277-01-01"]
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='8s'")
        db.execute("set local datestyle='iso, mdy'")
        db.execute("create temp table cal_days (n int, ts timestamp, dayval date)")
        for i, t in enumerate(ts):
            db.execute("insert into cal_days values (%s,%s::timestamp,%s::timestamp::date)", (i, t, t))
        for i, t in enumerate(days):
            db.execute("insert into cal_days values (%s,null,%s::date)", (i + len(ts), t))
        fields = ["day", "month", "quarter", "year", "doy", "decade", "century", "millennium"]
        columns = [f"date_part('{a}', ts)" for a in fields]
        columns += [f"extract({a} from {b})" for a in fields + ["isoyear", "week"] for b in ("ts", "dayval")]
        cols = [f"date_trunc('{a}', ts)" for a in ("month", "quarter", "year")]
        for extra, where in ((columns, ""), (cols, " where n>0")):
            query = "select n, " + ",".join(extra) + " from cal_days" + where + " order by n"
            res = db.pgconn.exec_params(query.encode(), [])
            assert res.status == pq.ExecStatus.TUPLES_OK, res.error_message[:200]
            assert res.ntuples == len(ts) + len(days) - int(bool(where))
            h = sha256()
            for j in range(res.nfields):
                h.update(str(res.ftype(j)).encode())
                for i in range(res.ntuples):
                    h.update(repr(res.get_value(i, j)).encode() + b"\x00")
            print(res.ntuples, res.nfields, h.hexdigest())
    finally:
        db.execute("rollback")


with psycopg.connect(autocommit=True) as conn:
    compare(conn)
