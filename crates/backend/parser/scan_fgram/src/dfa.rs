// flex -CF transitions grouped by identical input columns in build.rs.
// A zero transition leaves the current state's action in effect.

include!(concat!(env!("OUT_DIR"), "/dfa.rs"));

pub const YY_STATE_EOF_BASE: i32 = YY_END_OF_BUFFER + 1;
const _: () = assert!(YY_NUM_RULES + 1 == YY_END_OF_BUFFER);

impl<'mcx> crate::Scanner<'mcx> {
    #[inline]
    pub(crate) fn dfa_match(&self) -> (i32, usize) {
        let mut state = YY_START_STATE[1 + 2 * self.state as usize];
        let mut cp = self.pos;
        loop {
            let class = YY_CLASS[self.at(cp) as usize];
            let next = YY_NEXT[class as usize][state as usize];
            if next == 0 {
                break;
            }
            state = next;
            cp += 1;
        }
        (i32::from(YY_ACTION[state as usize]), cp)
    }

    // yy_get_previous_state + yy_try_NUL_trans: rescan the token, mapping NUL
    // (buffer sentinel or embedded) to flex class 256; the jam position gives
    // the true longest match. Zero-length at end of input selects the
    // <<EOF>> action for the active start condition.
    #[cold]
    pub(crate) fn handle_eob(&self) -> (i32, usize) {
        let len = self.scanbuf.len();
        let mut state = YY_START_STATE[1 + 2 * self.state as usize];
        let mut cp = self.tok_start;
        while cp < len {
            let c = self.scanbuf[cp];
            let class = YY_CLASS[if c == 0 { 256 } else { c as usize }];
            let next = YY_NEXT[class as usize][state as usize];
            if next == 0 {
                break;
            }
            state = next;
            cp += 1;
        }
        if cp == self.tok_start {
            if cp >= len {
                return (YY_STATE_EOF_BASE + self.state as i32, cp);
            }
            panic!("scan_fgram: scanner jammed at byte offset {cp}");
        }
        (i32::from(YY_ACTION[state as usize]), cp)
    }
}
