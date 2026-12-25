//! `plan_settings_fingerprint`'s memo against a fresh walk through SET, RESET, RESET ALL, SET LOCAL with commit and
//! rollback, a savepoint's rollback, a function's SET clause and a transaction option's SET. One test in its own binary:
//! the walk reads process-wide backings, which other tests of the crate move concurrently.

use guc::{AtEOXact_GUC, AtStart_GUC, GucAction, NewGUCNestLevel, GUC_ACTION_LOCAL, GUC_ACTION_SAVE, GUC_ACTION_SET};
use guc::store::{plan_settings_fingerprint, plan_settings_fingerprint_uncached, plan_settings_generation};
use types_guc::{PGC_S_SESSION, PGC_USERSET};

fn setup() {
    guc_tables::init_seams();
    elog::init_seams();
    guc::init_seams();
    xact_seams::is_in_parallel_mode::set(|| false);
    scalar_seams::parse_bool::set(|value| match value {
        "true" | "on" | "yes" | "1" => Some(true),
        "false" | "off" | "no" | "0" => Some(false),
        _ => None,
    });
    aclchk_seams::pg_parameter_aclcheck_set::set(|_, _| Ok(true));
    mbutils_seams::get_database_encoding::set(|| 6);
    timestamp_seams::get_current_timestamp::set(|| 0);
    guc::store::initialize_guc_options().unwrap();
}

fn set(name: &str, value: Option<&str>, action: GucAction) {
    let rc = guc::set_config_option_ext(
        name,
        value,
        PGC_USERSET,
        PGC_S_SESSION,
        types_core::BOOTSTRAP_SUPERUSERID,
        action,
        true,
        types_error::ErrorLevel(0),
        false,
    )
    .unwrap();
    assert_eq!(rc, 1, "{name}");
}

fn fingerprint() -> u64 {
    let fp = plan_settings_fingerprint();
    assert_eq!(Some(fp), plan_settings_fingerprint_uncached());
    fp
}

