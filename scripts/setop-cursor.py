"""A join over INTERSECT and EXCEPT read in parts: every way of stopping between two rows gives the rows one read gives.

The set operation is the outer side, so a stop falls inside one of its rows, the join's inner rows partly handed on. Each query, its set
operation hashed and sorted, is read whole, then by FETCH, MOVE, a scrolled cursor, a plpgsql loop and Execute with a row limit; the parts
together must be the whole, in its order. The whole read is compared with the same rows computed without a set operation.
Makes tables of its own. Connects by the PG* environment without TLS; `python3 setop-cursor.py`.
"""
import collections
import socket
import struct
import sys

import psycopg

SETUP = """
drop table if exists so_a, so_b, so_x;
create table so_a(k int, t text);
insert into so_a select g % 7, 'v' || g % 7 from generate_series(1, 30) g;
create table so_b(k int, t text);
insert into so_b select g % 4, 'v' || g % 4 from generate_series(1, 10) g;
create table so_x(id int primary key, w text);
insert into so_x select g, 'w' || g from generate_series(1, 3) g;
create or replace function so_loop(q text) returns setof text language plpgsql as $$
declare r record; begin for r in execute q loop return next r::text; end loop; end $$;
analyze so_a; analyze so_b; analyze so_x
"""
SIDES = "select {c} from so_a {op} select {c} from so_b"
OPERATIONS = {"intersect": lambda l, r: min(l, r, 1), "intersect all": min, "except": lambda l, r: int(l > 0 and r == 0),
              "except all": lambda l, r: max(l - r, 0)}
JOINS = {
    "cross": ("select y.*, x.id from ({s}) y cross join so_x x", lambda k: [1, 2, 3]),
    "left": ("select y.*, x.id from ({s}) y left join so_x x on x.id > y.k", lambda k: [i for i in (1, 2, 3) if i > k] or [None]),
    "function": ("select y.*, g from ({s}) y, lateral generate_series(1, y.k) g", lambda k: list(range(1, k + 1))),
    "two joins": ("select y.*, x.id * 10 + z.id from ({s}) y cross join so_x x cross join so_x z", lambda k: [i * 10 + j for i in (1, 2, 3) for j in (1, 2, 3)]),
    "none": ("select y.*, 0 from ({s}) y", lambda k: [0]),
}
FORMS = {"hashed": "set enable_hashjoin = off; set enable_mergejoin = off; set enable_hashagg = on",
         "sorted": "set enable_hashjoin = off; set enable_mergejoin = off; set enable_hashagg = off"}
SIZES = (1, 2, 3, 100)


class Wire:
    """The connection's socket between its own calls: a portal executed in parts."""

    def __init__(self, db):
        family = socket.AF_UNIX if db.info.host.startswith("/") else socket.AF_INET
        self.s = socket.fromfd(db.pgconn.socket, family, socket.SOCK_STREAM)
        self.s.setblocking(True)
        self.s.settimeout(30)
        self.file = self.s.makefile("rb")

    def send(self, *messages):
        self.s.sendall(b"".join(k + struct.pack("!i", len(b) + 4) + b for k, b in messages))

    def parts(self, query, size):
        self.send((b"Q", b"begin\0"))
        self.rows(b"Z")
        self.send((b"P", b"\0" + query.encode() + b"\0\0\0"), (b"B", b"\0\0" + struct.pack("!hhh", 0, 0, 0)))
        out, suspended = [], True
        while suspended:
            self.send((b"E", b"\0" + struct.pack("!i", size)), (b"H", b""))
            rows, end = self.rows(b"sC")
            out, suspended = out + rows, end == b"s"
        self.send((b"S", b""))
        self.rows(b"Z")
        self.send((b"Q", b"commit\0"))
        self.rows(b"Z")
        return out

    def rows(self, until):
        rows = []
        while True:
            kind, size = struct.unpack("!ci", self.file.read(5))
            body = self.file.read(size - 4)
            if kind == b"D":
                at, row = 2, []
                for _ in range(struct.unpack("!h", body[:2])[0]):
                    n = struct.unpack("!i", body[at:at + 4])[0]
                    row.append(None if n < 0 else body[at + 4:at + 4 + n].decode())
                    at += 4 + max(n, 0)
                rows.append(tuple(row))
            elif kind == b"E":
                raise RuntimeError(body.replace(b"\0", b" ").decode())
            elif kind in [until[i:i + 1] for i in range(len(until))]:
                return rows, kind


