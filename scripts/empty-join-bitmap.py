"""Guard bitmap-only indexes when a whole join is gated off."""

from hashlib import sha256
import psycopg
from psycopg import sql
from uuid import uuid4


def check(c):
    ca, cb = ("eb" + uuid4().hex for i in range(2))
    c.execute("begin")
    digest = sha256()
    try:
        c.execute("set local statement_timeout='5s'")
        schema = c.execute(
            "select n.nspname from pg_opclass o join pg_namespace n on n.oid=o.opcnamespace where o.opcname='gin_trgm_ops'"
        ).fetchone()
        assert schema
        c.execute(f"create table {ca} (id int primary key, k int, label text)")
        c.execute(f"create table {cb} (id int primary key, label text)")
        c.execute(f"insert into {ca} select i,i%6,'a'||i from generate_series(1,24) i")
        c.execute(f"insert into {cb} select i,'b'||i from generate_series(1,5) i")
        for t in [ca, cb]:
            c.execute(
                sql.SQL(f"create index on {t} using gin (label {{}}.gin_trgm_ops)").format(
                    sql.Identifier(schema[0])
                )
            )
            c.execute(f"analyze {t}")
        for constraint in [
            "t.k=u.id",
            "t.k=u.id and false",
            "t.label=u.label",
            "t.k=u.id and u.label like 'b%'",
        ]:
            for expr in ["false", "null", "false and t.label like 'a2%'", "true"]:
                q = f"select t.id,t.label,u.label from {ca} t left join {cb} u on {constraint} where {expr} order by t.id limit 45"
                rows = c.execute(q, prepare=False).fetchall()
                assert len(rows) == (24 if expr == "true" else 0)
                digest.update(repr(rows).encode())
        print("bitmap and false conditions", digest.hexdigest())
    finally:
        c.execute("rollback")


with psycopg.connect(autocommit=True) as c:
    check(c)
