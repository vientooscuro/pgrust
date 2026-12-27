//! A RIGHT join whose build spills, its unmatched rows and its matched ones joined to two more tables: the pair pass copies
//! the regions those joins read too. Fixture tests/hashjoin/drain-chain-spill.plan, its statement in it.
use gravity_lowerv4_it as common;

use gravity_program::ClaimKind;

/// Fixture `name`'s pair passes, by the slot of the build whose partitions each reads, and the slot of the build that scans
/// the relation named `rel`.
fn passes(name: &str, rel: &str) -> (Vec<u8>, u8) {
    let p = common::manifest_dir().join("tests/hashjoin").join(name);
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let oid: u32 = text.lines().find_map(|l| l.strip_prefix("-- rel ")?.split_once(' ').filter(|(_, r)| r.starts_with(rel))?.0.parse().ok()).expect("the relation's line");
    let l = common::lower_fixture(&text).expect("the fixture decomposes").unwrap_or_else(|e| panic!("refused: {e:?}"));
    let pairs: Vec<u8> = l.descs.pipelines.iter().filter_map(|p| if let ClaimKind::SpillPartitions { slot } = p.claims { Some(slot) } else { None }).collect();
    let scans = |p: &&gravity_program::Pipeline| usize::try_from(p.driving_site).is_ok_and(|s| l.descs.sites[s].relation == oid);
    let build = l.descs.pipelines.iter().filter(scans).find_map(|p| p.breaker()).expect("the relation's build").slot;
    // each partition's copy of the regions a pair pass consumes holds all of them, a drain's later joins' too
    let regions: Vec<usize> = l.descs.pipelines.iter().filter(|p| matches!(p.claims, ClaimKind::SpillPartitions { .. })).map(|p| p.consumes.len()).collect();
    assert_eq!(copied(&common::pin_ir(&l)), regions, "the regions a partition copies");
    (pairs, build)
}

/// The last argument of each `m7_pair_open` call of `ir`, a constant right before it.
fn copied(ir: &str) -> Vec<usize> {
    let call = |(at, _): (usize, &str)| {
        let v = ir[at..].split(')').next().and_then(|c| c.split(' ').next_back()).expect("its arguments");
        let def = format!("({v} (const i64 ");
        ir[..at].rfind(&def).and_then(|d| ir[d + def.len()..].split(')').next()?.parse().ok()).expect("a constant")
    };
    ir.match_indices("(call_host m7_pair_open ").map(call).collect()
}

fn spills(name: &str, rel: &str) {
    let (pairs, build) = passes(name, rel);
    assert_eq!(pairs, [build], "one pair pass, over the largest build's partitions");
}

#[test]
fn a_build_whose_unmatched_rows_are_joined_again_spills() {
    spills("drain-chain-spill.plan", "rj_r ");
}
