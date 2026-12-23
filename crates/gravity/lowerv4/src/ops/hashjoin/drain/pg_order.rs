//! A spooled drain's rows in PostgreSQL's order, where a write reads it: `ON CONFLICT` stores the first row of a key
//! (rerun/spool/upsert.rs `order_free` says when no order matters), a LIMIT below the write the first rows, an UPDATE or
//! DELETE writes a target row from the first row that reaches it (lower.rs `first_row_writes`). The drain
//! hands its build's records on in record order; here the probe spools each joined row with its clauses' hash values, the
//! reader (spool.rs) then puts every drained row there with its record's index too, and the host sorts them all as
//! ExecHashJoin returns them: batch by batch, each batch's joined rows in the probe's order, then its unmatched rows as
//! ExecScanHashTableForUnmatched walks the table (program cost/pg_hash.rs, where what is not PostgreSQL's to the row is
//! listed). The build runs serial and keeps its records in input order (`A_ORDER`). NULL-keyed rows come last, in input
//! order, as PostgreSQL 19 returns the tuplestore it keeps them in. A RIGHT SEMI drain's probe hands each build row on at
//! its first match (`semi_hands`), so its rows are all joined ones. One probe row's matches come in the chain's order of a
//! table that did not grow, as in every served hash join. What is not placed: the order inside another hash join the drain's
//! rows pass (its build may run parallel, chain_order.rs), and the first of several source rows where the target's own scan
//! probes the source's hash with no drain. A helper file (no rows). Owner M7-DRAIN.
use gravity_decompose::graph::DrainOrder;
use gravity_decompose::join::JoinDesc;
use gravity_decompose::Op;
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{ConvOp, HostFlags, IntCond, Type, Value};
use gravity_program::cost::pg_hash;
use gravity_program::{Cmd, NumTypmod, Rep, Until};
use mcx::{GrowIn, PgVec};
use types_nodes::Node;

use crate::cell::{At, Cell, CellHome, CellLife, Nullable};
use crate::face::step::ExprFace;
use crate::frame::env::Env;
use crate::frame::px::{ExId, Px};
use crate::frame::row::RowVals;
use crate::graph::Gx;
use crate::rerun::spool::rec::Rec;

/// The type of the sort's columns in the spool's record.
pub(crate) const INT8: u32 = 20;

impl<'g, 'p> Gx<'g, 'p> {
    /// Drain `d`'s build and its order, where the statement notes one (decompose join.rs `drain_order`).
    fn drain_place(&self, d: usize) -> Option<(usize, &'g DrainOrder<'p>)> {
        let ps = self.pipelines();
        let m = ps[d].ops.iter().find_map(|o| if let Op::Join(JoinDesc::Drain { matches, .. }) = o { Some(*matches) } else { None })?;
        let k = self.life_of(d, m)?.0 as usize;
        let (slot, hash) = ps[k].ops.iter().rev().find_map(|o| if let Op::Join(JoinDesc::Probe { slot, inner_node, .. }) = o { Some((*slot, *inner_node)) } else { None })?;
        let b = self.life_of(k, slot)?.0 as usize;
        Some((b, self.graph.drain_orders.iter().find(|o| o.hash_node == hash)?))
    }

