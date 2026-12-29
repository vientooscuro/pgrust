//! What a call may show of the order a statement's writes run in, or move for another part of the statement: the vocabulary
//! of lowerv4's pg_order.rs. A builtin's is told here; a user function's is proven of its body (hosts order_sight.rs).
use types_core::quiet::{call_local_state, dispatch, insert_moves, moves_in_transaction, runs_own_query, CURRENT_SETTING, NEXTVAL};

use super::Volatility;

/// From nothing to everything.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Sight {
    /// Its arguments, the transaction's clock, a fresh uuid.
    #[default]
    Blind,
    /// The session's state by a STABLE builtin (a time zone, a date style, the catalog).
    Stable,
    /// A setting, or the current role.
    Setting,
    /// Any table, a sequence, a seeded draw, a transaction id; or it may change one.
    Open,
}

/// Transaction clocks: one value in a statement.
const CLOCK: [u32; 3] = [1299, 2647, 2648];
/// VOLATILE builtins no later call answers another way for: clock_timestamp, timeofday, gen_random_uuid, uuidv4, uuidv7.
const FRESH: [u32; 6] = [274, 2649, 3432, 6428, 6429, 6430];
/// Builtins that run a type's input function, a domain's CHECK in it, by the type's name or OID: domain_in, domain_recv,
/// pg_input_is_valid, pg_input_error_info.
const BY_TYPE: [u32; 4] = [2597, 2598, 6210, 6211];

/// The sight of builtin `oid` itself: one that dispatches to its arguments' types (`quiet::dispatch`) sees what their
/// functions see too (rerun.rs `sees_value`).
pub fn builtin(oid: u32, v: Volatility) -> Sight {
    if CLOCK.contains(&oid) || FRESH.contains(&oid) {
        return Sight::Blind;
    }
    if oid == NEXTVAL || BY_TYPE.contains(&oid) || runs_own_query(oid) || call_local_state(oid) || insert_moves(oid) || moves_in_transaction(oid) || matches!(dispatch(oid), Some(types_core::quiet::Reach::Named)) {
        return Sight::Open;
    }
    match v {
        _ if CURRENT_SETTING.contains(&oid) => Sight::Setting,
        Volatility::Volatile => Sight::Open,
        Volatility::Stable => Sight::Stable,
        Volatility::Immutable => Sight::Blind,
    }
}

/// The sight of an SQLValueFunction: a date or time by the time zone, else the role, the catalog or the schema.
pub fn value_function(op: u32) -> Sight {
    if op <= 8 { Sight::Stable } else { Sight::Setting }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_builtin_is_blind_only_without_state() {
        let v = Volatility::Volatile;
        assert_eq!(builtin(1299, Volatility::Stable), Sight::Blind, "now");
        assert_eq!(builtin(2649, v), Sight::Blind, "clock_timestamp");
        assert_eq!(builtin(870, Volatility::Immutable), Sight::Blind, "lower");
        assert_eq!(builtin(1770, Volatility::Stable), Sight::Stable, "to_char");
        assert_eq!(builtin(2077, Volatility::Stable), Sight::Setting, "current_setting");
        for (o, name) in [(2078, "set_config"), (1598, "random"), (1574, "nextval"), (1575, "currval"), (2880, "pg_advisory_lock"), (2943, "txid_current")] {
            assert_eq!(builtin(o, v), Sight::Open, "{name}");
        }
        assert_eq!(builtin(3348, Volatility::Stable), Sight::Open, "pg_current_xact_id_if_assigned");
    }
}
