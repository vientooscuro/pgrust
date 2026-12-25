//! A short list a join search builds and drops for every pair of paths: on the stack up to `N`, else in the planner's
//! context.
use core::ops::{Deref, DerefMut};

use mcx::{Mcx, PgVec};
use types_pathnodes::{PathKey, RinfoId};

pub struct Short<'mcx, T: Copy, const N: usize> {
    len: usize,
    buf: [T; N],
    // Holds the whole list once it outgrew `buf`.
    wide: Option<PgVec<'mcx, T>>,
    mcx: Mcx<'mcx>,
}

pub type Keys<'mcx> = Short<'mcx, PathKey, 4>;
pub type Clauses<'mcx> = Short<'mcx, RinfoId, 4>;

pub const NO_KEY: PathKey = PathKey { pk_eclass: None, pk_opfamily: 0, pk_cmptype: 0, pk_nulls_first: false };

impl<'mcx, T: Copy, const N: usize> Short<'mcx, T, N> {
    #[inline]
    pub fn new(mcx: Mcx<'mcx>, filler: T) -> Self {
        Short { len: 0, buf: [filler; N], wide: None, mcx }
    }

    #[inline]
    pub fn push(&mut self, x: T) {
        if self.len < N {
            self.buf[self.len] = x;
        } else {
            self.push_wide(x);
        }
        self.len += 1;
    }

    #[cold]
    #[inline(never)]
    fn push_wide(&mut self, x: T) {
        let (buf, mcx) = (&self.buf, self.mcx);
        let wide = self.wide.get_or_insert_with(|| {
            let mut v = PgVec::with_capacity_in(2 * N, mcx);
            v.extend_from_slice(buf);
            v
        });
        wide.push(x);
    }

    #[inline]
    pub fn extend_from(&mut self, list: &[T]) {
        list.iter().for_each(|&x| self.push(x));
    }
}

impl<T: Copy, const N: usize> Deref for Short<'_, T, N> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        match &self.wide {
            None => &self.buf[..self.len],
            Some(wide) => wide,
        }
    }
}

impl<T: Copy, const N: usize> DerefMut for Short<'_, T, N> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        match &mut self.wide {
            None => &mut self.buf[..self.len],
            Some(wide) => wide,
        }
    }
}

#[cfg(test)]
#[test]
fn a_short_list_moves_whole_to_the_context() {
    let ctx = mcx::MemoryContext::new_bump("short list");
    for n in 0..11u32 {
        let mut s: Short<'_, u32, 4> = Short::new(ctx.mcx(), 0);
        s.extend_from(&(0..n).collect::<Vec<_>>());
        assert_eq!(*s, *(0..n).collect::<Vec<_>>());
        assert_eq!(s.wide.is_some(), n > 4);
    }
}
