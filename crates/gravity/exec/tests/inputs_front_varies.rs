//! `Front::varies`: a LIMIT over an extern parameter is keyed by the parameter's value (`admit::limit_externs`), so a
//! walk of such a plan may not be noted with it (`admit::plan_note`): the next session's value is another.
use gravity_decompose::corpus;
use gravity_exec::inputs::front;
use gravity_program::Arena;
use mcx::MemoryContext;

const COUNT: &str = "{CONST :consttype 20 :consttypmod -1 :constcollid 0 :constlen 8 :constbyval true :constisnull false :location -1 :constvalue 8 [ 1 0 0 0 0 0 0 0 ]}";
const EXTERN: &str = "{PARAM :paramkind 0 :paramid 1 :paramtype 20 :paramtypmod -1 :paramcollid 0 :location -1}";

#[test]
fn a_limits_parameter_leaves_a_walk_of_its_execution_alone() {
    let mut walked = 0;
    for name in ["cte-061.1", "cte-061.2", "cte-061.3"] {
        let dir = std::env::var("CARGO_MANIFEST_DIR").expect("run under cargo test");
        let text = std::fs::read_to_string(format!("{dir}/../decompose/tests/plans/{name}.plan")).unwrap();
        let bound = format!(":limitCount {EXTERN}");
        let text = [text.clone(), text.replace(&format!(":limitCount {COUNT}"), &bound)];
        assert!(text[1].contains(&bound), "{name}: a constant count to replace");
        let varies = text.map(|t| {
            let (ctx, arena) = (MemoryContext::new("front varies"), Arena::new(1 << 22));
            let fx = corpus::load(ctx.mcx(), &t).unwrap();
            front::walk(arena.handle(), fx.stmt, None).map(|f| f.varies)
        });
        if let [Some(constant), Some(parameter)] = varies {
            assert!(!constant && parameter, "{name}");
            walked += 1;
        }
    }
    assert!(walked > 0, "no fixture was keyed");
}