    /// Every hash join drain of the statement can hand its rows on in PostgreSQL's order; one a nest embeds cannot.
    pub(crate) fn drains_placed(&self) -> bool {
        let ps = self.pipelines();
        let drains = |ops: &[Op<'_>]| ops.iter().any(|o| matches!(o, Op::Join(JoinDesc::Drain { .. })));
        !self.graph.drain_orders.is_empty() && !ps.inners().iter().any(|(_, p)| drains(&p.ops)) && (0..ps.len()).all(|d| !drains(&ps[d].ops) || self.drain_place(d).is_some())
    }

    /// Graph drain `d`'s build and order when a write over it reads its rows' order: an INSERT's ON CONFLICT or LIMIT, an
    /// UPDATE or DELETE that takes a target row's first source row; its own write, or the root's.
    pub(crate) fn sorted_drain(&self, d: usize) -> Option<(usize, &'g DrainOrder<'p>)> {
        let ps = self.pipelines();
        if d >= ps.len() || self.graph.drain_orders.is_empty() {
            return None;
        }
        // asked for each op and record of a build and a drain
        let (key, orders) = (crate::memo::key_of(&self.graph.pipelines), &self.graph.drain_orders);
        if let Some(Some(known)) = crate::memo::read(key, |m| m.sorted.get(d).copied().flatten()) {
            return known.map(|(b, i)| (b, &orders[i]));
        }
        let reads = |q: usize| {
            let ops = &ps[q].ops[..];
            ops.iter().enumerate().any(|(j, o)| match o {
                Op::Write(w) if w.cmd == Cmd::Insert => crate::rerun::spool::upsert::order_free(self, ops, j, w).is_err() || crate::frame::iface::holds_limit(&ops[..j]),
                Op::Write(w) if matches!(w.cmd, Cmd::Update | Cmd::Delete) => self.first_row_writes(q),
                _ => false,
            })
        };
        let sorted = (reads(d) || reads(self.graph.root as usize)).then(|| self.drain_place(d)).flatten();
        crate::memo::write(key, |m| {
            m.sorted.resize(ps.len(), None);
            m.sorted[d] = Some(sorted.map(|(b, o)| (b, orders.iter().position(|x| core::ptr::eq(x, o)).unwrap_or(0))));
        });
        sorted
    }

    /// Whether a drain of build `b` is sorted (`sorted_drain`): the build then keeps its input's order.
    pub(crate) fn sorted_build(&self, b: usize) -> bool {
        !self.graph.drain_orders.is_empty() && (0..self.pipelines().len()).any(|d| self.sorted_drain(d).is_some_and(|s| s.0 == b))
    }

    /// The INNER_VAR columns the hash values of build `b`'s sorted drain read, into its records' payload.
    pub(crate) fn sort_reads(&self, b: usize, uses: &mut dyn FnMut(Node<'_>)) {
        if self.graph.drain_orders.is_empty() {
            return;
        }
        for (_, o) in (0..self.pipelines().len()).filter_map(|d| self.sorted_drain(d)).filter(|s| s.0 == b) {
            o.keys.iter().for_each(&mut *uses);
        }
    }
}

/// The hash values of a sorted drain's clauses over a row that holds the build's columns: the probe's joined one, or a
/// drained one.
pub(crate) struct Hashes<'g> {
    keys: PgVec<'g, ExId>,
    node: i32,
}

impl<'g> Hashes<'g> {
    /// Drain `d`'s, made for op `at`; `None` when its order does not show (`sorted_drain`).
    pub(crate) fn of(px: &mut Px<'g, '_>, d: usize, at: (usize, usize)) -> Option<Hashes<'g>> {
        let (_, o) = px.gx.sorted_drain(d)?;
        let node = px.gx.pipelines()[d].node_id;
        let ex: &'static ExprFace = crate::frame::iface::expr_face(&node);
        let mut keys = PgVec::new_in(px.mcx());
        for k in o.keys.iter() {
            keys.push_in(ex.0.compile_at(px, at, k, None, node));
        }
        Some(Hashes { keys, node })
    }

    /// The columns the sort adds to the spool's record: a hash value per clause, then the record's index.
    pub(crate) fn columns(gx: &Gx<'_, '_>, d: usize) -> usize {
        gx.sorted_drain(d).map_or(0, |(_, o)| o.keys.len() + 1)
    }

