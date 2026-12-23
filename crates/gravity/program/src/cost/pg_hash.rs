//! PostgreSQL's hash join table as nodeHash.c sizes and fills it: its buckets and batches (`hash_sizes`: EXPLAIN ANALYZE's
//! Hash line), and the order ExecScanHashTableForUnmatched hands a fill-inner join's unmatched rows on in (`Unmatched`),
//! which picks the row an `INSERT .. ON CONFLICT` stores of two that share a key.

/// `hash_sizes`' answer: the buckets and batches at the build's end and as first planned, and its peak bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HashSizes {
    pub buckets: u64,
    pub first_buckets: u64,
    pub batches: u64,
    pub first_batches: u64,
    pub space: u64,
}

const fn maxalign(n: u64) -> u64 {
    (n + 7) & !7
}

/// PostgreSQL's hash table sizes for a build of `n` rows (the run's count) planned at `est` rows of `width` bytes under
/// `mem` bytes of hash_mem (nodeHash.c ExecChooseHashTableSize, non-parallel: the planned buckets and batches, then
/// PostgreSQL 18's balance of batch files against table memory), then its build's growth as ExecHashTableInsert takes
/// it: in one batch the optimal buckets double while the rows outnumber them; the batches double while the batch in
/// memory and its bucket array outgrow the space allowed (ExecHashIncreaseNumBatches, which doubles the space instead
/// while the batch files' buffers would cost more; rows spread evenly over the batches); one batch's buckets end at the
/// optimal count (ExecHashIncreaseNumBuckets). The sizing plans a row at `width` (MAXALIGNed, its header's); the build
/// charges each row `charge` bytes (HJTUPLE_OVERHEAD and the row's own t_len).
pub fn hash_sizes(n: u64, est: f64, width: i32, skew: bool, mem: f64, charge: u64) -> HashSizes {
    const PTR: u64 = 8; // sizeof(HashJoinTuple)
    const BLCKSZ: u64 = 8192;
    const MAX_ALLOC: u64 = 0x3fff_ffff;
    let tup = 16 + 16 + maxalign(width.max(0) as u64); // HJTUPLE_OVERHEAD + SizeofMinimalTupleHeader + the data
    let mut table = mem.min((usize::MAX / 2) as f64) as u64;
    let mut allowed = table;
    if skew {
        let per_mcv = tup + 8 * PTR + 4 + 16; // + SKEW_BUCKET_OVERHEAD
        let mcvs = ((table / per_mcv) * 2 / 100).min(i32::MAX as u64); // SKEW_HASH_MEM_PERCENT
        table -= mcvs * per_mcv;
    }
    let est = if est <= 0.0 { 1000.0 } else { est };
    let prev2 = |x: u64| if x == 0 { 1 } else { 1u64 << (63 - x.leading_zeros()) };
    let max_pointers = prev2((table / PTR).min(MAX_ALLOC / PTR)).min(i32::MAX as u64 / 2 + 1);
    let mut buckets = ((est.ceil().min(max_pointers as f64)) as u64).max(1024).next_power_of_two();
    let inner = est * tup as f64;
    let mut batch = 1u64;
    if inner + (PTR * buckets) as f64 > table as f64 {
        let bucket = tup + PTR;
        let sb = if table <= bucket { 1 } else { (table / bucket).next_power_of_two() };
        buckets = sb.min(max_pointers).next_power_of_two();
        let dbatch = (inner / table.saturating_sub(PTR * buckets).max(1) as f64).ceil().min(max_pointers as f64);
        batch = (dbatch as u64).max(2).next_power_of_two();
    }
    while batch > 1 && buckets <= MAX_ALLOC / PTR / 2 && allowed <= u64::MAX / 2 && batch >= allowed / BLCKSZ {
        buckets *= 2;
        allowed *= 2;
        batch /= 2;
    }
    let (first_buckets, first_batch) = (buckets, batch);
    // the build, one batch in memory at a time
    if batch == 1 {
        // the optimal buckets double as row `k` passes them; the first `k` whose rows and buckets overflow ends the
        // single batch (hash_mem is at least 64kB, past the two batch files' buffers, so the batches double)
        let can_double = |o: u64| o <= i32::MAX as u64 / 2 && o * 2 <= MAX_ALLOC / PTR;
        let (mut o, mut lo) = (buckets, 1u64);
        let overflow = loop {
            let hi = if can_double(o) { o.min(n) } else { n };
            let t = if PTR * o >= allowed { lo } else { (allowed - PTR * o) / charge + 1 };
            if t.max(lo) <= hi {
                break true;
            }
            if hi >= n {
                break false;
            }
            lo = o + 1;
            o *= 2;
        };
        buckets = o;
        if overflow {
            batch = 2;
        }
    }
    while batch > 1 && batch < (1 << 29) {
        let here = n.div_ceil(batch);
        if here * charge + PTR * buckets <= allowed {
            break;
        }
        if allowed <= batch * 2 * BLCKSZ {
            allowed *= 2;
        } else {
            batch *= 2;
        }
    }
    let here = n.div_ceil(batch);
    HashSizes { buckets, first_buckets, batches: batch, first_batches: first_batch, space: here * charge + PTR * buckets }
}