def texts(rows):
    return [tuple(None if v is None else str(v) for v in r) for r in rows]


def cursor(db, query, steps, scroll="no scroll"):
    """The rows of `steps`: FETCH what is given, a MOVE's none; ends with everything left."""
    with db.transaction():
        db.execute(f"declare so_c {scroll} cursor for {query}")
        out = []
        for verb, count in steps:
            r = db.execute(f"{verb} {count} from so_c")
            out.append(texts(r.fetchall()) if verb == "fetch" else [])
        return out


def by(db, query, size):
    with db.transaction():
        db.execute(f"declare so_c no scroll cursor for {query}")
        out = []
        while rows := texts(db.execute(f"fetch {size} from so_c").fetchall()):
            out += rows
        return out


def main():
    db = psycopg.connect(autocommit=True, sslmode="disable")
    db.execute("set client_min_messages = warning")
    db.execute(SETUP)
    wire = Wire(db)
    left, right = (collections.Counter(k for k, in db.execute(f"select k from {t}")) for t in ("so_a", "so_b"))
    checks, bad = 0, []
    for form, settings in FORMS.items():
        db.execute(settings)
        for op, count in OPERATIONS.items():
            for columns in ("k", "k, t"):
                for name, (join, inner) in JOINS.items():
                    query = join.format(s=SIDES.format(c=columns, op=op))
                    plan = " ".join(r[0] for r in db.execute("explain (costs off) " + query))
                    if ("HashSetOp" in plan) != (form == "hashed"):
                        bad.append(f"{form}: not the plan wanted: {query}")
                    whole, = cursor(db, query, [("fetch", "all")])
                    want = [(str(k),) + ((f"v{k}",) if "," in columns else ()) + (None if i is None else str(i),)
                            for k in left for _ in range(count(left[k], right[k])) for i in inner(k)]
                    got = {"whole": (sorted(map(str, whole)), sorted(map(str, want)))}
                    for n in SIZES:
                        got[f"fetch {n}"] = by(db, query, n), whole
                        got[f"execute {n}"] = wire.parts(query, n), whole
                        got[f"move {n}"] = cursor(db, query, [("move", n), ("fetch", "all")])[1], whole[n:]
                        head, _, rest = cursor(db, query, [("fetch", n), ("move", 2), ("fetch", "all")])
                        got[f"fetch {n}, move 2"] = head + rest, whole[:n] + whole[n + 2:]
                    ahead, back, rest = cursor(db, query, [("fetch", 5), ("fetch", "backward 3"), ("fetch", "all")], "scroll")
                    at = max(min(5, len(whole)) - (3 if len(whole) >= 5 else 2), 0)
                    got["scrolled"] = (ahead, rest), (whole[:5], whole[at:] if len(whole) >= 5 else rest)
                    loop = [r for r, in db.execute("select * from so_loop(%s)", (query,))]
                    got["plpgsql loop"] = sorted(loop), sorted("(" + ",".join(v or "" for v in r) + ")" for r in whole)
                    for way, (is_, wanted) in got.items():
                        checks += 1
                        if is_ != wanted:
                            bad.append(f"{form} {op}, {columns}, {name}, {way}: {len(is_)} rows for {len(wanted)}")
    db.execute("drop function so_loop; drop table so_a, so_b, so_x")
    print("\n".join(bad))
    print(f"{checks} reads, {len(bad)} wrong")
    return bool(bad)


if __name__ == "__main__":
    sys.exit(main())
