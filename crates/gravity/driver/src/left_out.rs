//! What a rerun set's kept members owe after a run in which an empty side left some of them out (`Exec::left_out`).
use gravity_program::protos::{pulled, Proto, ProtoKind};
use gravity_program::Pipeline;

/// Whether a run left a pipeline out: PG has not run it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Left {
    /// It ran, or ended with no row as its whole product (the empty build's own join, an arm its pruning removed).
    No,
    /// An empty hash build left it out.
    ByJoin,
    /// The empty left side of its set operation did.
    BySetOp,
}

/// The members among `asked` that were left out and whose rows a pipeline still reads once every other of `kept` is filled
/// for good, pushed to `left` in program order. The arms of one append.arms run are one production, taken whole or not at
/// all. A settled union's feed before its last has no reader: it leads to the pipeline after it (the next feed, or what
/// feeds that), as any other pipeline leads to its readers. A set operation over a filled, empty left side has ended.
/// Producers come before their readers, so one pass forward finds what was left out and one back what is still read.
pub(crate) fn members(ps: &[Pipeline], protos: &[Proto], how: &dyn Fn(usize) -> Left, kept: &[u16], asked: &[u16], left: &mut Vec<u16>) {
    let n = ps.len();
    // the production of each pipeline, by its first arm (`protos::arms_of`)
    let mut of: Vec<usize> = (0..n).collect(); // alloc: Exec
    for a in protos.iter().filter(|a| a.kind == ProtoKind::Arms) {
        let run = a.pipeline as usize..(a.pipeline as usize).saturating_add(a.arg as usize).min(n);
        let fills = |q: usize| ps[q].produces() == Some(a.slot);
        if run.is_empty() || !fills(run.start) || !fills(run.end - 1) {
            continue;
        }
        for q in run.clone().filter(|&q| fills(q)) {
            of[q] = run.start;
        }
    }
    // what each pipeline reads, by production
    let mut last = [usize::MAX; 256];
    let mut reads: Vec<Vec<usize>> = Vec::with_capacity(n); // alloc: Exec
    let mut read = vec![false; n]; // alloc: Exec
    for (k, p) in ps.iter().enumerate() {
        let from = |(j, &s): (usize, &u8)| p.consumes_from.get(j).map_or(last[s as usize], |l| l.0 as usize);
        let r: Vec<usize> = p.consumes.iter().enumerate().map(from).filter(|&x| x < k).map(|x| of[x]).collect(); // alloc: Exec
        r.iter().for_each(|&x| read[x] = true);
        reads.push(r); // alloc: Exec
        if let Some(s) = p.produces() {
            last[s as usize] = k;
        }
    }
    // a hashed SubPlan's set, an InitPlan's and a pulled set are read through their protocols
    let hidden = |p: usize| protos.iter().any(|x| x.pipeline as usize == p && (matches!(x.kind, ProtoKind::Init | ProtoKind::SubHash) || pulled(x)));
    let feed: Vec<bool> = (0..n).map(|p| p + 1 < n && ps[p].produces().is_some() && !read[of[p]] && !hidden(p)).collect(); // alloc: Exec
    let mut out = vec![false; n]; // alloc: Exec
    for p in 0..n {
        // a union lacks the rows of a feed left out, whatever the feeds after it did
        out[of[p]] |= how(p) != Left::No || p > 0 && feed[p - 1] && out[of[p - 1]];
    }
    let (mut keeps, mut open) = (vec![false; n], vec![false; n]); // alloc: Exec
    kept.iter().for_each(|&m| keeps[m as usize] = true);
    asked.iter().map(|&m| of[m as usize]).filter(|&x| out[x]).for_each(|x| open[x] = true);
    let ended = |p: usize| {
        let mut sides = protos.iter().filter(|x| x.kind == ProtoKind::SetOp && x.words.n == 0 && of.get(x.peer as usize) == Some(&of[p]));
        how(p) == Left::BySetOp && sides.next().is_some_and(|x| keeps[x.pipeline as usize] && !open[of[x.pipeline as usize]])
    };
    // `wanted`: read by a pipeline not filled for good; `owes`: kept, left out and wanted
    let (mut wanted, mut owes) = (vec![false; n], vec![false; n]); // alloc: Exec
    for p in (0..n).rev() {
        let x = of[p];
        if keeps[p] {
            let next = || p + 1 < n && keeps[p + 1] && open[of[p + 1]] && !owes[p + 1];
            owes[p] = open[x] && !ended(p) && if feed[p] { !next() } else { wanted[x] || !read[x] };
            if !owes[p] {
                continue;
            }
            left.push(p as u16); // alloc: Exec
        }
        reads[p].iter().for_each(|&x| wanted[x] = true);
    }
    left.sort_unstable();
}

#[cfg(test)]
mod tests {
    use gravity_abi::breaker::{Breaker, BreakerKind};
    use gravity_program::{End, LifeId, Pipeline, Reason};

    use super::*;

    fn fills(slot: u8) -> Pipeline {
        Pipeline::serial(-1, End::Breaker(Breaker::sized(BreakerKind::Materialize, 4096).in_slot(slot)), Reason::NoDrivingSite)
    }

    fn reads(p: Pipeline, slots: &'static [u8], lives: &'static [LifeId]) -> Pipeline {
        Pipeline { consumes: slots, consumes_from: lives, ..p }
    }

