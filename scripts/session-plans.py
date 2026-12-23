"""Plans one session leaves for the next, on a disposable database: a session's first run of a statement
another session ran must answer as if it had parsed, planned and admitted the statement itself.

Runs on PostgreSQL too, with the same answers. Connects by the PG* environment as a superuser."""
import psycopg
from psycopg import errors, pq

SLOTS = 256


class Session:
    def __init__(self, *setup):
        self.conn = psycopg.connect(autocommit=True)
        self.pg = self.conn.pgconn
        self.sql(*setup)

    def sql(self, *commands):
        for command in commands:
            self.conn.execute(command)

    def rows(self, query, *params):
        """One run through the unnamed statement, as a driver's first runs of a statement are."""
        args = [None if p is None else str(p).encode() for p in params]
        return self.result(self.pg.exec_params(query.encode(), args))

    def result(self, res):
        if res.status != pq.ExecStatus.TUPLES_OK:
            raise errors.lookup(res.error_field(pq.DiagnosticField.SQLSTATE).decode())(res.error_message.decode())
        cell = lambda v: None if v is None else v.decode()
        return [tuple(cell(res.get_value(i, j)) for j in range(res.nfields)) for i in range(res.ntuples)]

    def close(self):
        self.conn.close()


def warm(query, *params, setup=()):
    """The statement run by sessions that end: published by the first, admitted from the store by the next."""
    seen = []
    for _ in range(4):
        s = Session(*setup)
        seen += [s.rows(query, *params) for _ in range(3)]
        s.close()
    assert all(r == seen[0] for r in seen), seen
    return seen[0]


def fails(error, run):
    try:
        got = run()
    except error:
        return
    raise AssertionError(f"{got} instead of {error.__name__}")