    /// Those columns over `row`, the drained record `index` or a joined row (NULL).
    pub(crate) fn cells<'e>(&self, b: &mut FunctionBuilder<'_>, env: &mut Env<'e, '_>, row: &RowVals<'_>, index: Option<Value>) -> PgVec<'e, (Value, Option<Value>)> {
        let ex: &'static ExprFace = crate::frame::iface::expr_face(&self.node);
        let mut out = PgVec::new_in(env.mcx);
        for &k in self.keys.iter() {
            let (v, valid) = ex.0.emit(b, env, self.node, row, k);
            let v = if b.value_type(v) == Type::I64 { v } else { b.conv(ConvOp::Sext, Type::I64, v) };
            let off = b.bconst(false);
            let null = b.icmp(IntCond::Eq, valid, off);
            out.push_in((v, Some(null)));
        }
        out.push_in(match index {
            Some(i) => (i, None),
            None => (env.zero, Some(b.bconst(true))),
        });
        out
    }
}

/// The sort of a drain's rows: their hash values and the table's words.
pub(crate) struct Sort<'g> {
    pub(crate) hashes: Hashes<'g>,
    est: u64,
    /// The planned width, the skew table's bit past it.
    width: u64,
    charge: u32,
}

impl<'g> Sort<'g> {
    /// Drain `d`'s sort (its Drain op `jd`), or `None` when its order does not show.
    pub(crate) fn of(px: &mut Px<'g, '_>, d: usize, jd: usize) -> Option<Sort<'g>> {
        let gx = px.gx;
        let (b, o) = gx.sorted_drain(d)?;
        let hashes = Hashes::of(px, d, (d, jd))?;
        let est = gravity_lower::inputs::key::decide(b, true, gx.pipelines()[b].desc.build_rows, |rows, _| pg_hash::kept_estimate(rows), [0; 4]);
        fires::fire("join.drain.pg_order"); // shapecheck fire signal: a drain's rows sorted into PostgreSQL's order for an INSERT that reads it
        Some(Sort { hashes, est, width: o.width.max(0) as u64 | (o.skew as u64) << 32, charge: o.charge })
    }

    /// The spool's records from `from` on sorted: `to` its count, `total` the build's keyed records.
    pub(crate) fn sort(&self, b: &mut FunctionBuilder<'_>, env: &mut Env, rec: &Rec<'_>, (from, to, total): (Value, Value, Value)) {
        let f = b.declare_host_once("drain_pg_order", &[Type::Ptr, Type::I64, Type::I64, Type::I64, Type::I64, Type::I64, Type::I64, Type::I64], Some(Type::I64), super::raw::drain_pg_order as *const () as usize, HostFlags { may_error: true, touches_memory: true, ..HostFlags::default() });
        let h = b.load(Type::I64, env.params, rec.words().0 as i32 * 8);
        let (est, width) = (b.iconst(Type::I64, self.est as i64), b.iconst(Type::I64, self.width as i64));
        let shape = b.iconst(Type::I64, (self.charge as u64 | (rec.columns() as u64) << 32 | (self.hashes.keys.len() as u64) << 48) as i64);
        let r = b.call_host(f, &[env.ctx, h, from, to, total, est, width, shape], Some(Type::I64)).expect("drain_pg_order returns a status");
        crate::rerun::spool::rec::raise_below_zero(b, env, r);
    }
}

/// An int8 cell of the sort's columns.
pub(crate) fn int8_cell() -> Cell {
    let life = CellLife { until: Until::Row, home: CellHome::FrameSlot };
    Cell { rep: Rep::of_storage(8, true), typid: INT8, num: NumTypmod::NONE, life, at: At::Slot(0), null: Nullable::Maybe }
}

/// A row's place: NULL-keyed rows last, the batch, the joined rows before the drained, then the table's order.
type Place = (bool, u32, bool, u32, u64, u64);

