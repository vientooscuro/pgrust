use std::ptr::NonNull;
use std::rc::Rc;

use datum::Datum;
use mcx::{Mcx, PgVec};
use types_error::PgResult;
use types_portal::TuplestoreHandle;
use types_slot::SlotData;
use types_tuple::TupleDescData;

/// DR_sqlfunction marshal shape; clean_map holds 1-based source resnos, 0 = dropped-column NULL.
pub struct SqlFunctionDestState<'mcx> {
    pub tstore: TuplestoreHandle,
    pub clean_desc: Rc<TupleDescData<'mcx>>,
    pub clean_map: &'mcx [i16],
    pub row_slot: Option<(NonNull<SlotData<'mcx>>, Mcx<'mcx>)>,
    pub values: PgVec<'mcx, Datum>,
    pub isnull: PgVec<'mcx, bool>,
}

seam_core::seam!(
    pub fn sqlfunction_receive<'mcx>(
        state: &mut SqlFunctionDestState<'mcx>,
        slot: &mut SlotData<'mcx>,
    ) -> PgResult<bool>
);

seam_core::seam!(
    /// The statement replay: the SQL-language bodies `pstmt` calls, planned without arguments, and with them where the
    /// plan already holds each (constants, or `params`' values), and admitted by Gravity, nested calls of those too.
    /// PL/pgSQL bodies are planned without arguments.
    /// Nothing is executed, and a body that fails costs only its own warm. The statements admitted.
    pub fn warm_calls<'s>(pstmt: &'s types_nodes::plannodes::PlannedStmt<'s>, params: types_portal::ParamListHandle) -> PgResult<u32>
);

seam_core::seam!(
    /// The statement replay: the statements and the expressions (true) of a PL/pgSQL function prepared in order, each
    /// handed to `admit` by its `CachedPlanSourceHandle`, which plans it without arguments and says whether the other
    /// backends may have it.
    pub fn warm_plpgsql(
        fn_oid: types_core::Oid,
        collation: types_core::Oid,
        admit: &mut dyn FnMut(u64, bool) -> PgResult<bool>,
    ) -> PgResult<()>
);
