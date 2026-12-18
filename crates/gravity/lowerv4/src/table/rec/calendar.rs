//! Share a calendar field at its first use in this input row. In particular
//! a date cast inside an untaken CASE arm must never raise here.
use super::{AccAt, Agg, Arg, CellRef, Env, FunctionBuilder, GroupRec, IntBinOp, RowVals, Value};
use crate::face::step::EXT_AT;
use gravity_expr::emit::prim::datetime::{self, DtForm};
use gravity_expr::emit::SharedCall;
use gravity_expr::nodes::func::How;
use gravity_expr::{ExprNode, NodeId, Source};
use types_core::catalog::{DATEOID, FLOAT8OID, TIMESTAMPOID};

// A fixed bound on both the recognition pass and generated stack slots.
const MAX: usize = 32;
const TIMESTAMP_PART: u32 = 2021;
const DATE_TIMESTAMP: u32 = 2024;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Field {
    form: DtForm,
    source: Source,
    attno: i16,
    typ: u32,
    coll: u32,
}

pub(super) type Use = (NodeId, SharedCall);

fn field(env: &Env, a: &Agg<'_>) -> Option<(Field, NodeId)> {
    let [Arg::Ex { id, .. }] = a.args.as_slice() else { return None };
    let ex = env.placed(*id);
    let p = &ex.c.prog;
    if a.filter.is_some() || a.d.mods.distinct != 0 || a.d.mods.order != 0
        || ex.volatile || !ex.held.is_empty() || ex.ext.is_some()
        || !p.islands.is_empty() || !p.sites.iter().any(|c| c.funcid == TIMESTAMP_PART)
    {
        return None;
    }
    let mut found = None;
    for (i, n) in p.nodes.iter().enumerate() {
        let ExprNode::Func(f) = n else { continue };
        let c = &p.sites[f.site.0 as usize];
        if c.funcid != TIMESTAMP_PART { continue; }
        if found.is_some() || c.args.len != 2 || c.volatile || !c.strict || c.rettype != FLOAT8OID
            || !matches!(c.how, How::Shim {..})
        {
            return None;
        }
        // Same constant unit the emitter bakes into this call. A dynamic
        // unit, local time zone or arbitrary operand cannot use the slot.
        let form = datetime::form_of(p, c, "timestamp_part", false)?;
        let arg = p.kids[c.args.start as usize + 1];
        let v = match &p.nodes[arg.0 as usize] {
            ExprNode::Var(v) if v.typ == TIMESTAMPOID => v,
            ExprNode::Func(f) => {
                let cast = &p.sites[f.site.0 as usize];
                if cast.funcid != DATE_TIMESTAMP || cast.nargs != 1 || cast.args.len != 1 || cast.volatile || !cast.strict
                    || cast.rettype != TIMESTAMPOID || !matches!(cast.how, How::Shim {..})
                {
                    return None;
                }
                let x = p.kids[cast.args.start as usize];
                let ExprNode::Var(v) = &p.nodes[x.0 as usize] else { return None };
                if v.typ != DATEOID { return None; }
                v
            }
            _ => return None,
        };
        if !(1..EXT_AT).contains(&v.attno) { return None; }
        let key = Field { form, source: v.src, attno: v.attno, typ: v.typ, coll: c.collation };
        found = Some((key, NodeId(i as u32)));
    }
    found
}

impl GroupRec<'_, '_> {
    pub(crate) fn step_slots(&self, b: &mut FunctionBuilder<'_>, env: &mut Env, row: &RowVals, rec: Value, images: Option<Value>) {
        // Emit one lazy slot per repeated field in the row body. Every
        // use still evaluates its own CASE, including any earlier errors.
        let mut slots: [Option<Use>; MAX] = [None; MAX];
        if (2..=MAX).contains(&self.aggs.len()) {
            let mut fields = [None; MAX];
            for (i, a) in self.aggs.iter().enumerate() {
                let Some((key, node)) = field(env, a) else { continue };
                fields[i] = Some((key, node));
                if let Some((j, other)) = fields[..i].iter().enumerate().find_map(|(j, &pair)| {
                    pair.and_then(|(prior, n)| (key == prior).then_some((j, n)))
                }) {
                    let slot = slots[j].get_or_insert_with(|| (other, SharedCall::start(b))).1;
                    slots[i] = Some((node, slot));
                }
            }
        }
        for (i, a) in self.aggs.iter().enumerate() {
            self.step_shared(b, env, row, a, AccAt::Slot(rec, a.d.slot, images), slots.get(i).copied().flatten());
        }
    }
}

pub(super) fn arg<'r>(b: &mut FunctionBuilder<'_>, env: &mut Env, node: i32, row: &RowVals, a: &'r Agg<'_>, site: Use) -> CellRef<'r> {
    let [Arg::Ex { id, cell }] = a.args.as_slice() else { unreachable!() };
    let (val, valid) = crate::step::expr::emit_shared(b, env, node, row, *id, &[site]);
    let t = b.bconst(true);
    CellRef { cell, val, null: Some(b.int_bin(IntBinOp::Xor, valid, t)) }
}
