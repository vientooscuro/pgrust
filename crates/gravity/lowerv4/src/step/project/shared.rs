//! Lazy common subexpressions within a single projection row. A repeated
//! SQL function over a bare column can be expensive even on a small page.
//! Match compiled inputs, including which side of the join supplies them.
//! Never share a value across rows, branches that do not call it, or an
//! expression that can change session state.
use gravity_expr::emit::SharedCall;
use gravity_expr::nodes::func::How;
use gravity_expr::{ExprNode, NodeId, Source};
use gravity_ir::builder::FunctionBuilder;
use mcx::{GrowIn, Mcx, PgVec};
use types_core::catalog::{BOOLOID, FLOAT8OID, INT4OID, INT8OID, NUMERICOID, TEXTOID};
use types_core::quiet::SQL_LANGUAGE;

use super::Entry;
use crate::face::step::EXT_AT;
use crate::frame::px::Px;

const MAX_SITES: usize = 32;

#[derive(PartialEq, Eq)]
struct Key {
    function: u32,
    collation: u32,
    result: u32,
    column: (Source, i16, u32),
}

pub(super) struct Use {
    pub entry: usize,
    node: NodeId,
    slot: usize,
}

pub(super) fn find<'g>(px: &Px<'g, '_>, entries: &[Entry]) -> PgVec<'g, Use> {
    let mcx = px.mcx();
    let mut uses = PgVec::new_in(mcx);
    let mut keys: PgVec<'g, Key> = PgVec::new_in(mcx);
    let mut counts = [0u8; MAX_SITES];
    for (entry, item) in entries.iter().enumerate() {
        let Some(id) = item.ex else { continue };
        let ex = px.placed(id);
        if ex.volatile || !ex.held.is_empty() {
            return PgVec::new_in(mcx);
        }
        let p = &ex.c.prog;
        if ex.ext.is_some() || !p.islands.is_empty()
            || !p.sites.iter().any(|s| matches!(s.how, How::Fmgr(_)) && !gravity_expr::catalog::FuncFacts::builtin(s.funcid))
        {
            continue;
        }
        for (i, node) in p.nodes.iter().enumerate() {
            let ExprNode::Func(f) = node else { continue };
            let call = &p.sites[f.site.0 as usize];
            if !matches!(call.how, How::Fmgr(_)) || call.volatile || call.args.len != 1
                || !matches!(call.rettype, BOOLOID | INT4OID | INT8OID | FLOAT8OID | NUMERICOID | TEXTOID)
            {
                continue;
            }
            let arg = p.kids[call.args.start as usize];
            let ExprNode::Var(v) = &p.nodes[arg.0 as usize] else { continue };
            if !(1..EXT_AT).contains(&v.attno) || !matches!(v.typ, INT4OID | INT8OID) {
                continue;
            }
            let key = Key {
                function: call.funcid,
                collation: call.collation,
                result: call.rettype,
                column: (v.src, v.attno, v.typ),
            };
            if uses.len() == MAX_SITES {
                return PgVec::new_in(mcx);
            }
            let slot = match keys.iter().position(|k| *k == key) {
                Some(index) => index,
                None => {
                    if !px.gx.catalog.func(call.funcid).is_ok_and(|f| {
                        f.prolang == Some(SQL_LANGUAGE) && !f.node_arg && !f.retset
                            && matches!(f.volatility, Some(b's' | b'i'))
                    }) {
                        continue;
                    }
                    keys.push_in(key);
                    keys.len() - 1
                }
            };
            counts[slot] += 1;
            uses.push_in(Use { entry, node: NodeId(i as u32), slot });
        }
    }
    uses.retain(|u| counts[u.slot] > 1);
    uses
}

pub(super) fn start<'e>(b: &mut FunctionBuilder<'_>, mcx: Mcx<'e>, uses: &[Use]) -> PgVec<'e, (NodeId, SharedCall)> {
    if uses.is_empty() {
        return PgVec::new_in(mcx);
    }
    let mut slots = [None; MAX_SITES];
    let mut calls = mcx::reserved_in(uses.len(), mcx);
    for u in uses {
        let slot = *slots[u.slot].get_or_insert_with(|| SharedCall::start(b));
        calls.push_in((u.node, slot));
    }
    calls
}
