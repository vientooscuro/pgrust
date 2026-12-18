"""Packed and aligned numeric inputs have the same transition state."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("create temporary table packed_amounts(id serial,k int,amount numeric)")
    db.execute("alter table packed_amounts alter column amount set storage external")
    db.execute("""
        insert into packed_amounts(k,amount) values
        (0,null), (1,null), (1,-0.000), (1,0.0), (1,0.00000), (2,1.20), (2,-1.2000),
        (3,'NaN'), (3,0), (4,'Infinity'), (4,-9.2), (5,'-Infinity'),
        (6,'Infinity'), (6,'-Infinity'), (7,0.01), (7,-2.345), (7,10000000000000000000.1),
        (8,repeat('9',248)::numeric), (9,repeat('9',252)::numeric),
        (10,repeat('4',4400)::numeric), (10,-1.000)
    """)
    db.execute("""
        insert into packed_amounts(k,amount)
        select 11,case when i%5=0 then -0.00000001 else 9999.9999 end
        from generate_series(1,10001) g(i)
    """)
    # Storage can cross the 126-byte payload threshold.
    sizes=dict(db.execute("select k, min(pg_column_size(amount)) from packed_amounts where k in (8,9) group by k"))
    assert sizes[8]==127 and sizes[9]>127
    def aggregate(expr):
        fields=", ".join(f"{agg}({expr})::text" for agg in ("sum","avg","min","max","var_pop"))
        return db.execute(f"select k, {fields} from packed_amounts group by k order by k").fetchall()
    rows=aggregate("amount")
    assert rows==aggregate("amount::text::numeric")
    assert rows[0][1:] == (None,)*5
    assert [row[1] for row in rows[1:7]]==["0.00000","0.0000","NaN","Infinity","-Infinity","NaN"]
    # Check an inverse transition whenever an old zero with another scale leaves.
    def moving(expr):
        return db.execute(f"""
            select id,(sum({expr}) over (order by id rows between 2 preceding and current row))::text
            from packed_amounts where k<=2 or k=7 order by id
        """).fetchall()
    assert moving("amount")==moving("amount::text::numeric")
    db.execute("rollback")


with psycopg.connect(autocommit=True,prepare_threshold=None) as db:
    check(db)
print("packed numeric transitions passed")