def many_statements(admin):
    """More named statements in turn than a session keeps plans of, and errors between and inside their runs."""
    s = Session()
    for i in range(SLOTS + 44):
        res = s.pg.prepare(f"s{i}".encode(), f"select v + {i}, 100 / (v - $2) from sp.t where id = $1".encode(), [23, 23])
        assert res.status == pq.ExecStatus.COMMAND_OK, res.error_message
    for turn in range(3):
        for i in range(SLOTS + 44):
            k = (i + turn) % 100 + 1
            run = lambda by: s.result(s.pg.exec_prepared(f"s{i}".encode(), [str(k).encode(), str(by).encode()]))
            assert run(0) == [(str(k + i), str(100 // k))], (turn, i)
            if i % 7 == turn:
                fails(errors.DivisionByZero, lambda: run(k))
            if i % 31 == turn:
                s.sql("begin")
                fails(errors.DivisionByZero, lambda: run(k))
                fails(errors.InFailedSqlTransaction, lambda: run(0))
                s.sql("rollback")
    s.close()


def failing_midway(admin):
    """A run that fails after it sent rows leaves the next run of the statement whole."""
    query = "select id, 10 / (id - 50) from sp.t where id > $1 order by id"
    s = Session()
    for _ in range(3):
        fails(errors.DivisionByZero, lambda: s.rows(query, 0))
        assert len(s.rows(query, 50)) == 50
    s.close()


def failing_binds(admin):
    """A Bind that fails after it took the statement's retained portal: the table changed under it, a value its plan cannot
    be made for. The error is the client's, and the session goes on; so do the others when it hangs up there."""
    rows, folded = "select * from sp.bound where v > $1", "select count(*) from sp.bound where v > 10 / $1"
    for block in (False, True):
        for leave in (False, True):
            for query, change, bad, code in (
                (rows, "alter table sp.bound add column c int", 1, "0A000"),
                (rows, "alter table sp.bound drop column v", 1, "42703"),
                (rows, "drop table sp.bound", 1, "42P01"),
                (folded, None, 0, "22012"),
                (rows, None, "x", "22P02"),
            ):
                admin.sql("drop table if exists sp.bound", "create table sp.bound as select g as id, g as v from generate_series(1, 9) g")
                s = Session()
                s.pg.prepare(b"s", query.encode(), [23])
                run = lambda v: s.pg.exec_prepared(b"s", [str(v).encode()])
                for _ in range(3):
                    assert run(1).status == pq.ExecStatus.TUPLES_OK
                if change:
                    admin.sql(change)
                if block:
                    s.sql("begin")
                assert run(bad).error_field(pq.DiagnosticField.SQLSTATE) == code.encode(), (query, change)
                if not leave:
                    if block:
                        s.sql("rollback")
                    assert (run(1).status == pq.ExecStatus.TUPLES_OK) == (change is None)
                    assert s.rows("select 1") == [("1",)]
                s.close()
                assert Session().rows("select 1") == [("1",)]


def roles(admin):
    """What a session may read is its role's, whoever ran the statement before."""
    query = "select count(*), sum(v) from sp.t where id <= $1"
    whole = warm(query, 10, setup=["set role sp_reader"])
    assert whole == [("10", "55")]
    denied = Session("set role sp_nobody")
    fails(errors.InsufficientPrivilege, lambda: denied.rows(query, 10))
    denied.close()
    # one session, one role after another
    s = Session("set role sp_reader")
    assert s.rows(query, 10) == whole
    s.sql("set role sp_nobody")
    fails(errors.InsufficientPrivilege, lambda: s.rows(query, 10))
    s.sql("set role sp_reader")
    assert s.rows(query, 10) == whole
    # taken back while the session holds the plan, and before the next session's first run
    admin.sql("revoke select on sp.t from sp_reader")
    fails(errors.InsufficientPrivilege, lambda: s.rows(query, 10))
    other = Session("set role sp_reader")
    fails(errors.InsufficientPrivilege, lambda: other.rows(query, 10))
    admin.sql("grant select on sp.t to sp_reader")
    assert s.rows(query, 10) == other.rows(query, 10) == whole
    s.close()
    other.close()


def row_security(admin):
    """A table under row security shows each role its own rows."""
    query = "select who, count(*) from sp.own group by who order by who"
    for _ in range(3):
        for role in ("sp_reader", "sp_other"):
            s = Session(f"set role {role}")
            for _ in range(3):
                assert s.rows(query) == [(role, "20")], role
            s.close()
    s = Session()
    assert s.rows(query) == [("sp_other", "20"), ("sp_reader", "20")]
    s.sql("set role sp_reader")
    assert s.rows(query) == [("sp_reader", "20")]
    s.close()
    # turned on after a session read the table without it
    query = "select count(*) from sp.late where id > $1"
    assert warm(query, 0, setup=["set role sp_reader"]) == [("30",)]
    s = Session("set role sp_reader")
    assert s.rows(query, 0) == [("30",)]
    admin.sql("alter table sp.late enable row level security")
    assert s.rows(query, 0) == [("0",)]
    fresh = Session("set role sp_reader")
    assert fresh.rows(query, 0) == [("0",)]
    s.close()
    fresh.close()


def search_paths(admin):
    """An unqualified name is the session's own schema's."""
    query = "select what, count(*) from same where id <= $1 group by what"
    for schema in ("sp_a", "sp_b", "sp_a"):
        assert warm(query, 5, setup=[f"set search_path = {schema}"]) == [(schema, "5")]
    s = Session("set search_path = sp_a")
    for schema in ("sp_a", "sp_b", "sp_a", "sp_b"):
        s.sql(f"set search_path = {schema}")
        assert s.rows(query, 5) == [(schema, "5")]
    # a temporary table takes the name, for this session alone
    s.sql("create temporary table same(id int, what text)", "insert into same values (1, 'temp')")
    assert s.rows(query, 5) == [("temp", "1")]
    other = Session("set search_path = sp_a")
    assert other.rows(query, 5) == [("sp_a", "5")]
    s.sql("drop table same")
    assert s.rows(query, 5) == [("sp_b", "5")]
    s.close()
    other.close()


def settings(admin):
    """Settings a statement's meaning, its plan or its program follows."""
    query = "select d::text, count(*) from sp.t where at >= $1::timestamptz and v <= 3 group by d order by d"
    for style in ("ISO, DMY", "SQL, DMY", "SQL, MDY", "ISO, DMY"):
        want = "2026-02-01" if style.startswith("ISO") else "01/02/2026" if style.endswith("DMY") else "02/01/2026"
        assert warm(query, "2025-12-31 00:00+00", setup=[f"set datestyle = '{style}'"])[0][0] == want, style
    zoned = "select id from sp.t where at < date '2026-01-02' and v > $1 order by id"
    by_zone = {z: warm(zoned, 0, setup=[f"set timezone = '{z}'"]) for z in ("UTC", "Asia/Tokyo", "America/New_York")}
    assert len({len(r) for r in by_zone.values()}) == 3, by_zone
    s = Session()
    for z in ("UTC", "Asia/Tokyo", "UTC", "America/New_York"):
        s.sql(f"set timezone = '{z}'")
        assert s.rows(zoned, 0) == by_zone[z], z
    join = "select count(*) from sp.t a join sp.t b on a.v = b.id where a.id <= $1"
    for off in ("enable_hashjoin", "enable_nestloop", "enable_mergejoin", "max_parallel_workers_per_gather"):
        s.sql(f"set {off} = 0")
        assert s.rows(join, 60) == [("60",)], off
    assert warm(join, 60, setup=["set enable_hashjoin = off"]) == warm(join, 60) == [("60",)]
    s.close()


def parameters(admin):
    """What follows a parameter's value is worked out again for each."""
    pages = "select id from sp.t where v > $1 order by id limit $2 offset $3"
    assert warm(pages, 10, 3, 2) == [("13",), ("14",), ("15",)]
    like = "select count(*) from sp.t where note like $1"
    assert warm(like, "n1%") == [("12",)]
    big = "select count(*) from sp.big where k = $1"
    assert warm(big, 0) == [("30000",)]
    s = Session()
    for limit, offset in ((1, 0), (5, 1), (0, 0), (None, None), (3, 95)):
        want = [(str(i),) for i in range(11, 101)][offset or 0:][:limit]
        assert s.rows(pages, 10, limit, offset) == want, (limit, offset)
    for pattern, n in (("n1%", 12), ("%", 100), ("n_", 9), (None, 0), ("x%", 0)):
        assert s.rows(like, pattern) == [(str(n),)], pattern
    fails(errors.InvalidEscapeSequence, lambda: s.rows(like, "n\\"))
    for k, n in ((7, 1), (0, 30000), (-1, 0), (0, 30000)):
        assert s.rows(big, k) == [(str(n),)], k
    s.close()


def changes_by_others(admin):
    """Another session's DDL and ANALYZE, before a first run and between two runs."""
    query = "select * from sp.ddl where id <= $1 order by id"
    assert warm(query, 2) == [("1", "a"), ("2", "a")]
    held = Session()
    assert held.rows(query, 2) == [("1", "a"), ("2", "a")]
    for change, want in (
        ("alter table sp.ddl add column c int default 7", [("1", "a", "7"), ("2", "a", "7")]),
        ("alter table sp.ddl drop column w", [("1", "7"), ("2", "7")]),
        ("alter table sp.ddl alter column c type text using c || '!'", [("1", "7!"), ("2", "7!")]),
        ("create index on sp.ddl(c)", [("1", "7!"), ("2", "7!")]),
        ("analyze sp.ddl", [("1", "7!"), ("2", "7!")]),
        ("alter table sp.ddl rename to ddl_old", errors.UndefinedTable),
        ("create table sp.ddl as select 1 as id, 'new' as w", [("1", "new")]),
        ("drop table sp.ddl", errors.UndefinedTable),
        ("alter table sp.ddl_old rename to ddl", [("1", "7!"), ("2", "7!")]),
    ):
        admin.sql(change)
        fresh = Session()
        for s in (held, fresh, fresh, held):
            if isinstance(want, list):
                assert s.rows(query, 2) == want, change
            else:
                fails(want, lambda: s.rows(query, 2))
        fresh.close()
        if isinstance(want, list):
            assert warm(query, 2) == want, change
    held.close()
    # a function the statement calls
    query = "select sp.f(v) from sp.t where id = $1"
    assert warm(query, 3) == [("4",)]
    admin.sql("create or replace function sp.f(int) returns int language sql stable as 'select $1 + 10'")
    assert warm(query, 3) == [("13",)]


def changes_by_this_transaction(admin):
    """A transaction's own DDL is what its statements see, and nobody else's."""
    query = "select * from sp.own_ddl where id <= $1 order by id"
    before, after = [("1", "a")], [("1", "a", "9")]
    assert warm(query, 1) == before
    s, other = Session("set lock_timeout = '2s'"), Session("set lock_timeout = '100ms'")
    assert other.rows(query, 1) == before
    s.sql("begin", "alter table sp.own_ddl add column c int default 9")
    assert s.rows(query, 1) == after
    fails(errors.LockNotAvailable, lambda: other.rows(query, 1))
    s.sql("savepoint a", "alter table sp.own_ddl drop column c")
    assert s.rows(query, 1) == before
    s.sql("rollback to a")
    assert s.rows(query, 1) == after
    s.sql("rollback")
    assert s.rows(query, 1) == other.rows(query, 1) == before
    # a first run inside such a transaction leaves nothing behind it
    s.close()
    s = Session("begin", "alter table sp.own_ddl alter column w type int using 5")
    assert s.rows(query, 1) == [("1", "5")]
    s.sql("rollback")
    assert s.rows(query, 1) == before and warm(query, 1) == before
    s.close()
    other.close()


def leaving_the_shared_statement(admin):
    """A prepared statement taken from another session, and each thing that parts it from what that session left: the next
    execution and the one after answer for the state of now, in the transaction that changed it and past its rollback."""
    count = "select count(*) from ad where v >= $1"
    everyone = [("9",)]

    class Taker(Session):
        """Its statement runs once before the change, taken from a session that prepared the same text and left."""
        def __init__(self, query=count, setup=()):
            first = Session("set search_path = sp", *setup)
            first.pg.prepare(b"s", query.encode(), [23])
            for _ in range(3):
                first.pg.exec_prepared(b"s", [b"1"])
            super().__init__("set search_path = sp", *setup)
            self.query = query
            self.pg.prepare(b"s", query.encode(), [23])
            assert self.run() == everyone
            first.close()
            assert self.run() == everyone

        def run(self, v=1):
            return self.result(self.pg.exec_prepared(b"s", [str(v).encode()]))

        def check(self, want, v=1):
            for _ in range(2):
                if isinstance(want, type):
                    try:
                        self.run(v)
                    except want:
                        continue
                    raise AssertionError(want)
                assert self.run(v) == want, (want, self.run(v))
            assert self.rows("select statement from pg_prepared_statements where name = 's'") == [(self.query,)]

    def fresh():
        admin.sql("drop table if exists sp.ad, sp_a.ad", "create table sp.ad as select g as id, g as v, "
                  "case when g % 3 = 0 then 'sp_reader' else 'sp_other' end as who from generate_series(1, 9) g",
                  "grant select on sp.ad to sp_reader", "analyze sp.ad")

    # another argument, and the plan cache emptied
    fresh()
    s = Taker()
    s.check([("4",)], 6)
    s.sql("discard plans")
    s.check(everyone)
    s.close()
    # DDL and rows of other sessions, then of this one, kept and rolled back
    for change, want in (("create index on sp.ad(v)", everyone), ("alter table sp.ad add column c int default 1", everyone),
                         ("alter table sp.ad alter column v type bigint", everyone), ("delete from sp.ad where v > 5", [("5",)]),
                         ("drop table sp.ad", errors.UndefinedTable)):
        fresh()
        s = Taker()
        if not isinstance(want, type):
            s.sql("begin", change)
            s.check(want)
            s.sql("rollback")
            s.check(everyone)
        admin.sql(change)
        s.check(want)
        s.close()
    # the name found in another schema, a schema or a temporary table in front, and back
    fresh()
    admin.sql("create table sp_a.ad as select g as id, g as v from generate_series(1, 2) g")
    s = Taker()
    for path, want in (("sp_a", [("2",)]), ("sp", everyone), ("sp_a, sp", [("2",)]), ("sp_b, sp", everyone)):
        s.sql(f"set search_path = {path}")
        s.check(want)
    s.sql("create temporary table ad(v int)")
    s.check([("0",)])
    s.sql("drop table pg_temp.ad")
    s.check(everyone)
    s.close()
    # the role, its right taken away and given back
    fresh()
    s = Taker()
    s.sql("set role sp_reader")
    s.check(everyone)
    admin.sql("revoke select on sp.ad from sp_reader")
    s.check(errors.InsufficientPrivilege)
    s.sql("reset role")
    s.check(everyone)
    s.sql("set role sp_reader")
    admin.sql("grant select on sp.ad to sp_reader")
    s.check(everyone)
    # row security turned on under it, for the role and past it, and row_security off
    admin.sql("alter table sp.ad enable row level security", "create policy p on sp.ad using (who = current_user)")
    s.check([("3",)])
    s.sql("set row_security = off")
    s.check(errors.InsufficientPrivilege)
    s.sql("reset role")
    s.check(everyone)
    s.sql("reset row_security", "set role sp_reader")
    s.check([("3",)])
    s.close()
    admin.sql("drop table sp.ad")


def files(admin):
    """A table that changes its file or its size under a held plan, in every way it can."""
    query = "select count(*), count(distinct a.v) from sp.grown a join sp.t b on b.id = a.v where a.id >= $1"

    def expect(n):
        for s in (held, fresh, admin):
            got = s.rows(query, 0)
            assert got == [(str(n), str(min(n, 100)))], (n, got)

    held, fresh = Session(), None
    fill = "insert into sp.grown select g, g % 100 + 1, repeat('x', 200) from generate_series(1, {}) g"
    n = 0
    for change, after in (
        (fill.format(50), 50),
        (fill.format(20000), 20050),
        ("truncate sp.grown", 0),
        (fill.format(300), 300),
        ("vacuum full sp.grown", 300),
        ("cluster sp.grown using grown_id", 300),
        ("delete from sp.grown where id > 100", 100),
        ("vacuum sp.grown", 100),
        ("alter table sp.grown alter column pad type varchar(300)", 100),
        ("alter table sp.grown alter column id type bigint", 100),
        (fill.format(9000), 9100),
        ("alter table sp.grown set unlogged", 9100),
        ("alter table sp.grown set logged", 9100),
        ("truncate sp.grown", 0),
        (fill.format(10), 10),
    ):
        admin.sql(change)
        fresh = Session()
        expect(after)
        expect(after)
        fresh.close()
        n = after
    # its own transaction's, seen at once and gone with the rollback
    fresh = Session()
    expect(n)
    held.sql("begin", "truncate sp.grown")
    assert held.rows(query, 0) == [("0", "0")]
    held.sql(fill.format(5000))
    assert held.rows(query, 0) == [("5000", "100")]
    held.sql("savepoint a", "truncate sp.grown")
    assert held.rows(query, 0) == [("0", "0")]
    held.sql("rollback to a")
    assert held.rows(query, 0) == [("5000", "100")]
    held.sql("rollback")
    expect(n)
    held.close()
    fresh.close()


SETUP = """
drop schema if exists sp, sp_a, sp_b cascade;
do $$ declare r text; begin
  foreach r in array array['sp_reader', 'sp_other', 'sp_nobody'] loop
    if exists (select from pg_roles where rolname = r) then execute 'drop owned by ' || r; execute 'drop role ' || r; end if;
    execute 'create role ' || r;
  end loop;
end $$;
create schema sp; create schema sp_a; create schema sp_b;
create table sp.t as select g as id, g as v, 'n' || g as note, date '2026-02-01' + (g - 1) % 3 as d,
  timestamptz '2025-12-31 16:00+00' + g * interval '1 hour' as at from generate_series(1, 100) g;
create unique index on sp.t(id);
create table sp.big as select case when g <= 30000 then 0 else g - 29994 end as k, repeat('y', 100) as pad from generate_series(1, 40000) g;
create table sp.own as select g as id, case when g % 2 = 0 then 'sp_reader' else 'sp_other' end as who from generate_series(1, 40) g;
alter table sp.own enable row level security;
create policy p on sp.own using (who = current_user);
create table sp.late as select g as id from generate_series(1, 30) g;
create table sp.ddl as select g as id, 'a'::text as w from generate_series(1, 5) g;
create table sp.own_ddl as select 1 as id, 'a'::text as w;
create table sp.grown(id int, v int, pad text); create index grown_id on sp.grown(id);
create function sp.f(int) returns int language sql stable as 'select $1 + 1';
create table sp_a.same as select g as id, 'sp_a'::text as what from generate_series(1, 9) g;
create table sp_b.same as select g as id, 'sp_b'::text as what from generate_series(1, 9) g;
grant usage on schema sp to public; grant select on sp.t, sp.own, sp.late to sp_reader, sp_other;
analyze sp.t; analyze sp.big; analyze sp.own; analyze sp.late; analyze sp.ddl; analyze sp.grown; analyze sp_a.same; analyze sp_b.same;
"""


def main():
    admin = Session()
    admin.sql(SETUP)
    for check in (many_statements, failing_midway, failing_binds, roles, row_security, search_paths, settings, parameters,
                  changes_by_others, changes_by_this_transaction, leaving_the_shared_statement, files):
        check(admin)
        print(check.__name__, "ok")
    admin.close()


if __name__ == "__main__":
    main()
