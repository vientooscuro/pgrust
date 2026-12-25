#!/usr/bin/env python3
"""A named prepared statement executed again after a bounded Execute, a SET, under SERIALIZABLE: every execution is its own.

    cursor-rearm.py "host=... user=... dbname=... password=..."    prints a transcript to compare with PostgreSQL's

A portal may keep its executor for the statement's next Bind. What the last execution read ahead of its reader, and under
which settings, must not be the next one's."""
import itertools
import os
import sys

import psycopg

HERE = os.path.dirname(os.path.abspath(__file__))
src = open(os.path.join(HERE, "cursor-raises.py")).read()
shapes = {}
exec(src[: src.index("def main")], shapes)  # the statements and their tables
z = lambda x: x.encode() + b"\0"


class Wire:
    """A session by hand: libpq has no Execute with a row count."""

    def __init__(self, info):
        import base64, hashlib, hmac, socket, struct

        self.st = struct
        s = self.s = socket.create_connection((info.host, info.port))
        self.f = s.makefile("rb")
        body = struct.pack("!i", 196608) + z("user") + z(info.user) + z("database") + z(info.dbname) + z("options") + z("-c search_path=cur_raises -c timezone=UTC") + b"\0"
        s.sendall(struct.pack("!i", len(body) + 4) + body)
        first = "n=,r=" + base64.b64encode(os.urandom(12)).decode()
        while True:
            t, b = self.read()
            if t == b"Z":
                break
            if t == b"E":
                raise RuntimeError(b)
            k = struct.unpack("!i", b[:4])[0] if t == b"R" else 0
            if k == 10:
                m = ("n,," + first).encode()
                self.send(b"p", z("SCRAM-SHA-256") + struct.pack("!i", len(m)) + m)
            elif k == 11:
                srv = b[4:].decode()
                a = dict(x.split("=", 1) for x in srv.split(","))
                salted = hashlib.pbkdf2_hmac("sha256", info.password.encode(), base64.b64decode(a["s"]), int(a["i"]))
                ck = hmac.new(salted, b"Client Key", hashlib.sha256).digest()
                last = f"c=biws,r={a['r']}"
                sig = hmac.new(hashlib.sha256(ck).digest(), f"{first},{srv},{last}".encode(), hashlib.sha256).digest()
                self.send(b"p", (last + ",p=" + base64.b64encode(bytes(x ^ y for x, y in zip(ck, sig))).decode()).encode())
            elif k == 3:
                self.send(b"p", z(info.password))

    def send(self, t, b):
        self.s.sendall(t + self.st.pack("!i", len(b) + 4) + b)

    def read(self):
        t = self.f.read(1)
        return t, self.f.read(self.st.unpack("!i", self.f.read(4))[0] - 4)

    def until_ready(self):
        """(rows, how it ended) of each Execute or query, up to ReadyForQuery."""
        out, n = [], 0
        while True:
            t, b = self.read()
            if t == b"D":
                n += 1
            elif t in (b"C", b"s", b"E"):
                state = next((x[1:].decode() for x in b.split(b"\0") if x[:1] == b"C"), "") if t == b"E" else ""
                out.append(f"{n} rows {({b'C': 'complete', b's': 'suspended', b'E': 'error ' + state})[t]}")
                n = 0
            elif t == b"Z":
                return out

    def query(self, q):
        self.send(b"Q", z(q))
        return self.until_ready()

    def parse(self, name, q):
        self.send(b"P", z(name) + z(q) + self.st.pack("!h", 0))
        self.send(b"S", b"")
        return self.until_ready()

    def execute(self, name, rows):
        self.send(b"B", z("") + z(name) + self.st.pack("!hhh", 0, 0, 0))
        self.send(b"E", z("") + self.st.pack("!i", rows))
        self.send(b"S", b"")
        return self.until_ready()


def statements():
    """The shapes with nothing that can raise."""
    for n, q in shapes["SHAPES"].items():
        q = q.format(a="a.k > 0", b="b.k > 0", p="p.k > 0")
        if "/" not in q:
            yield n, q


def main():
    info = psycopg.connect(sys.argv[1], autocommit=True)
    for s in shapes["SETUP"].split(";"):
        info.execute(s)
    w = Wire(info.info)
    for forced, off in shapes["FORCED"].items():
        for g in off:
            w.query(f"set {g} = off")
        for i, (n, q) in enumerate(statements()):
            s = f"s{i} {forced}"
            r = [w.parse(s, q)]
            r += [w.execute(s, 0), w.execute(s, 3), w.query("set extra_float_digits = 0"), w.execute(s, 0), w.query("reset extra_float_digits")]
            r += [w.query("begin isolation level serializable"), w.execute(s, 3), w.query("rollback")]
            print(f"{forced or 'any'} | {n} | whole {r[1]} | bounded {r[2]} | after a SET {r[4]} | bounded under SERIALIZABLE {r[7]}")
        for g in off:
            w.query(f"reset {g}")
    serializable(info, w)
    current_of(info)


def serializable(info, w):
    """A statement kept from a bounded Execute, bounded again under SERIALIZABLE: a row it did not return is no conflict."""
    q = shapes["SHAPES"]["merge of groups"].format(a="a.k > 0", b="b.k > 0")
    for s in ("create table w(id int primary key, n int)", "insert into w values (1, 0)", "vacuum analyze w"):
        info.execute(s)
    other = Wire(info.info)
    print("serializable |", w.parse("kept", q), w.execute("kept", 3), w.query("begin isolation level serializable"), w.execute("kept", 3))
    print("serializable |", other.query("begin isolation level serializable"), other.query("select n from w"), other.query("update a set v = v where k = 2900"), w.query("update w set n = 1"), "the writer", other.query("commit"), "the reader", w.query("commit"))


def current_of(info):
    """WHERE CURRENT OF every cursor that opens: the row it is on, whichever plan runs."""
    c = info.pgconn

    def run(s):
        r = c.exec_(s.encode())
        f = r.error_field(psycopg.pq.DiagnosticField.SQLSTATE)
        return f.decode() if f else " ".join((r.get_value(i, 0) or b"").decode() for i in range(min(r.ntuples, 1))) or "ok"

    run("set search_path = cur_raises")
    for (forced, off), (n, q), t in itertools.product(shapes["FORCED"].items(), statements(), "ab"):
        for g in off:
            run(f"set {g} = off")
        opened = [run("begin"), run(f"declare c cursor for {q}"), run("fetch 2 from c")][1]
        on, updated = run("fetch 1 from c"), run(f"update {t} set v = v where current of c returning k")
        run("rollback")
        # which row a cursor without an ORDER BY is on is the plan's; that the update takes that row is not
        print(f"current of {t} | {forced or 'any'} | {n} |", opened, "the row it is on" if updated == on else "no row of it" if updated == "ok" else updated if len(updated) == 5 and not updated.isdigit() or updated in ("24000", "25P02") else f"ANOTHER ROW {on} {updated}")
        for g in off:
            run(f"reset {g}")


main()
