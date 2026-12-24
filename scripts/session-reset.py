"""A connection pool's reset and the other commands a driver sends by one text, on a disposable database: every
answer, effect and error on every repeat, as the text's parse is kept after the first.

Runs on PostgreSQL too, with the same answers. Connects by the PG* environment as a superuser."""
import threading
import psycopg
from psycopg import pq

RESET = ("SET SESSION AUTHORIZATION DEFAULT;RESET ALL;CLOSE ALL;UNLISTEN *;SELECT pg_advisory_unlock_all();"
         "DISCARD SEQUENCES;DISCARD TEMP")
UNLOCKED = ("SELECT 1", [("pg_advisory_unlock_all", 2278, 4, -1, 0, 0, 0)], [("",)])
RESET_ANSWER = [("SET",), ("RESET",), ("CLOSE CURSOR ALL",), ("UNLISTEN",), UNLOCKED, ("DISCARD SEQUENCES",), ("DISCARD TEMP",)]


class Session:
    def __init__(self, *setup):
        self.conn = psycopg.connect(autocommit=True)
        self.pg = self.conn.pgconn
        self.notices = []
        self.pg.notice_handler = lambda res: self.notices.append(res.error_field(pq.DiagnosticField.SQLSTATE).decode())
        for command in setup:
            self.run(command)

    def run(self, text):
        """One simple query message: each command's answer, or its SQLSTATE as the last."""
        self.pg.send_query(text.encode())
        out = []
        while (res := self.pg.get_result()) is not None:
            if res.status == pq.ExecStatus.TUPLES_OK:
                fields = [(res.fname(i).decode(), res.ftype(i), res.fsize(i), res.fmod(i), res.fformat(i), res.ftable(i), res.ftablecol(i))
                          for i in range(res.nfields)]
                cell = lambda v: None if v is None else v.decode()
                rows = [tuple(cell(res.get_value(i, j)) for j in range(res.nfields)) for i in range(res.ntuples)]
                out.append((res.command_status.decode(), fields, rows))
            elif res.status == pq.ExecStatus.COMMAND_OK:
                out.append((res.command_status.decode(),))
            elif res.status == pq.ExecStatus.EMPTY_QUERY:
                out.append(("",))
            else:
                out.append(res.error_field(pq.DiagnosticField.SQLSTATE).decode())
        return out

    def value(self, text):
        answer = self.run(text)
        assert len(answer) == 1 and isinstance(answer[0], tuple), answer
        return answer[0][2][0][0]


def the_reset(admin):
    """Its seven answers, and nothing of the last user of the connection left behind them."""
    s = Session()
    who = s.value("select session_user")
    for turn in range(4):
        s.run("set session authorization sr_user")
        for command in ("set work_mem = '1234kB'", "listen sr_channel", "select pg_advisory_lock(77)", "select pg_advisory_lock_shared(78)",
                        "begin", "declare kept cursor with hold for select 1", "commit", "select nextval('sr.counter')", "create temporary table left_over(i int)"):
            assert isinstance(s.run(command)[-1], tuple), command
        assert admin.value("select pg_try_advisory_lock(77)") == "f"
        assert s.run(RESET) == RESET_ANSWER, turn
        assert s.value("select session_user") == s.value("select current_user") == who
        assert s.value("select current_setting('work_mem') = boot_val || unit or setting = reset_val from pg_settings where name = 'work_mem'") == "t"
        assert s.value("select count(*) from pg_listening_channels()") == "0"
        assert s.value("select count(*) from pg_cursors") == "0"
        assert s.value("select count(*) from pg_locks where locktype = 'advisory' and pid = pg_backend_pid()") == "0"
        assert admin.value("select pg_try_advisory_lock(77) and pg_advisory_unlock(77)") == "t"
        assert s.run("select currval('sr.counter')") == ["55000"]
        assert s.value("select to_regclass('left_over')") is None
    assert s.run("DISCARD ALL") == s.run("DISCARD ALL") == [("DISCARD ALL",)]


def in_a_block(admin):
    """In a transaction the client opened, and in one that failed."""
    s = Session()
    for _ in range(3):
        assert s.run("BEGIN") == [("BEGIN",)]
        assert s.run(RESET) == RESET_ANSWER
        assert s.pg.transaction_status == pq.TransactionStatus.INTRANS
        assert s.run("DISCARD ALL") == ["25001"]
        assert s.pg.transaction_status == pq.TransactionStatus.INERROR
        assert s.run(RESET) == ["25P02"]
        assert s.run("SELECT pg_advisory_unlock_all()") == ["25P02"]
        assert s.run("COMMIT") == [("ROLLBACK",)]
        assert s.run("BEGIN;DISCARD ALL") == [("BEGIN",), "25001"]
        assert s.run("ROLLBACK") == [("ROLLBACK",)]
        s.notices.clear()
        assert s.run("BEGIN;BEGIN;COMMIT;COMMIT") == [("BEGIN",), ("BEGIN",), ("COMMIT",), ("COMMIT",)]
        assert s.notices == ["25001", "25P01"], s.notices
        assert s.run("BEGIN READ ONLY;ROLLBACK") == [("BEGIN",), ("ROLLBACK",)]