/// `drain_pg_order`'s body: the records of `spool` (each `nc` datum words, then a null byte per column; the last `nkeys + 1`
/// the sort's) in PostgreSQL's order. `work` holds their keys and `one` a record.
pub(crate) fn arrange(spool: &mut [u64], nc: usize, nkeys: usize, u: &pg_hash::Unmatched, work: &mut Vec<(Place, usize)>, one: &mut Vec<u64>) {
    let rec = nc + nc.div_ceil(8);
    let first = nc - nkeys - 1;
    for (i, r) in spool.chunks_exact(rec).enumerate() {
        let null = |c: usize| r[nc + c / 8].to_ne_bytes()[c % 8] != 0;
        let hash = (first..nc - 1).fold(0u32, |h, c| h.rotate_left(1) ^ r[c] as u32);
        let at = r[nc - 1];
        let place = if null(nc - 1) {
            (false, u.batch(hash), false, 0, 0, i as u64)
        } else if (first..nc - 1).any(null) {
            (true, 0, true, 0, 0, at)
        } else {
            let (batch, bucket, chunk, last) = u.at(hash, at);
            (false, batch, true, bucket, chunk, last)
        };
        work.push((place, i)); // alloc: Exec charged by the caller
    }
    work.sort_unstable();
    // each cycle of the permutation walked once, one record held
    for i in 0..work.len() {
        if work[i].1 == i {
            continue;
        }
        one.clear();
        one.extend_from_slice(&spool[i * rec..(i + 1) * rec]); // alloc: Exec charged by the caller
        let mut to = i;
        loop {
            let from = core::mem::replace(&mut work[to].1, to);
            if from == i {
                spool[to * rec..(to + 1) * rec].copy_from_slice(one);
                break;
            }
            spool.copy_within(from * rec..(from + 1) * rec, to * rec);
            to = from;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records of one payload word, a hash value and the record's index: the buckets in order, a bucket's last row first, the
    /// NULL-keyed rows last in input order, each record whole.
    #[test]
    fn a_drains_rows_come_as_postgresql_scans_its_table() {
        let s = pg_hash::HashSizes { buckets: 4, first_buckets: 4, batches: 1, first_batches: 1, space: 0 };
        let u = pg_hash::Unmatched::new(&s, 48);
        let rows = [(10, Some(5)), (11, None), (12, Some(1)), (13, Some(0)), (14, None), (15, Some(9)), (16, Some(2))];
        let mut spool: Vec<u64> = Vec::new();
        for (i, &(p, h)) in rows.iter().enumerate() {
            let nulls = u64::from_ne_bytes([0, h.is_none() as u8, 0, 0, 0, 0, 0, 0]);
            spool.extend([p, h.unwrap_or(0), i as u64, nulls]);
        }
        arrange(&mut spool, 3, 1, &u, &mut Vec::new(), &mut Vec::new());
        let got: Vec<u64> = spool.chunks(4).map(|r| r[0]).collect();
        assert_eq!(got, [13, 15, 12, 10, 16, 11, 14]);
        assert!(spool.chunks(4).all(|r| rows[r[2] as usize].0 == r[0] && (r[3] != 0) == rows[r[2] as usize].1.is_none()), "a record moved whole");
    }

    /// Two batches: each one's joined rows (no index) as the probe handed them on, then its drained ones.
    #[test]
    fn a_batch_comes_whole_before_the_next() {
        let s = pg_hash::HashSizes { buckets: 4, first_buckets: 4, batches: 2, first_batches: 2, space: 0 };
        let joined = u64::from_ne_bytes([0, 0, 1, 0, 0, 0, 0, 0]);
        let mut spool: Vec<u64> = [[10, 4, 0, joined], [11, 0, 0, joined], [12, 5, 0, joined], [13, 1, 0, joined], [14, 6, 0, 0], [15, 2, 1, 0], [16, 1, 2, 0]].concat();
        arrange(&mut spool, 3, 1, &pg_hash::Unmatched::new(&s, 48), &mut Vec::new(), &mut Vec::new());
        assert_eq!(spool.chunks(4).map(|r| r[0]).collect::<Vec<_>>(), [11, 13, 16, 15, 10, 12, 14]);
    }
}