/// HASH_CHUNK_SIZE: the tuple bytes of one of the table's dense chunks; a tuple past a quarter of it takes its own.
const CHUNK: u64 = 32 << 10;

/// The place of an unmatched build row in ExecScanHashTableForUnmatched's walk: batch by batch, bucket by bucket, each
/// bucket's chain from its head. ExecHashTableInsert pushes a row at the head, so a chain runs from the last row inserted
/// to the first; ExecHashIncreaseNumBuckets pushes them all again, the newest chunk's rows first and each chunk's in
/// order, so a grown table's chain runs from the oldest chunk's last row on.
///
/// The rows of one join key share a bucket, so their order does not read the sizes: it is PostgreSQL's unless the table
/// grew over rows of unequal length, whose chunks `charge` places only on average, or grew batches during the build. The
/// order across keys also reads the skew table's rows (scanned after the buckets), which this leaves in their buckets.
#[derive(Clone, Copy, Debug)]
pub struct Unmatched {
    buckets: u64,
    batches: u64,
    /// Rows per chunk of a table whose buckets grew; 0: none grew.
    chunk: u64,
}

impl Unmatched {
    pub fn new(s: &HashSizes, charge: u64) -> Unmatched {
        let grown = s.batches == 1 && s.buckets > s.first_buckets;
        let tup = maxalign(charge.max(1));
        let rows = if tup > CHUNK / 4 { 1 } else { CHUNK / tup };
        Unmatched { buckets: s.buckets, batches: s.batches, chunk: if grown { rows } else { 0 } }
    }

    /// The batch hash value `hash` joins in: every row of it, matched or not, comes before the next batch's.
    pub fn batch(&self, hash: u32) -> u32 {
        (hash.rotate_right(self.buckets.trailing_zeros()) as u64 & (self.batches - 1)) as u32
    }

    /// The sort key of the `i`th row inserted, of hash value `hash` (ExecHashGetBucketAndBatch).
    pub fn at(&self, hash: u32, i: u64) -> (u32, u32, u64, u64) {
        (self.batch(hash), (hash as u64 & (self.buckets - 1)) as u32, i.checked_div(self.chunk).unwrap_or(0), !i)
    }
}

/// A Hash's estimate as a program keeps it: rounded up to its top five bits, so near estimates share a program. The first
/// bucket count (the next power of two, 1024 at least) is the estimate's own.
pub fn kept_estimate(rows: u64) -> u64 {
    let rows = if rows == 0 { 1000 } else { rows.max(64) };
    let step = 1u64 << (59u32.saturating_sub(rows.leading_zeros()));
    rows.checked_next_multiple_of(step).unwrap_or(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(s: &HashSizes, charge: u64, hashes: &[u32]) -> Vec<usize> {
        let u = Unmatched::new(s, charge);
        let mut v: Vec<usize> = (0..hashes.len()).collect();
        v.sort_by_key(|&i| u.at(hashes[i], i as u64));
        v
    }

    fn sizes(buckets: u64, first_buckets: u64, batches: u64) -> HashSizes {
        HashSizes { buckets, first_buckets, batches, first_batches: batches, space: 0 }
    }

    /// A chain from its last row to its first, the buckets in order; a grown table's from its oldest chunk on.
    #[test]
    fn unmatched_rows_come_in_the_tables_order() {
        assert_eq!(order(&sizes(4, 4, 1), 48, &[5, 1, 0, 5, 7]), [2, 3, 1, 0, 4]);
        assert_eq!(order(&sizes(8, 4, 1), CHUNK / 4, &[1; 6]), [3, 2, 1, 0, 5, 4], "four rows a chunk");
        assert_eq!(order(&sizes(8, 4, 1), CHUNK, &[1; 3]), [0, 1, 2], "each row its own chunk");
        assert_eq!(order(&sizes(4, 4, 2), 48, &[4, 0, 5, 1]), [1, 3, 0, 2], "the batch is the bits past the bucket's");
    }

    #[test]
    fn a_kept_estimate_keeps_the_first_bucket_count() {
        for rows in [0, 1, 63, 1000, 1024, 1025, 3004, 4096, 4097, 1 << 20, (1 << 20) + 1, (1 << 40) - 1] {
            let (k, r) = (kept_estimate(rows), if rows == 0 { 1000 } else { rows });
            assert!(k >= r && k <= (r + r / 16).max(64), "{rows}: {k}");
            assert_eq!(k.max(1024).next_power_of_two(), r.max(1024).next_power_of_two(), "{rows}");
        }
        assert_eq!(kept_estimate(3004), kept_estimate(3000));
    }
}
