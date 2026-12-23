"""RW: a loop that ends when something else changes, without a word on why it does. Two forms: `while <held> > <bound>`,
which gives things back until a count is under its bound (an eviction whose victim leaves the count as it was turns for
ever), and a loop that waits (a condition variable, a sleep, a park) for another thread's word (a thread that died never
gives it). Neither polls: a cancel, a statement timeout and the server's stop wait with it. RQ covers the hosts' loops over a
statement's work; this one the caches, parks, services and starts around them. Such a loop ticks a Step, or says what ends
it: `// bounded("<category>: <why>")` on its line or the line above, as RQ's."""
import re
from common import G

ID = "RW"
TITLE = "a loop until a count is under its bound, or until another thread's word, that says not why it ends"
INSTEAD = "a for over the most turns it can take, a Step's tick, or // bounded(\"<category>: <why>\") on its line or the line above"
HOME = []
_IN = tuple(G + c + "/src/" for c in ("driver", "exec", "backend", "program", "hosts", "parallel", "pool", "prewarm"))


def SCOPE(path):
    return path.startswith(_IN) and "/src/test/" not in path


_LOOP = re.compile(r"(?:^|[\s=>{(])(?:'\w+\s*:\s*)?(while|loop)\b")
_BOUND = re.compile(r"\bwhile\b[^{]*?(?:>=?\s*\(?&?\*?(?:self\.|s\.|p\.)?\w*(?:cap|keep|budget|limit|target|bytes|share|window|bound|max\w*)\b"
                    r"|!\s*(?:[\w:.]+::)?\w*(?:keeps?|fits?|room)\s*\(|\bover\w*\s*\()")
_WAIT = re.compile(r"\.\s*wait\w*\s*\(|\bpark_timeout\s*\(|(?:\bwaiter|\bthread)::(?:sleep|park\w*)\s*\(")
_TICK = re.compile(r"\.\s*tick\s*\(|\binterrupts::|\bstop\s*\(")
_MARK = re.compile(r"\bbounded\(\s*\"")


def _body(code, n):
    """-> the loop's lines from line index `n` to the brace that closes it."""
    depth, out, seen = 0, [], False
    for l in code[n:n + 200]:
        out.append(l)
        for c in l[_LOOP.search(l).start():] if not seen and len(out) == 1 else l:
            if c == "{":
                depth, seen = depth + 1, True
            elif c == "}":
                depth -= 1
                if seen and depth == 0:
                    return out
    return out


def _cond(code, n):
    """-> the loop's head up to its brace, over at most three lines."""
    return " ".join(code[n:n + 3]).split("{")[0] + "{"


def check(src, ctx):
    hits = []
    for i, l in enumerate(src.code):
        if not _LOOP.search(l) or any(_MARK.search(src.lines[k]) for k in (i, i - 1) if k >= 0):
            continue
        body = "\n".join(_body(src.code, i))
        if _TICK.search(body):
            continue
        # a wait inside a loop of its own is that one's
        own = "\n".join(b for k, b in enumerate(_body(src.code, i)) if k == 0 or not _LOOP.search(b))
        waits = _WAIT.search(own) and not (re.search(r"\bloop\b", l) and re.search(r"\n[^\n]*\bwhile\b[^\n]*\n[^\n]*\.\s*wait", body))
        if _BOUND.search(_cond(src.code, i)) or waits:
            hits.append(i + 1)
    return hits


NEEDS = ("while", "loop")
PLANTED = [
    (G + "driver/src/park/planted.rs", "fn trim(&mut self) {\n    while self.total > self.cap {\n        self.evict();\n    }\n}\n"),
    (G + "exec/src/planted.rs", "fn trim(&mut self) {\n    while !mempolicy::keep::plans_keep(self.weight) {\n        self.evict();\n    }\n}\n"),
    (G + "driver/src/mem/planted.rs", "fn drain() {\n    while q.busy {\n        q = IDLE.wait(q).unwrap();\n    }\n}\n"),
    (G + "hosts/src/planted.rs", "fn done() {\n    while !DONE.load(Acquire) {\n        waiter::sleep(MS);\n    }\n}\n"),
]
CLEAN = [
    (G + "driver/src/park/clean.rs", "fn trim(&mut self) {\n    // bounded(\"other: each turn takes one entry out\")\n    while self.total > self.cap {\n        self.evict();\n    }\n}\n"),
    (G + "exec/src/clean.rs", "fn f(n: usize) {\n    let mut i = 0;\n    while i < n {\n        i += 1;\n    }\n}\n"),
    (G + "driver/src/mem/clean.rs", "fn drain(step: &mut Step) -> R {\n    while q.busy {\n        q = IDLE.wait_timeout(q, MS).unwrap().0;\n        step.tick()?;\n    }\n    Ok(())\n}\n"),
]
