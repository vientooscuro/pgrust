"""A sorted join's portal read in part under SERIALIZABLE, while another transaction writes the table it looks up.

The point path looks the inner rows up as they are asked for (docs/conformance/serializable-locks.md, rule 2), PostgreSQL before the first one.
One transaction reads one or two rows through the unnamed portal, writes the row the other one read, and commits with the portal open; the other
writes a key the portal has looked up, or would look up later. Every interleaving of the two: when both commit, what they read and left must be
what one of the serial orders gives. Prints the aborts as well, to compare with PostgreSQL's.
Makes tables of its own. Connects by the PG* environment without TLS; `python3 serializable-cursor.py`.
"""
import itertools
import socket
import struct
import sys

import psycopg

SETUP = """
drop table if exists cu_x, cu_g, cu_o;
create table cu_x(id int primary key, k int, s int, f int, f2 int) with (autovacuum_enabled = off);
insert into cu_x select 13 - 2 * p, 1, 2 * p, 500 * p + (p + 1) % 2, 500 * (7 - p) + p % 2 from generate_series(1, 6) p;
insert into cu_x select g, 0, g, 1, 1 from generate_series(2, 12, 2) g;
create table cu_g(id int primary key, t text) with (autovacuum_enabled = off);
insert into cu_g select g, 'g' || g from generate_series(1, 5000) g where g % 500 not in (0, 10);
create table cu_o(id int primary key, v int) with (autovacuum_enabled = off);
insert into cu_o select g, 0 from generate_series(1, 5) g
"""
RESET = (
    "delete from cu_g where id in (-5, 500, 510, 2500)",
    "insert into cu_g values (1001, 'g1001'), (3001, 'g3001') on conflict (id) do update set t = excluded.t where cu_g.t <> excluded.t",
    "update cu_o set v = 0 where v <> 0", "vacuum cu_g", "vacuum cu_o",
)
JOINS = {
    "a column": "select x.id, x.s, d.t from cu_x x left join cu_g d on d.id = x.f where x.k = $1 order by x.s limit 50",
    "the key alone": "select x.id, x.s, d.id from cu_x x left join cu_g d on d.id = x.f where x.k = $1 order by x.s limit 50",
    "two lookups": "select x.id, x.s, d.t, e.t from cu_x x left join cu_g d on d.id = x.f left join cu_g e on e.id = x.f2 where x.k = $1 order by x.s limit 50",
}
# The portal looks up 500, 1001, 1500, 2001, 2500, 3001: every other one is there.
WRITES = {
    "a key looked up": "insert into cu_g values (500, 'new')", "a key of a later row": "insert into cu_g values (2500, 'new')",
    "a key beside one looked up": "insert into cu_g values (510, 'new')", "a key no row has": "insert into cu_g values (-5, 'new')",
    "a row of the second": "update cu_g set t = 'new' where id = 1001", "a later row": "update cu_g set t = 'new' where id = 3001",
    "a row of the second, deleted": "delete from cu_g where id = 1001", "a later row, deleted": "delete from cu_g where id = 3001",
}
READS = ((1,), (2,), (1, 1), (1, 0))


class Wire:
    """A session's socket, used between ReadyForQuery messages only: each Execute apart, the portal open across them."""

    def __init__(self):
        self.db = psycopg.connect(autocommit=True, sslmode="disable")
        family = socket.AF_UNIX if self.db.info.host.startswith("/") else socket.AF_INET
        self.s = socket.fromfd(self.db.pgconn.socket, family, socket.SOCK_STREAM)
        self.s.setblocking(True)
        self.s.settimeout(30)
        self.file = self.s.makefile("rb")

    def send(self, *messages):
        """The rows, or the SQLSTATE, up to ReadyForQuery."""
        self.s.sendall(b"".join(k + struct.pack("!i", len(b) + 4) + b for k, b in messages))
        rows, error = [], None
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
                error = next(f[1:].decode() for f in body.split(b"\0") if f[:1] == b"C")
            elif kind == b"Z":
                return error or tuple(rows)

    def query(self, sql):
        return self.send((b"Q", sql.encode() + b"\0"))

    def open(self, sql):
        return self.send((b"P", b"\0" + sql.encode() + b"\0" + struct.pack("!hi", 1, 23)), (b"B", b"\0\0" + struct.pack("!hhi", 0, 1, 1) + b"1" + struct.pack("!h", 0)), (b"S", b""))

    def fetch(self, n):
        return self.send((b"E", b"\0" + struct.pack("!i", n)), (b"S", b""))

    def write(self, sql):
        """Through a portal of its own: the read's stays open."""
        return self.send((b"P", b"\0" + sql.encode() + b"\0\0\0"), (b"B", b"w\0\0" + struct.pack("!hhh", 0, 0, 0)), (b"E", b"w\0" + struct.pack("!i", 0)), (b"C", b"Pw\0"), (b"S", b""))


def run(admin, reader, writer, join, reads, write, order):
    """What each read, or None for the one that aborted, and the rows left."""
    for sql in RESET:
        admin.query(sql)
    begin = "begin isolation level serializable"
    steps = {
        "r": iter([lambda: reader.query(begin) or reader.open(join), *(lambda n=n: reader.fetch(n) for n in reads),
                   lambda: reader.write("update cu_o set v = v + 1 where id = 1"), lambda: reader.query("commit")]),
        "w": iter([lambda: writer.query(begin) or writer.query("select v from cu_o where id = 1"), lambda: writer.query(write), lambda: writer.query("commit")]),
    }
    seen = {"r": [], "w": []}
    for who in order:
        seen[who].append(next(steps[who])())
    for s in (reader, writer):
        s.query("rollback")
    errors = {a for v in seen.values() for a in v if isinstance(a, str)}
    assert errors <= {"40001", "25P02"}, errors
    left = admin.query("select v from cu_o where id = 1") + admin.query("select id, t from cu_g where id in (-5, 500, 510, 1001, 2500, 3001) order by id")
    return [None if any(isinstance(a, str) for a in v) else v for v in seen.values()], left


def main():
    admin, reader, writer = Wire(), Wire(), Wire()
    admin.query(SETUP)
    for t in ("cu_x", "cu_g", "cu_o"):
        admin.query(f"vacuum analyze {t}")
    bad = 0
    for method, off in (("a nested loop", "hashjoin"), ("a hash join", "nestloop")):
        reader.query(f"reset all; set enable_mergejoin = off; set enable_{off} = off")
        for name, join in JOINS.items():
            aborts = cases = wrong = 0
            for reads, (what, write) in itertools.product(READS, WRITES.items()):
                n = len(reads) + 3
                serial = [run(admin, reader, writer, join, reads, write, o) for o in ("r" * n + "www", "www" + "r" * n)]
                assert all(None not in s[0] for s in serial), (name, what)
                for at in itertools.combinations(range(n + 3), 3):
                    order = "".join("w" if i in at else "r" for i in range(n + 3))
                    got = run(admin, reader, writer, join, reads, write, order)
                    cases += 1
                    aborts += None in got[0]
                    if None not in got[0] and got not in serial:
                        wrong += 1
                        print("WRONG:", method, name, what, reads, order, got)
            bad += wrong
            print(f"{method}, {name}: {cases} interleavings, {aborts} aborted, {wrong} not serializable", flush=True)
    sys.exit(bad != 0)


main()
