// `WritePlan::batch` over captured INSERTs: the rows of a statement may go in together only when no call beside them reads
// the table between two of them. The fixtures carry none of a table's own expressions, so `Own` answers `row_exprs`.
use std::fs;

use gravity_decompose::catalog::{AttFact, ExprFp, Facts, IndexExt, IndexFact, InsteadOf, KeyOrder, KeyReq, LeafFact, RelFact};
use gravity_decompose::corpus::{self, FixtureFacts};
use gravity_decompose::decompose_in;
use gravity_decompose::effects::{FuncProps, Parallel, Volatility};
use gravity_decompose::graph::Op;
use gravity_decompose::ops::modifytable::trig_facts::TrigExt;
use gravity_program::Arena;
use mcx::MemoryContext;
use types_nodes::primnodes::FuncExpr;
use types_nodes::Node;

mod harness;

/// What the target's own expressions are: not read, none, or a call of a function.
#[derive(Clone, Copy, PartialEq)]
enum Exprs {
    Unread,
    /// An operator class in SQL or PL.
    Interpreted,
    None,
    Call(u32),
}

struct Own<'a> {
    inner: &'a FixtureFacts,
    exprs: Exprs,
}

const VOLATILE_USER: u32 = 99_001;
const STABLE_USER: u32 = 99_002;

impl Facts for Own<'_> {
    fn rel(&self, relid: u32) -> Option<RelFact> {
        self.inner.rel(relid)
    }
    fn att(&self, relid: u32, attno: i16) -> Option<AttFact> {
        self.inner.att(relid, attno)
    }
    fn att_range(&self, relid: u32, attno: i16) -> Option<(i64, i64)> {
        self.inner.att_range(relid, attno)
    }
    fn index(&self, indexid: u32) -> Option<IndexFact> {
        self.inner.index(indexid)
    }
    fn index_am(&self, indexid: u32) -> gravity_decompose::catalog::IndexAm {
        self.inner.index_am(indexid)
    }
    fn indexes_of(&self, relid: u32, f: &mut dyn FnMut(IndexFact)) {
        self.inner.indexes_of(relid, f)
    }
    fn index_ext(&self, indexid: u32) -> IndexExt {
        self.inner.index_ext(indexid)
    }
    fn att_generated(&self, relid: u32, attno: i16) -> u8 {
        self.inner.att_generated(relid, attno)
    }
    fn key(&self, req: KeyReq) -> Option<KeyOrder> {
        self.inner.key(req)
    }
    fn instead_of(&self, relid: u32) -> InsteadOf {
        self.inner.instead_of(relid)
    }
    fn trig_ext(&self, relid: u32) -> TrigExt {
        self.inner.trig_ext(relid)
    }
    fn partition_leaves(&self, root: u32, f: &mut dyn FnMut(LeafFact)) -> bool {
        self.inner.partition_leaves(root, f)
    }
    fn index_expr(&self, indexid: u32, col: u8) -> Option<ExprFp> {
        self.inner.index_expr(indexid, col)
    }
    fn reads_hash_functions(&self) -> bool {
        self.inner.reads_hash_functions()
    }
    fn func(&self, funcid: u32) -> Option<FuncProps> {
        let user = |volatility| Some(FuncProps { volatility, strict: false, leakproof: false, parallel: Parallel::Safe });
        match funcid {
            VOLATILE_USER => user(Volatility::Volatile),
            STABLE_USER => user(Volatility::Stable),
            3348 => user(Volatility::Stable),
            f => self.inner.func(f),
        }
    }
    fn row_exprs(&self, _relid: u32, f: &mut dyn for<'n> FnMut(Node<'n>, bool)) -> bool {
        if let Exprs::Call(funcid) = self.exprs {
            let ctx = MemoryContext::new("row_exprs");
            f(Node::mk(ctx.mcx(), FuncExpr { funcid, funcresulttype: 16, ..Default::default() }).unwrap(), false);
        }
        self.exprs != Exprs::Unread
    }
    fn keys_compiled(&self, _relid: u32) -> bool {
        self.exprs != Exprs::Interpreted
    }
}

