//! The statement replay's PL/pgSQL bodies (`sql_functions_seams::warm_plpgsql`): the function's statements and
//! expressions are prepared in order, as its first call in a session would (`ensure_plan`), and offered to the other
//! backends. Nothing runs: a record takes the row its query would give it, as NULLs, since the expressions after it are
//! analyzed for that row; where only a run can tell what a variable becomes, what follows is prepared for the wrong one
//! and serves nobody (`share_scope` names every variable's type).

use super::*;

/// Plans the source (its handle) without arguments and has the plan admitted, unless it is an expression's (true),
/// which no executor starts. Whether the plan may be offered.
type Admit<'x> = &'x mut dyn FnMut(u64, bool) -> PgResult<bool>;

pub(crate) fn warm_function(func: &PlFunction, admit: Admit<'_>) -> PgResult<()> {
    let mut estate = Estate::new(func, func.fn_readonly, true)?;
    estate.warm_block(&func.action, admit)
}

// A statement inside that writes or locks rows: parse analysis takes its tables' locks as a writer.
struct Writes;

impl<'a> nodes_core::NodeWalker<'a> for Writes {
    fn visit(&mut self, node: types_nodes::Node<'a>) -> PgResult<bool> {
        use types_nodes::NodeTag::*;
        match node.node_tag() {
            T_InsertStmt | T_UpdateStmt | T_DeleteStmt | T_MergeStmt | T_LockingClause => Ok(true),
            _ => nodes_core::raw_expression_tree_walker(node, self),
        }
    }
}

// The expression is a query that reads only: no other is ever shared. False also for one the walk does not know all of.
pub(super) fn reads(expr: &PlExpr) -> PgResult<bool> {
    use types_nodes::NodeTag::*;
    let scratch = ::mcx::MemoryContext::new("plpgsql warm");
    let raw = parser_seams::raw_parser::call(scratch.mcx(), &expr.query, expr.parse_mode)?;
    Ok(raw.iter().all(|r| {
        r.stmt.is_some_and(|stmt| {
            matches!(stmt.node_tag(), T_SelectStmt | T_PLAssignStmt)
                && matches!(nodes_core::NodeWalker::visit(&mut Writes, stmt), Ok(false))
        })
    }))
}

impl<'a> Estate<'a> {
    fn warm_expr(
        &mut self,
        expr: &PlExpr,
        cursor_options: i32,
        admit: Admit<'_>,
    ) -> PgResult<Option<plancache::CachedPlanSourceHandle>> {
        check_for_interrupts()?;
        if !reads(expr)? {
            return Ok(None);
        }
        self.ensure_plan(expr, cursor_options)?;
        let (plan, simple, open) = EXPR_PLANS.with(|t| {
            let t = t.borrow();
            let e = t.get(&expr.expr_id).expect("plan ensured");
            (e.plan, !matches!(e.simple, SimpleState::NotSimple), e.share.is_some())
        });
        let Some((psrc, _)) = spi::SPI_plan_single_source(plan) else { return Ok(None) };
        if open && admit(psrc.0, simple)? {
            offer_plan(expr.expr_id);
        }
        Ok(Some(psrc))
    }

    fn warm_exprs(&mut self, exprs: impl IntoIterator<Item = &'a PlExpr>, admit: Admit<'_>) -> PgResult<()> {
        for e in exprs {
            self.warm_expr(e, CURSOR_OPT_PARALLEL_OK, admit)?;
        }
        Ok(())
    }

    fn warm_block(&mut self, block: &'a PlBlock, admit: Admit<'_>) -> PgResult<()> {
        stack_depth_core::check_stack_depth()?;
        let func = self.func;
        for &dno in &block.initvarnos {
            let default = match &func.datums[dno as usize] {
                PlDatum::Var(v) => &v.default_val,
                PlDatum::Rec(r) => {
                    self.assign_record_var(dno, None);
                    &r.default_val
                }
                _ => continue,
            };
            if let Some(e) = default {
                self.warm_expr(e, 0, admit)?;
            }
        }
        self.warm_stmts(&block.body, admit)?;
        for h in block.exceptions.iter().flat_map(|x| &x.exc_list) {
            self.warm_stmts(&h.action, admit)?;
        }
        Ok(())
    }