    fn sink() -> Pipeline {
        Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite)
    }

    fn left(ps: &[Pipeline], protos: &[Proto], how: &dyn Fn(usize) -> Left, kept: &[u16], asked: &[u16]) -> Vec<u16> {
        let mut v = Vec::new(); // alloc: Cold
        members(ps, protos, how, kept, asked, &mut v);
        v
    }

    /// Masked as `outs` say.
    fn masked(outs: &'static [usize]) -> impl Fn(usize) -> Left {
        move |p| if outs.contains(&p) { Left::ByJoin } else { Left::No }
    }

    #[test]
    fn a_member_below_a_filled_one_is_not_asked_for() {
        // 0 <- 1 <- 2 <- the sink
        let ps = [fills(0), reads(fills(1), &[0], &[LifeId(0)]), reads(fills(2), &[1], &[LifeId(1)]), reads(sink(), &[2], &[LifeId(2)])];
        let k = [0, 1, 2];
        assert_eq!(left(&ps, &[], &masked(&[0]), &k, &k), []);
        assert_eq!(left(&ps, &[], &masked(&[0, 1]), &k, &k), []);
        assert_eq!(left(&ps, &[], &masked(&[0, 1, 2]), &k, &k), [0, 1, 2]);
        assert_eq!(left(&ps, &[], &masked(&[0, 1]), &[0, 1], &[0, 1]), [0, 1], "2 runs every time");
        assert_eq!(left(&ps, &[], &masked(&[0, 1, 2]), &k, &[]), [], "filled since");
    }

    #[test]
    fn the_arms_of_a_run_are_left_out_together() {
        // 0 and 1 fill slot 0, whose reader names 1's life alone
        let run = [Proto::new(ProtoKind::Arms, 0).slot(0).arg(2)];
        let ps = [fills(0), fills(0), reads(fills(1), &[0], &[LifeId(1)]), reads(sink(), &[1], &[LifeId(2)])];
        assert_eq!(left(&ps, &run, &masked(&[0, 1]), &[0, 1], &[0, 1]), [0, 1]);
        assert_eq!(left(&ps, &run, &masked(&[0]), &[0, 1], &[0, 1]), [0, 1], "one arm takes the other with it");
        assert_eq!(left(&ps, &run, &masked(&[0, 1]), &[0, 1, 2], &[0, 1, 2]), [], "2 is filled");
        assert_eq!(left(&ps, &run, &masked(&[0, 1, 2]), &[0, 1, 2], &[0, 1, 2]), [0, 1, 2]);
    }

    /// `n` feeds, each in a slot of its own, the last one's read by pipeline `n`, that one's by the sink.
    fn feeds(n: usize) -> Vec<Pipeline> {
        let mut ps: Vec<Pipeline> = (0..n).map(|p| fills(p as u8)).collect(); // alloc: Cold
        let leak = |v: Vec<u8>| -> &'static [u8] { v.leak() }; // alloc: Cold
        ps.push(Pipeline { consumes: leak(vec![n as u8 - 1]), ..fills(n as u8) }); // alloc: Cold
        ps.push(Pipeline { consumes: leak(vec![n as u8]), ..sink() }); // alloc: Cold
        ps
    }

    #[test]
    fn the_feeds_of_a_long_union_go_with_its_reader() {
        for n in [2usize, 75, 200] {
            let ps = feeds(n);
            let kept: Vec<u16> = (0..=n as u16).collect(); // alloc: Cold
            assert_eq!(left(&ps, &[], &|_| Left::No, &kept, &kept), [], "{n}: nothing was left out");
            // the first feed alone: the union is not whole, but its reader ran and is filled
            let first = |p: usize| if p == 0 { Left::ByJoin } else { Left::No };
            assert_eq!(left(&ps, &[], &first, &kept, &kept), [], "{n}: the first feed, below a filled reader");
            assert_eq!(left(&ps, &[], &first, &kept[..n], &kept[..n]), kept[..n], "{n}: the first feed takes the others with it");
            assert_eq!(left(&ps, &[], &|_| Left::ByJoin, &kept, &kept), kept, "{n}: every feed was, and the reader");
        }
    }

    #[test]
    fn a_feed_below_a_filled_reader_is_not_asked_for() {
        let ps = feeds(3);
        assert_eq!(left(&ps, &[], &masked(&[0, 1, 2]), &[0, 1, 2, 3], &[0, 1, 2, 3]), [], "3 is filled");
        assert_eq!(left(&ps, &[], &masked(&[0, 1, 2]), &[0, 1, 2], &[0, 1, 2]), [0, 1, 2], "3 runs every time");
    }

    #[test]
    fn the_right_side_of_a_set_operation_over_a_filled_empty_left_is_done() {
        // 0 the left side, 1 what feeds the right side 2; the emit reads both
        let side = [Proto::new(ProtoKind::SetOp, 0).peer(2).slot(0)];
        let ps = [fills(0), fills(1), reads(fills(2), &[1], &[LifeId(1)]), reads(sink(), &[0, 2], &[LifeId(0), LifeId(2)])];
        let out = |p: usize| if p == 1 || p == 2 { Left::BySetOp } else { Left::No };
        assert_eq!(left(&ps, &side, &out, &[0, 1, 2], &[0, 1, 2]), []);
        assert_eq!(left(&ps, &side, &out, &[1, 2], &[1, 2]), [1, 2], "the left side runs again and may hold a row then");
    }
}
