//! Store varlena output columns of a wide projection in one loop per 64 columns.

use gravity_expr::byref::{self, ByRef};
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{ConvOp, IntBinOp, IntCond, Type, Value};

use crate::end::output::Col;

/// Emit one bounded copy loop per mask. Fixed-width references keep the
/// original path and order. A mask is exhausted in at most 64 iterations.
pub(super) fn mask(cols: &[Col]) -> u64 {
    debug_assert!(cols.len() <= 64);
    let mut mask = 0u64;
    for (i, c) in cols.iter().enumerate() {
        match c.byref {
            Some(-1) => mask |= 1u64 << i,
            Some(_) => return 0,
            None => {}
        }
    }
    if mask.count_ones() < 8 { 0 } else { mask }
}

/// The row is still private to this producer. Its null bytes are final,
/// and only valid varlena pointers need replacement before COUNT advances.
pub(super) fn copy(b: &mut FunctionBuilder<'_>, o: Value, dv: Value, dn: Value, first: i32, mask: u64) {
    let zero = b.iconst(Type::I64, 0);
    let one = b.iconst(Type::I64, 1);
    let bits = b.iconst(Type::I64, mask as i64);
    let head = b.create_block(&[Type::I64, Type::I64]);
    let copy = b.create_block(&[]);
    let advance = b.create_block(&[]);
    let done = b.create_block(&[]);
    b.br(head, &[zero, bits]);
    b.switch_to(head);
    b.mark_loop_header(head);
    let i = b.block_params(head)[0];
    let bits = b.block_params(head)[1];
    let vp = b.ptr_add(dv, i, 8, first * 8);
    let np = b.ptr_add(dn, i, 1, first);
    let null = b.load_zext(Type::I8, np, 0);
    let valid = b.int_bin(IntBinOp::Xor, null, one);
    let col = b.int_bin(IntBinOp::And, bits, valid);
    let needed = b.icmp(IntCond::Ne, col, zero);
    b.cond_br(needed, (copy, &[]), (advance, &[]));
    b.switch_to(copy);
    let value = b.load(Type::I64, vp, 0);
    let src = b.conv(ConvOp::IntToPtr, Type::Ptr, value);
    let len = byref::image_len(b, src, -1);
    let seven = b.iconst(Type::I64, 7);
    let align = b.iconst(Type::I64, !7);
    let up = b.int_bin(IntBinOp::Add, len, seven);
    let size = b.int_bin(IntBinOp::And, up, align);
    let c = ByRef { value, valid: b.bconst(true), typlen: -1 };
    byref::store(b, o, vp, np, 0, c, byref::Size { len, size });
    b.br(advance, &[]);
    b.switch_to(advance);
    let next = b.int_bin(IntBinOp::Add, i, one);
    let rest = b.int_bin(IntBinOp::Ushr, bits, one);
    let more = b.icmp(IntCond::Ne, rest, zero);
    b.cond_br(more, (head, &[next, rest]), (done, &[]));
    b.switch_to(done);
}