#[test]
fn plan_settings_memo_equals_a_fresh_walk() {
    setup();
    let base = fingerprint();

    // SET, RESET, RESET ALL
    set("work_mem", Some("8192"), GUC_ACTION_SET);
    assert_ne!(fingerprint(), base);
    set("work_mem", None, GUC_ACTION_SET);
    assert_eq!(fingerprint(), base, "RESET");
    set("enable_seqscan", Some("off"), GUC_ACTION_SET);
    assert_ne!(fingerprint(), base);
    guc::store::reset_all_options();
    assert_eq!(fingerprint(), base, "RESET ALL");

    // SET LOCAL ends with its transaction either way
    for commit in [true, false] {
        AtStart_GUC();
        set("work_mem", Some("8192"), GUC_ACTION_LOCAL);
        assert_ne!(fingerprint(), base);
        AtEOXact_GUC(commit, 1);
        assert_eq!(fingerprint(), base, "SET LOCAL, commit {commit}");
    }
    // a SET in a transaction that rolls back is undone, in one that commits it stays
    for commit in [false, true] {
        AtStart_GUC();
        set("work_mem", Some("16384"), GUC_ACTION_SET);
        let inside = fingerprint();
        AtEOXact_GUC(commit, 1);
        assert_eq!(fingerprint(), if commit { inside } else { base }, "SET, commit {commit}");
    }
    guc::store::reset_all_options();
    assert_eq!(fingerprint(), base);

    // ROLLBACK TO SAVEPOINT, then a function's SET clause
    AtStart_GUC();
    let sub = NewGUCNestLevel();
    set("work_mem", Some("8192"), GUC_ACTION_SET);
    assert_ne!(fingerprint(), base);
    AtEOXact_GUC(false, sub);
    assert_eq!(fingerprint(), base, "ROLLBACK TO SAVEPOINT");
    let func = NewGUCNestLevel();
    set("work_mem", Some("8192"), GUC_ACTION_SAVE);
    assert_ne!(fingerprint(), base);
    AtEOXact_GUC(true, func);
    assert_eq!(fingerprint(), base, "function SET clause");
    AtEOXact_GUC(true, 1);
    assert_eq!(fingerprint(), base);

    // BEGIN ISOLATION LEVEL / READ ONLY and its transaction's end leave the memo be
    let gen = plan_settings_generation();
    AtStart_GUC();
    set("transaction_isolation", Some("serializable"), GUC_ACTION_SET);
    set("transaction_read_only", Some("on"), GUC_ACTION_SET);
    assert_eq!(fingerprint(), base);
    AtEOXact_GUC(true, 1);
    assert_eq!(fingerprint(), base);
    assert_eq!(plan_settings_generation(), gen, "no plan setting moved");

    // an Ozma transaction's SET LOCALs: a setting set to the value it has and the timeouts move no plan setting, at the
    // SET or at the pop; a value that changes moves it both times
    let gen = plan_settings_generation();
    AtStart_GUC();
    set("bytea_output", Some("hex"), GUC_ACTION_LOCAL);
    set("enable_seqscan", Some("on"), GUC_ACTION_LOCAL);
    set("statement_timeout", Some("30000"), GUC_ACTION_LOCAL);
    set("lock_timeout", Some("1000"), GUC_ACTION_LOCAL);
    assert_eq!(fingerprint(), base);
    assert_eq!(plan_settings_generation(), gen, "SET LOCALs that change no plan setting");
    AtEOXact_GUC(true, 1);
    assert_eq!((fingerprint(), plan_settings_generation()), (base, gen), "their pop");
    for commit in [true, false] {
        let gen = plan_settings_generation();
        AtStart_GUC();
        set("bytea_output", Some("escape"), GUC_ACTION_LOCAL);
        let moved = plan_settings_generation();
        assert!(moved != gen && fingerprint() != base, "SET LOCAL to another value, commit {commit}");
        AtEOXact_GUC(commit, 1);
        assert!(plan_settings_generation() != moved && fingerprint() == base, "the pop restores it, commit {commit}");
    }
    // every change of a string moves it, decided by the strings themselves, never a hash of them
    for (from, to) in [("a", "b"), ("ab", "ba"), ("x", "x ")] {
        set("wfp.memo", Some(from), GUC_ACTION_SET);
        let gen = plan_settings_generation();
        set("wfp.memo", Some(from), GUC_ACTION_SET);
        assert_eq!(plan_settings_generation(), gen, "{from:?} again");
        set("wfp.memo", Some(to), GUC_ACTION_SET);
        assert_ne!(plan_settings_generation(), gen, "{from:?} -> {to:?}");
    }
    guc::store::reset_all_options();
    assert_eq!(fingerprint(), base);

    // a pooler's reset between two requests (SET SESSION AUTHORIZATION DEFAULT; RESET ALL) moves nothing that stands
    let reset = || {
        AtStart_GUC();
        set("session_authorization", None, GUC_ACTION_SET);
        guc::store::reset_all_options();
        AtEOXact_GUC(true, 1);
    };
    reset();
    let gen = plan_settings_generation();
    reset();
    assert_eq!((fingerprint(), plan_settings_generation()), (base, gen), "nothing to reset");
    // (the boot value set by the session is reset, and is the same)
    set("enable_seqscan", Some("on"), GUC_ACTION_SET);
    set("statement_timeout", Some("30000"), GUC_ACTION_SET);
    reset();
    assert_eq!(plan_settings_generation(), gen, "no plan setting had another value");
    set("work_mem", Some("8192"), GUC_ACTION_SET);
    let gen = plan_settings_generation();
    reset();
    assert_ne!(plan_settings_generation(), gen, "RESET ALL of a changed setting");
    assert_eq!(fingerprint(), base);
    // a rolled back RESET ALL brings the session's value back, and moves again
    set("work_mem", Some("8192"), GUC_ACTION_SET);
    let changed = fingerprint();
    AtStart_GUC();
    guc::store::reset_all_options();
    assert_eq!(fingerprint(), base);
    AtEOXact_GUC(false, 1);
    assert_eq!(fingerprint(), changed);
    reset();
    // another identity moves it, at the SET, at its rollback and at the way back
    for name in ["session_authorization", "role"] {
        let gen = plan_settings_generation();
        AtStart_GUC();
        set(name, Some("alice"), GUC_ACTION_SET);
        let inside = plan_settings_generation();
        assert!(inside != gen && fingerprint() != base, "{name}");
        set(name, Some("alice"), GUC_ACTION_SET);
        assert_eq!(plan_settings_generation(), inside, "{name} again");
        AtEOXact_GUC(false, 1);
        assert!(plan_settings_generation() != inside && fingerprint() == base, "{name} rolled back");
        set(name, Some("alice"), GUC_ACTION_SET);
        let inside = plan_settings_generation();
        set(name, None, GUC_ACTION_SET);
        assert!(plan_settings_generation() != inside && fingerprint() == base, "{name} DEFAULT");
    }
    // the first takes the second along
    set("role", Some("bob"), GUC_ACTION_SET);
    let gen = plan_settings_generation();
    set("session_authorization", None, GUC_ACTION_SET);
    assert!(plan_settings_generation() != gen && fingerprint() == base, "SET SESSION AUTHORIZATION DEFAULT resets role");

    // stacked beside a plan setting, the pop moves it
    AtStart_GUC();
    set("transaction_read_only", Some("on"), GUC_ACTION_SET);
    set("work_mem", Some("8192"), GUC_ACTION_LOCAL);
    assert_ne!(fingerprint(), base);
    AtEOXact_GUC(false, 1);
    assert_eq!(fingerprint(), base);

    // the knob memos key on the generation: a transaction's options keep a reading, its placeholder's SET and a new
    // registry do not
    use guc_seams::{Knob, KnobRead};
    set("pgrust.gravity_unnest_reach", Some("wide"), GUC_ACTION_SET);
    assert_eq!(guc::knob::knob_read(Knob::GravityUnnestReach), KnobRead::Word(2));
    let gen = plan_settings_generation();
    AtStart_GUC();
    set("transaction_isolation", Some("serializable"), GUC_ACTION_SET);
    assert_eq!(guc::knob::knob_read(Knob::GravityUnnestReach), KnobRead::Word(2));
    AtEOXact_GUC(true, 1);
    assert_eq!(plan_settings_generation(), gen);
    set("pgrust.gravity_unnest_reach", Some("base"), GUC_ACTION_SET);
    assert_ne!(plan_settings_generation(), gen, "placeholder SET");
    assert_eq!(guc::knob::knob_read(Knob::GravityUnnestReach), KnobRead::Word(0));

    // a module's load: its settings at their defaults and its prefix reserved move nothing; one that takes a value the
    // session had set does
    let define = |name: &'static str| guc::DefineCustomStringVariable(name, None, None, Some("d"), PGC_USERSET, 0).unwrap();
    let (gen, fp) = (plan_settings_generation(), fingerprint());
    define("modone.a");
    guc::MarkGUCPrefixReserved("modone");
    assert_eq!((plan_settings_generation(), fingerprint()), (gen, fp), "defined at its default");
    set("modtwo.a", Some("x"), GUC_ACTION_SET);
    let gen = plan_settings_generation();
    define("modtwo.a");
    assert_ne!(plan_settings_generation(), gen, "defined over a placeholder");
    fingerprint();

    let gen = plan_settings_generation();
    guc::store::initialize_guc_options().unwrap();
    assert_ne!(plan_settings_generation(), gen, "new registry");
    assert_eq!(guc::knob::knob_read(Knob::GravityUnnestReach), KnobRead::Unset);
}