def the_snapshot(admin):
    """The query is a query: it fixes what a transaction that keeps its first snapshot sees."""
    s = Session()
    for level in ("REPEATABLE READ", "SERIALIZABLE", "READ COMMITTED"):
        for opening in ([f"BEGIN ISOLATION LEVEL {level}", "SELECT pg_advisory_unlock_all()"],
                        [f"BEGIN ISOLATION LEVEL {level};SELECT pg_advisory_unlock_all()"],
                        [f"BEGIN ISOLATION LEVEL {level}", RESET]):
            for _ in range(3):
                admin.run("truncate sr.seen")
                for text in opening:
                    assert UNLOCKED in s.run(text) or text.startswith("BEGIN ISO")
                admin.run("insert into sr.seen values (1)")
                assert s.value("select count(*) from sr.seen") == ("1" if level == "READ COMMITTED" else "0"), opening
                assert s.run("COMMIT") == [("COMMIT",)]
    # no isolation level after a query, in its own message or in the block's next one
    for _ in range(3):
        assert s.run("SELECT pg_advisory_unlock_all();BEGIN ISOLATION LEVEL SERIALIZABLE") == [UNLOCKED, "25001"]
        s.run("ROLLBACK")
        assert s.run("BEGIN;SELECT pg_advisory_unlock_all();SET TRANSACTION ISOLATION LEVEL SERIALIZABLE") == [("BEGIN",), UNLOCKED, "25001"]
        s.run("ROLLBACK")
        s.run("BEGIN")
        assert s.run("SELECT pg_advisory_unlock_all()") == [UNLOCKED]
        assert s.run("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE") == ["25001"]
        s.run("ROLLBACK")


def the_function(admin):
    """The name means what the search path says, and needs EXECUTE."""
    plain, qualified = "SELECT pg_advisory_unlock_all()", "SELECT pg_catalog.pg_advisory_unlock_all()"
    s = Session("set session authorization sr_user")
    for _ in range(3):
        assert s.run(plain) == s.run(qualified) == [UNLOCKED]
    s.run("set search_path = sr, pg_catalog")
    for _ in range(3):
        assert s.value(plain) == "the user's" and s.run(qualified) == [UNLOCKED]
    s.run("set search_path = pg_catalog, sr")
    assert s.run(plain) == [UNLOCKED]
    s.run("reset search_path")
    assert s.run(plain) == [UNLOCKED]
    admin.run("revoke execute on function pg_catalog.pg_advisory_unlock_all() from public")
    try:
        assert s.run(plain) == s.run(qualified) == ["42501"]
        assert s.run(plain + ";" + plain) == ["42501"]
        assert s.run("SET SESSION AUTHORIZATION DEFAULT;" + plain) == [("SET",), UNLOCKED]
        s.run("set role sr_user")
        assert s.run(plain) == ["42501"]
    finally:
        admin.run("grant execute on function pg_catalog.pg_advisory_unlock_all() to public")
    assert s.run(plain) == [UNLOCKED]
    s.run("reset role; set session authorization sr_user")
    # a schema named asks for USAGE on it, the search path's pg_catalog does not
    admin.run("revoke usage on schema pg_catalog from public")
    try:
        for _ in range(2):
            assert s.run(qualified) == ["42501"] and s.run(plain) == [UNLOCKED]
    finally:
        admin.run("grant usage on schema pg_catalog to public")
    assert s.run(qualified) == [UNLOCKED]


def look_alikes(admin):
    """Texts near the kept ones."""
    s = Session()
    for _ in range(3):
        assert s.run("select pg_advisory_unlock_all()") == [UNLOCKED]
        assert s.run("select pg_advisory_unlock_all() as x")[0][1][0][0] == "x"
        assert s.run("select pg_advisory_unlock_all(), 1")[0][2] == [("", "1")]
        assert s.run("select pg_advisory_unlock_all() limit 0") == [("SELECT 0", UNLOCKED[1], [])]
        assert s.run("select pg_advisory_unlock_all() where false") == [("SELECT 0", UNLOCKED[1], [])]
        assert s.run("select pg_advisory_unlock_all(1)") == ["42883"]
        assert s.run("select pg_advisory_unlock_all(*)") == ["42809"]
        assert s.run("RESET ALL;") == s.run(" RESET ALL ; ") == s.run("RESET ALL") == [("RESET",)]
        assert s.run("RESET ALL; RESET no_such_setting") == [("RESET",), "42704"]
        assert s.run("CLOSE nobody") == ["34000"]
        assert s.run(";") == s.run("") == [("",)]
        assert s.run("SET SESSION AUTHORIZATION DEFAULT; SELEC 1") == ["42601"]


def many_texts(admin):
    """More texts than the server keeps, one after another, while another session goes on with its reset."""
    done, failed = threading.Event(), []

    def reset():
        s = Session()
        while not done.is_set():
            if s.run(RESET) != RESET_ANSWER or s.run("COMMIT") != [("COMMIT",)]:
                failed.append("the reset's answer")
                return

    others = [threading.Thread(target=reset) for _ in range(2)]
    [t.start() for t in others]
    s = Session()
    for n in range(1000):
        assert s.run(f"RESET no_such_{n}") == ["42704"]
        assert s.run("RESET ALL;" + " " * n + "CLOSE ALL") == [("RESET",), ("CLOSE CURSOR ALL",)]
    done.set()
    [t.join() for t in others]
    assert not failed, failed


SETUP = """
drop schema if exists sr cascade;
do $$ begin
  if exists (select from pg_roles where rolname = 'sr_user') then execute 'drop owned by sr_user'; execute 'drop role sr_user'; end if;
end $$;
create role sr_user;
create schema sr; create sequence sr.counter; create table sr.seen(i int);
create function sr.pg_advisory_unlock_all() returns text language sql as $$ select 'the user''s'::text $$;
grant usage on schema sr to sr_user; grant all on sr.counter, sr.seen to sr_user;
do $$ begin execute format('grant temporary on database %I to sr_user', current_database()); end $$;
"""


def main():
    admin = Session()
    assert all(isinstance(a, tuple) for a in admin.run(SETUP))
    for check in (the_reset, in_a_block, the_snapshot, the_function, look_alikes, many_texts):
        check(admin)
        print(check.__name__, "ok")


if __name__ == "__main__":
    main()
