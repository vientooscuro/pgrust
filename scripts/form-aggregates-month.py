"""Check per-row calendar calls inside aggregate arguments."""
import datetime
from decimal import Decimal

import psycopg


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("set local enable_hashagg=on")
    db.execute("set local plan_cache_mode=force_generic_plan")
    db.execute("""
        create temporary table formagg_calendar as
        select i, i%11 as grp,
            case when i%9<>0 then date '1969-11-30'+i end as d,
            case when i%7<>0 then date '2024-01-01'+(i*7%115) end as e,
            case when i%13<>0 then (i%17-8)*0.10 end as amount,
            timestamp '1969-12-31 00:00' + i*interval '1 minute' as stamp,
            i%3<>0 as active
        from generate_series(1,1024) t(i)
    """)
    db.execute("analyze formagg_calendar")
    db.execute("""
        prepare pivot(int) as select grp,
            sum(case when date_part('month',d::timestamp)=1 then amount else 0 end),
            sum(case when date_part('month',d::timestamp)=2 then amount else 0 end),
            sum(case when date_part('month',e::timestamp)=2 then amount else 0 end),
            sum(case when date_part('year',d::timestamp)=1970 then amount else 0 end),
            sum(case when date_part('month',e::timestamp)=1 then amount else 0 end),
            count(date_part('month',d::timestamp))
        from formagg_calendar where i<=$1 group by grp
    """)
    plan = db.execute("explain (format json) execute pivot(1024)").fetchone()[0][0]["Plan"]
    assert plan["Node Type"] == "Aggregate" and plan["Strategy"] == "Hashed"
    for n in (1024, 0, 117, 1024):
        groups = {}
        for i in range(1,n+1):
            sums = groups.setdefault(i%11, [Decimal(0)]*5+[0])
            d = datetime.date(1969,11,30) + datetime.timedelta(i) if i%9 else None
            e = datetime.date(2024,1,1) + datetime.timedelta(i*7%115) if i%7 else None
            if i%13:
                for j,ok in enumerate((d and d.month==1, d and d.month==2, e and e.month==2,
                                       d and d.year==1970, e and e.month==1)):
                    if ok:
                        sums[j] += Decimal(i%17-8)/10
            sums[5] += d is not None
        assert sorted(db.execute(f"execute pivot({n})").fetchall()) == [(g,*groups[g]) for g in sorted(groups)]
    db.execute("deallocate pivot")
    db.execute("""
        prepare units(text,text) as
        select grp, sum(date_part($1,d::timestamp)),sum(date_part($2,d::timestamp))
        from formagg_calendar group by grp
    """)
    for u,v in (("month","year"),("year","month"),("month","month")):
        rows = db.execute(f"execute units('{u}','{v}')").fetchall()
        for group,a,b in rows:
            days = [datetime.date(1969,11,30)+datetime.timedelta(i)
                    for i in range(1,1025) if i%11==group and i%9]
            assert a == sum(getattr(d,u) for d in days)
            assert b == sum(getattr(d,v) for d in days)
    db.execute("deallocate units")
    # Literal units can vary between structurally identical plans. The
    # second expression always reads minutes from a bare timestamp.
    for unit in ("minute","hour","minute"):
        rows = db.execute(f"""
            select grp,sum(date_part('{unit}',stamp)),max(date_part('minute',stamp))
            from formagg_calendar group by grp
        """).fetchall()
        for group,total,latest in rows:
            times = [i for i in range(1,1025) if i%11==group]
            assert total == sum(i%60 if unit=="minute" else i//60 for i in times)
            assert latest == max(i%60 for i in times)
    db.execute("""
        insert into formagg_calendar(i,grp,d,active) values
            (2000,50,'300000-01-01',false), (2001,50,'2000-02-29',true),
            (2002,50,'infinity',true), (2003,50,'-infinity',true),
            (2004,50,null,true), (2005,50,'0001-05-03 BC',true)
    """)
    # No cast may be hoisted out of an untaken CASE arm. The second
    # expression can also be the first one to read the date on a row.
    sql = """
        select grp,
          sum(case when i=2005 then date_part('month',d::timestamp) else 0 end),
          sum(case when active then date_part('month',d::timestamp) else 0 end),
          count(case when active then date_part('month',d::timestamp) end)
        from formagg_calendar where i>=2000 group by grp
    """
    assert db.execute(sql).fetchall() == [(50, 5, 7, 2)]
    db.execute("savepoint invalid")
    try:
        db.execute(sql.replace("when active", "when not active",1)).fetchall()
    except psycopg.Error as e:
        assert e.sqlstate == "22008"
    else:
        raise AssertionError("out-of-range date lost its error")
    db.execute("rollback to invalid")
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True,prepare_threshold=None) as db:
        check(db)
    print("aggregate calendar checks passed")
