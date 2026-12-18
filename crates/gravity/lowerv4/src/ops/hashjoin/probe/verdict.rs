//! A matched hash record may be tested by the same text filter many times.
//! Retain only a Boolean verdict in two unused payload NULL bits. Evaluate it
//! lazily in the filter, after the join has recorded a match. In particular,
//! rejecting a match does not create a NULL-extended row.

use gravity_decompose::{join::JoinDesc, Op};
use gravity_ir::{builder::FunctionBuilder, ConvOp, IntBinOp, IntCond, Type, Value};
use types_core::{BOOLOID, INT4OID, TEXTOID, VARCHAROID};
use types_nodes::jointype::JoinType;
use types_nodes::nodes_enums::CmdType;
use types_nodes::primnodes::{INNER_VAR, OUTER_VAR};
use types_nodes::{Node, NodeTag};

use crate::frame::env::Env;
use crate::frame::px::{ExId, Px};
use crate::frame::row::RowVals;
use crate::ops::hashjoin::{build_side::Shape, layout::LINK_NULLS};

const TEXT_LIKE: u32 = 1209;
const LOWER: u32 = 870;
const INT4_EQ: u32 = 96;

// The outer key is non-NULL and equal to this record's int4 key on
// every match. Nothing else from an outer row can affect the answer.
fn stable(q: Node<'_>, key: i16) -> bool {
    let Some(like) = q.as_op_expr().filter(|x| x.opno == TEXT_LIKE && x.args.len() == 2) else { return false };
    if !like.args.nth(0).as_func_expr().is_some_and(|f| f.funcid == LOWER) || like.args.nth(1).as_const().is_none() {
        return false;
    }
    let plain = |t| matches!(t, TEXTOID | VARCHAROID | INT4OID | BOOLOID);
    let mut rhs = false;
    gravity_decompose::expr::walk(q, &mut |n| match n.node_tag() {
        NodeTag::T_Var => n.as_var().is_some_and(|v| {
            rhs |= v.varno == INNER_VAR;
            v.varattno > 0 && v.varlevelsup == 0 && plain(v.vartype) &&
                (v.varno == INNER_VAR || (v.varno == OUTER_VAR && v.varattno == key && v.vartype == INT4OID))
        }),
        NodeTag::T_Const => n.as_const().is_some_and(|c| plain(c.consttype)),
        NodeTag::T_FuncExpr => n.as_func_expr().is_some_and(|f| f.funcid == LOWER && !f.funcretset),
        NodeTag::T_OpExpr => n.as_op_expr().is_some_and(|x| matches!(x.opno, TEXT_LIKE | INT4_EQ | 98 | 654) && !x.opretset),
        NodeTag::T_CaseExpr | NodeTag::T_CaseWhen | NodeTag::T_BoolExpr | NodeTag::T_CoalesceExpr => true,
        NodeTag::T_NullTest => n.as_null_test().is_some_and(|t| !t.argisrow),
        NodeTag::T_RelabelType => n.as_relabel_type().is_some_and(|t| plain(t.resulttype)),
        _ => false,
    }) && rhs
}

pub(super) fn eligible(px: &Px<'_, '_>, k: usize, j: usize, sh: &Shape) -> bool {
    let gx = px.gx;
    let p = &gx.pipelines()[k];
    let Some(Op::Filter(q)) = p.ops.get(j + 1) else { return false };
    let Op::Join(JoinDesc::Probe { jointype: JoinType::JOIN_LEFT, clauses, keys, qual, catalog: false, .. }) = &p.ops[j] else { return false };
    // Probe::make excludes kept spill pairs. Require the original
    // identities too, since the copy for a pair has no kept state.
    if clauses.len() != 1 || keys.len() != 1 || !qual.is_nil()
        || !clauses.nth(0).as_op_expr().is_some_and(|o| o.opno == INT4_EQ)
        || sh.payload.len() > LINK_NULLS - 2 || sh.swapped || sh.probe != Some(k)
        || px.ident(k) != k || px.ident(sh.build) != sh.build
        || k != gx.graph.root as usize || crate::lifetime::bound::reopened(px, k)
        || crate::lifetime::bound::reopened(px, sh.build)
    {
        return false;
    }
    let Some(v) = keys.nth(0).as_var().filter(|v| v.varno == OUTER_VAR && v.vartype == INT4OID && v.varattno > 0) else { return false };
    let Some(stmt) = gx.graph.stmt else { return false };
    if stmt.commandType != CmdType::CMD_SELECT || !stmt.rowMarks.is_nil() || stmt.hasModifyingCTE || !stmt.subplans.is_nil()
        || !stable(*q, v.varattno) {
        return false;
    }
    // A different probe may test a different expression on the same row.
    let is_reader = |o: &Op<'_>| matches!(o, Op::Join(JoinDesc::Probe { slot, .. }) if *slot == sh.slot);
    gx.pipelines().iter().flat_map(|p| p.ops.iter()).filter(|op| is_reader(op)).count() == 1 &&
        !gx.pipelines().inners().into_iter().any(|(_, p)| p.ops.iter().any(is_reader))
}

impl super::Probe<'_> {
    pub(crate) fn verdict_step(&self, env: &Env) -> Option<usize> {
        // Only the final descriptor includes the serial requirements
        // of the full continuation. A worker must never write this link.
        self.post_match.filter(|_| env.serial && !self.sh.mult.get() && self.sh.dedup.get() == 0
            && self.sh.hoist.get().is_none() && self.sh.rec.get() > self.sh.link_off() as u32 + 8)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Verdict {
    pub node: i32,
    pub step: usize,
    pub addr: Value,
    pub link: Value,
    pub offset: i32,
    pub fill: Option<Value>,
}

impl Verdict {
    pub(crate) fn test(self, b: &mut FunctionBuilder<'_>, env: &mut Env, row: &RowVals, q: ExId) -> Value {
        let done = b.create_block(&[Type::Bool]);
        let fresh = b.create_block(&[]);
        // 00 unseen, 01 false/NULL, 10 true. A shared NULL fill supplies
        // zeroes and evaluates the filter without writing any record.
        let high = b.iconst(Type::I64, 62);
        let bits = b.int_bin(IntBinOp::Ushr, self.link, high);
        let cached = b.icmp(IntCond::Ne, bits, env.zero);
        let passed = b.icmp(IntCond::Ne, bits, env.one);
        b.cond_br(cached, (done, &[passed]), (fresh, &[]));
        b.switch_to(fresh);
        // The cached arm has no evaluation. Values created only on the
        // fresh arm must not be reused after the branches join.
        let pass = env.aside(|env| crate::step::expr::pred(b, env, self.node, row, q));
        if let Some(fill) = self.fill {
            let store = b.create_block(&[]);
            b.cond_br(fill, (done, &[pass]), (store, &[]));
            b.switch_to(store);
        }
        let (yes, no) = (b.iconst(Type::I64, i64::MIN), b.iconst(Type::I64, 1 << 62));
        let mask = b.select(pass, yes, no);
        let link = b.int_bin(IntBinOp::Or, self.link, mask);
        let rec = b.conv(ConvOp::IntToPtr, Type::Ptr, self.addr);
        b.store(rec, self.offset, link);
        b.br(done, &[pass]);
        b.switch_to(done);
        b.block_params(done)[0]
    }
}