    fn warm_stmts(&mut self, stmts: &'a [PlStmt], admit: Admit<'_>) -> PgResult<()> {
        for s in stmts {
            match s {
                PlStmt::Block(b) => self.warm_block(b, admit)?,
                PlStmt::Assign { expr, .. } => {
                    self.warm_expr(expr, 0, admit)?;
                }
                PlStmt::If { cond, then_body, elsifs, else_body, .. } => {
                    self.warm_exprs([cond], admit)?;
                    self.warm_stmts(then_body, admit)?;
                    for (c, body) in elsifs {
                        self.warm_exprs([c], admit)?;
                        self.warm_stmts(body, admit)?;
                    }
                    self.warm_stmts(else_body.as_deref().unwrap_or_default(), admit)?;
                }
                PlStmt::Loop { body, .. } => self.warm_stmts(body, admit)?,
                PlStmt::While { cond, body, .. } => {
                    self.warm_exprs([cond], admit)?;
                    self.warm_stmts(body, admit)?;
                }
                PlStmt::ForI { lower, upper, step, body, .. } => {
                    self.warm_exprs([lower, upper].into_iter().chain(step), admit)?;
                    self.warm_stmts(body, admit)?;
                }
                PlStmt::ForS { var, query, body, .. } => {
                    let psrc = self.warm_expr(query, CURSOR_OPT_NO_SCROLL, admit)?;
                    self.warm_row(*var, psrc)?;
                    self.warm_stmts(body, admit)?;
                }
                PlStmt::ForC { var, curvar, argquery, body, .. } => {
                    self.warm_exprs(argquery, admit)?;
                    let psrc = self.warm_bound_cursor(*curvar, admit)?;
                    self.warm_row(*var, psrc)?;
                    self.warm_stmts(body, admit)?;
                }
                PlStmt::DynForS { query, params, body, .. } => {
                    self.warm_exprs([query].into_iter().chain(params), admit)?;
                    self.warm_stmts(body, admit)?;
                }
                PlStmt::Case { t_expr, t_varno, whens, else_stmts, .. } => {
                    if let Some(e) = t_expr {
                        let psrc = self.warm_expr(e, CURSOR_OPT_PARALLEL_OK, admit)?;
                        let desc = psrc.and_then(plancache::CachedPlanResultDesc);
                        if let Some(a) = desc.as_ref().and_then(|d| d.attrs.first()) {
                            let coll = self.func.fn_input_collation;
                            let ty = crate::comp::CompState::build_datatype(a.atttypid, a.atttypmod, coll, None)?;
                            self.retype_var(*t_varno, ty);
                        }
                    }
                    for (c, body) in whens {
                        self.warm_exprs([c], admit)?;
                        self.warm_stmts(body, admit)?;
                    }
                    self.warm_stmts(else_stmts, admit)?;
                }
                PlStmt::ForEachA { expr, body, .. } => {
                    self.warm_exprs([expr], admit)?;
                    self.warm_stmts(body, admit)?;
                }
                PlStmt::ExecSql { sqlstmt, into, target, .. } => {
                    let psrc = self.warm_expr(sqlstmt, CURSOR_OPT_PARALLEL_OK, admit)?;
                    if *into {
                        self.warm_row(*target, psrc)?;
                    }
                }
                PlStmt::Perform { expr, .. } => self.warm_exprs([expr], admit)?,
                PlStmt::ExitContinue { cond, .. } => self.warm_exprs(cond, admit)?,
                PlStmt::Return { expr, .. } | PlStmt::ReturnNext { expr, .. } => self.warm_exprs(expr, admit)?,
                PlStmt::ReturnQuery { query, dynquery, params, .. } => {
                    self.warm_exprs(query.iter().chain(dynquery).chain(params), admit)?;
                }
                PlStmt::DynExecute { query, params, .. } => {
                    self.warm_exprs([query].into_iter().chain(params), admit)?;
                }
                PlStmt::Raise { params, options, .. } => {
                    self.warm_exprs(params.iter().chain(options.iter().map(|o| &o.expr)), admit)?;
                }
                PlStmt::Assert { cond, message, .. } => {
                    self.warm_exprs([cond].into_iter().chain(message), admit)?;
                }
                PlStmt::Open { curvar, cursor_options, argquery, query, dynquery, params, .. } => {
                    self.warm_exprs(argquery.iter().chain(dynquery).chain(params), admit)?;
                    if let Some(q) = query {
                        self.warm_expr(q, *cursor_options, admit)?;
                    } else if dynquery.is_none() {
                        self.warm_bound_cursor(*curvar, admit)?;
                    }
                }
                PlStmt::Fetch { expr, .. } => self.warm_exprs(expr, admit)?,
                // CALL plans under its procedure's own rules; the rest prepare nothing.
                PlStmt::Call { .. }
                | PlStmt::Commit { .. }
                | PlStmt::Rollback { .. }
                | PlStmt::GetDiag { .. }
                | PlStmt::Close { .. } => {}
            }
        }
        Ok(())
    }

    fn warm_bound_cursor(&mut self, curvar: Dno, admit: Admit<'_>) -> PgResult<Option<plancache::CachedPlanSourceHandle>> {
        let func = self.func;
        match &func.datums[curvar as usize] {
            PlDatum::Var(v) => match &v.cursor_explicit_expr {
                Some(q) => self.warm_expr(q, v.cursor_options, admit),
                None => Ok(None),
            },
            _ => Ok(None),
        }
    }

    // What the first row of the query makes of the record.
    fn warm_row(&mut self, var: Dno, psrc: Option<plancache::CachedPlanSourceHandle>) -> PgResult<()> {
        if var < 0 || !matches!(&self.func.datums[var as usize], PlDatum::Rec(_)) {
            return Ok(());
        }
        if self.rec_typeid(var) != RECORDOID {
            return self.instantiate_empty_rec(var);
        }
        let Some(desc) = psrc.and_then(plancache::CachedPlanResultDesc) else { return Ok(()) };
        let td = tupdesc::CreateTupleDescCopy(self.datum_ctx.mcx(), &desc)?;
        let desc = RecDesc::from_tupdesc(&td)?;
        let n = desc.types.len();
        self.assign_record_var(
            var,
            Some(RecValue {
                desc,
                values: ::mcx::std_vec_from_elem("plpgsql", Datum::null(), n)?,
                nulls: ::mcx::std_vec_from_elem("plpgsql", true, n)?,
                src_desc: Some(std::rc::Rc::new(td)),
                empty: false,
                sys: None,
                fvalue_valid: false,
                owned: ::mcx::std_vec_from_elem("plpgsql", false, n)?,
            }),
        );
        Ok(())
    }
}
