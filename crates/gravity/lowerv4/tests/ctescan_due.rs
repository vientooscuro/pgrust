//! Which readers of a CTE carry `CTE_PULL_DUE` (ops/ctescan/lower.rs `takes_all`): a pull by any other takes one row under
//! SERIALIZABLE. The specs cannot tell: a CTE read whole conflicts with every writer whatever its windows.
use gravity_lowerv4_it as common;

fn due(text: &str) -> bool {
    let Some(Ok(l)) = common::lower_fixture(text) else { panic!("not served") };
    let ir = common::pin_ir(&l);
    assert!(ir.contains("m8_cte_pull"), "the CTE is filled ahead, not pulled");
    ir.contains(&format!("const i64 {}", gravity_kernels::ops::shared::object::entries::CTE_PULL_DUE))
}

#[test]
fn only_a_reader_that_takes_every_row_asks_for_windows() {
    common::RigCatalog::install_seams();
    assert!(due(include_str!("fixtures/ctedue/whole.plan")), "count(*)");
    assert!(!due(include_str!("fixtures/ctedue/limit.plan")), "LIMIT");
    assert!(!due(include_str!("fixtures/ctedue/exists.plan")), "EXISTS");
    assert!(!due(include_str!("fixtures/ctedue/raises.plan")), "sum(1 / (x + 1)) may raise before the CTE's end");
}