/// (defer, batch) of the one write in fixture `name`, whose statement starts with `sql`.
fn plan_of(name: &str, sql: &str, exprs: Exprs) -> (bool, bool) {
    let text = fs::read_to_string(harness::plans_root().join(name)).unwrap();
    assert!(text.lines().any(|l| l.strip_prefix("-- sql: ").is_some_and(|q| q.starts_with(sql))), "{name} is not {sql}");
    let ctx = MemoryContext::new("modifytable_batch");
    let fx = corpus::load(ctx.mcx(), &text).unwrap();
    let own = Own { inner: &fx.facts, exprs };
    let arena = Arena::new(1 << 20);
    let g = decompose_in(arena.handle(), fx.stmt, &own, fx.mcx).unwrap_or_else(|r| panic!("{sql}: refused {r:?}"));
    let mut found = g.pipelines.iter().flat_map(|p| p.ops.iter()).filter_map(|op| if let Op::Write(w) = op { Some((w.plan.defer, w.plan.batch)) } else { None });
    let first = found.next().unwrap();
    assert!(found.next().is_none(), "{sql}: one write");
    first
}

const SELECT: (&str, &str) = ("cte-001.plan", "INSERT INTO t SELECT i, i % 100, 'c' || i, i * 1.5 FROM generate_series(1, 5000) i");

#[test]
fn an_insert_of_many_rows_is_batched_when_its_tables_own_expressions_are_read() {
    assert_eq!(plan_of(SELECT.0, SELECT.1, Exprs::None), (true, true));
    assert_eq!(plan_of(SELECT.0, SELECT.1, Exprs::Unread), (true, false), "a table whose expressions cannot be read keeps its rows one by one");
}

#[test]
fn a_check_or_index_expression_that_may_read_the_table_keeps_the_rows_one_by_one() {
    assert_eq!(plan_of(SELECT.0, SELECT.1, Exprs::Call(VOLATILE_USER)), (true, false));
    assert_eq!(plan_of(SELECT.0, SELECT.1, Exprs::Call(STABLE_USER)), (true, false), "a user function's own calls are not seen");
    assert_eq!(plan_of(SELECT.0, SELECT.1, Exprs::Interpreted), (true, false));
    // pg_current_xact_id_if_assigned: NULL until a row went in
    assert_eq!(plan_of(SELECT.0, SELECT.1, Exprs::Call(3348)), (true, false));
}

#[test]
fn a_conflict_arm_a_cte_write_and_one_row_are_not_batched() {
    assert!(!plan_of("regress-063.plan", "INSERT INTO u SELECT a + 200000, b, c FROM t WHERE a < 3 ON CONFLICT", Exprs::None).1);
    assert!(!plan_of("cte-030.plan", "WITH ins AS (INSERT INTO u VALUES", Exprs::None).1);
    assert!(!plan_of("regress-062.plan", "INSERT INTO u VALUES (100000, 1, 'new')", Exprs::None).1);
}

#[test]
fn a_routed_insert_leaves_each_leafs_own_expressions_to_its_host() {
    assert_eq!(plan_of("part-001.plan", "INSERT INTO part SELECT", Exprs::Unread), (true, true));
}

/// A scan of the target prunes its pages, so a row put in after it may go elsewhere than one put in before it.
#[test]
fn an_insert_from_its_own_table_keeps_its_rows_one_by_one() {
    assert_eq!(plan_of("regress-full/bit-007.plan", "INSERT INTO BIT_SHIFT_TABLE SELECT b>>1 FROM BIT_SHIFT_TABLE", Exprs::None), (true, false));
    assert_eq!(plan_of("regress-full/indexing-016.plan", "insert into idxpart select a * 2, b || b from idxpart", Exprs::None), (true, false));
}
