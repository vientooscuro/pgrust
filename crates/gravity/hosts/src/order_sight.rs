//! `Facts::order_sight`: what a call of a user function may show of the order a statement's writes run in, proven of its
//! body. The proof takes a LANGUAGE sql function of one SELECT without FROM, and a PL/pgSQL one that only assigns scalar
//! variables and NEW / OLD fields, branches, returns and raises errors (no SQL statement, no loop, no exception block, no
//! message below ERROR). The body is split here (`Body`); each expression goes through PostgreSQL's parse analysis under
//! PL/pgSQL's own variable hooks, and the cast its assignment, test or return adds is built as PL/pgSQL builds it, so the
//! overloads, the operators, the casts and the functional notation are the ones that run. The resolved tree is then read as
//! the statement's own expressions are (decompose rerun.rs `expr_sight`: a user function in it is proven in turn), and
//! the type of every node must be a builtin, an enum, or an array or a domain of one, whose I/O, comparisons and elements
//! run builtins and the domain's own CHECKs. Whatever does not resolve is `Sight::Open`.
//!
//! The catalog and the search path are read through the caches that note their reads (gravity_deps), a name looked up in
//! vain and a cast that is not there too: a program lowered under a proof is asked again once one of them changes.
use core::cell::RefCell;

use gravity_decompose::catalog::expr_type::type_of;
use gravity_decompose::effects::sight::{builtin, Sight};
use gravity_decompose::Facts;
use nodes_core::NodeWalker;
use parser_seams::RawParseMode;
use parser_small1::{ParseRefHookState, PlpgsqlHookState, PlpgsqlNameEntry, PlpgsqlResolveOption, SqlFnParamState, WHOLE_ROW_FIELD};
use types_core::catalog::FirstNormalObjectId;
use types_core::Oid;
use types_error::{PgError, PgResult};
use coerce::CoercionContext;
use types_nodes::primnodes::CoercionForm;
use types_nodes::parsenodes::SetOperation;
use types_nodes::rawnodes::{DistinctClause, RawStmt};
use types_nodes::{Node, NodeTag};
use types_rel::Relation;

use crate::facts::RelcacheFacts;

/// The nesting a proof follows, past which nothing is proven: functions calling functions, a body's blocks and IFs, a type's
/// domains and arrays. Each level takes some stack, and a body nothing checked may nest as deep as it likes.
const DEPTH: usize = 8;
const BLOCKS: usize = 32;
const TYPES: usize = 8;
/// suppress_redundant_updates_trigger, tsvector_update_trigger, tsvector_update_trigger_column: they read their row alone.
const ROW_TRIGGERS: [u32; 3] = [1291, 3752, 3753];
const BOOLOID: Oid = 16;
const NAMEOID: Oid = 19;
const INT4OID: Oid = 23;
const TEXTOID: Oid = 25;
const OIDOID: Oid = 26;
const TEXTARRAYOID: Oid = 1009;
const RECORDOID: Oid = 2249;
const VOIDOID: Oid = 2278;
const TRIGGEROID: Oid = 2279;

/// A trigger function's TG_ variables (pl_comp.c), and FOUND.
const TG: [(&str, Oid); 11] = [
    ("tg_name", NAMEOID), ("tg_when", TEXTOID), ("tg_level", TEXTOID), ("tg_op", TEXTOID), ("tg_relid", OIDOID), ("tg_relname", NAMEOID),
    ("tg_table_name", NAMEOID), ("tg_table_schema", NAMEOID), ("tg_nargs", INT4OID), ("tg_argv", TEXTARRAYOID), ("found", BOOLOID),
];

leader_tls::leader_tls! {
    thread_local! {
        /// The functions whose proofs are under way: one met again is recursive.
        static UNDER: RefCell<Vec<Oid>> = const { RefCell::new(Vec::new()) };
    }
}

type Judge<'a> = &'a dyn Fn(Node<'_>) -> Sight;

/// The sight of a call of `funcid`; `row`: as a trigger function of that relation.
pub(crate) fn of_function(facts: &RelcacheFacts<'_>, funcid: Oid, row: Option<&Relation<'_>>, judge: Judge<'_>) -> Sight {
    if funcid < FirstNormalObjectId {
        return if ROW_TRIGGERS.contains(&(funcid as u32)) && row.is_some() { Sight::Blind } else { Sight::Open };
    }
    let entered = UNDER.with(|u| {
        let mut u = u.borrow_mut();
        let ok = u.len() < DEPTH && !u.contains(&funcid);
        if ok {
            u.push(funcid); // alloc: Cold
        }
        ok
    });
    if !entered {
        return Sight::Open;
    }
    struct Leave;
    impl Drop for Leave {
        fn drop(&mut self) {
            UNDER.with(|u| u.borrow_mut().pop());
        }
    }
    let _leave = Leave;
    let mut p = Proof { facts, judge, row, vars: Vec::new(), args: Vec::new(), ret: 0, catalog_only: false, within: 0, sight: Sight::Blind }; // alloc: Cold
    match p.function(funcid) {
        Some(()) => p.sight,
        None => Sight::Open,
    }
}

/// A variable of the function: its name as the hooks key it, type, typmod and collation.
struct Var {
    key: String,
    ty: (Oid, i32, Oid),
}

struct Proof<'a, 'm, 'r> {
    facts: &'a RelcacheFacts<'m>,
    judge: Judge<'a>,
    row: Option<&'a Relation<'r>>,
    vars: Vec<Var>,
    /// The arguments' places in `vars` (`$n`).
    args: Vec<i32>,
    ret: Oid,
    /// The function runs under a search path of its own that holds pg_catalog alone: a bare name the caller's path resolves
    /// must be a builtin's no user function or operator shares.
    catalog_only: bool,
    /// The types `plain` is inside.
    within: usize,
    sight: Sight,
}

/// `None`: not proven.
impl<'m> Proof<'_, 'm, '_> {
    fn function(&mut self, funcid: Oid) -> Option<()> {
        let mcx = self.facts.mcx;
        let p = syscache_seams::lookup_pg_proc_shape::call(funcid).ok()??;
        if p.prokind as u8 != b'f' || p.proretset || p.provariadic != 0 {
            return None;
        }
        let (ret, args) = syscache_seams::lookup_pg_proc_signature::call(mcx, funcid).ok()??;
        let named = syscache_seams::pg_proc_result_arrays::call(mcx, funcid).ok()??;
        // OUT and TABLE arguments
        if named.proallargtypes.is_some() || self.row.is_some() != (ret == TRIGGEROID) || self.row.is_none() && !self.plain(ret) {
            return None;
        }
        if !p.proconfig_isnull {
            let set = syscache_seams::lookup_pg_proc_secdef::call(funcid).ok()??.proconfig?;
            for path in set.iter().filter_map(|s| s.strip_prefix("search_path=")) {
                self.catalog_only = true;
                if !path.split(',').all(|p| matches!(p.trim_matches([' ', '"']), "" | "pg_catalog" | "pg_temp")) {
                    return None;
                }
            }
        }
        self.ret = ret;
        let name = |i: usize| named.proargnames.as_ref().and_then(|n| n.get(i)).map_or("", |n| n.as_str());
        let src = syscache_seams::lookup_pg_proc_prosrc::call(mcx, funcid).ok()??;
        let src = src.as_str();
        // a backslash may escape a quote (standard_conforming_strings): `lex` reads none
        if src.contains('\\') || !args.iter().all(|&t| self.plain(t)) {
            return None;
        }
        if p.prolang as u32 == types_core::quiet::SQL_LANGUAGE {
            let own = syscache_seams::pg_proc_proname::call(funcid).ok()??;
            let own = core::str::from_utf8(own.name_str()).ok()?;
            let names: Vec<&str> = (0..args.len()).map(name).collect(); // alloc: Cold
            let hooks = ParseRefHookState::SqlFnParams(SqlFnParamState { fname: own, argtypes: &args, argnames: &names, input_collation: 0 });
            return self.analysed(src, RawParseMode::RAW_PARSE_DEFAULT, hooks, Some((ret, -1)));
        }
        let lang = syscache_seams::lookup_pg_language_name::call(p.prolang).ok()??;
        (lang.name_str() == b"plpgsql").then_some(())?;
        for (i, &t) in args.iter().enumerate() {
            self.args.push(self.vars.len() as i32); // alloc: Cold
            // an unnamed argument is read as `$n`
            self.declare(if name(i).is_empty() { format!("\0{i}") } else { name(i).to_string() }, t, -1)?; // alloc: Cold
        }
        if let Some(r) = self.row {
            for (n, t) in TG {
                self.declare(n.to_string(), t, -1)?; // alloc: Cold
            }
            for rec in ["new", "old"] {
                self.var(rec.to_string(), (RECORDOID, -1, 0))?; // alloc: Cold
                self.var(format!("{rec}\0{WHOLE_ROW_FIELD}"), (RECORDOID, -1, 0))?; // alloc: Cold
                for a in r.rd_att.attrs.iter().filter(|a| !a.attisdropped) {
                    let n = core::str::from_utf8(a.attname.name_str()).ok()?;
                    self.var(format!("{rec}\0{n}"), (a.atttypid, a.atttypmod, a.attcollation))?; // alloc: Cold
                }
            }
        } else {
            self.declare("found".to_string(), BOOLOID, -1)?; // alloc: Cold
        }
        Body { toks: lex(src)?, src, at: 0, within: 0, proof: self }.function()
    }

    fn declare(&mut self, name: String, t: Oid, typmod: i32) -> Option<()> {
        let coll = lsyscache::typ::get_typcollation(t).ok()?;
        self.plain(t).then_some(())?;
        self.var(name, (t, typmod, coll))
    }

    /// A name declared twice (in a nested block) is none the proof follows.
    fn var(&mut self, key: String, ty: (Oid, i32, Oid)) -> Option<()> {
        self.vars.iter().all(|v| v.key != key).then_some(())?;
        self.vars.push(Var { key, ty }); // alloc: Cold
        Some(())
    }

    /// Values of type `t` are read, compared and cast by builtins (module doc).
    fn plain(&mut self, t: Oid) -> bool {
        self.within += 1;
        let ok = self.within <= TYPES && self.plain_at(t);
        self.within -= 1;
        ok
    }

    fn plain_at(&mut self, t: Oid) -> bool {
        // cstring, internal, trigger and the polymorphic pseudo-types say nothing of the value's type
        if t < FirstNormalObjectId {
            return t != 0 && !matches!(t, 2275 | 2281 | TRIGGEROID | 2276 | 2277 | 2283 | 2776 | 3500 | 3831 | 4537 | 4538 | 5077..=5080);
        }
        let Ok(kind) = lsyscache::typ::get_typtype(t) else { return false };
        match kind as u8 {
            b'e' => true,
            b'd' => {
                let base = lsyscache::typ::getBaseType(t).is_ok_and(|b| b != t && self.plain(b));
                let mut s = Sight::Blind;
                let read = base && self.facts.domain_checks(t as u32, &mut |c| s = s.max(c.map_or(Sight::Blind, |e| (self.judge)(e))));
                self.sees(s).is_some() && read
            }
            b'b' => lsyscache::typ::get_element_type(t).is_ok_and(|e| e != 0 && self.plain(e)),
            _ => false,
        }
    }

    fn sees(&mut self, s: Sight) -> Option<()> {
        self.sight = self.sight.max(s);
        (s < Sight::Open).then_some(())
    }

    /// PL/pgSQL expression `src`, its value cast to `to`.
    fn expr(&mut self, src: &str, to: Option<(Oid, i32)>) -> Option<()> {
        let used = RefCell::new(Vec::new());
        let vars = core::mem::take(&mut self.vars);
        let names: Vec<PlpgsqlNameEntry<'_>> = vars.iter().enumerate().map(|(i, v)| PlpgsqlNameEntry { key: &v.key, dno: i as i32, typoid: v.ty.0, typmod: v.ty.1, collation: v.ty.2 }).collect(); // alloc: Cold
        let types: Vec<Option<(Oid, i32, Oid)>> = vars.iter().map(|v| Some(v.ty)).collect(); // alloc: Cold
        let args = self.args.clone(); // alloc: Cold
        let hooks = PlpgsqlHookState { names: &names, params_by_dno: &types, arg_dnos: &args, recs: &[], valueless_recs: &[], recfields: &[], resolve_option: PlpgsqlResolveOption::Error, used: &used };
        let done = self.analysed(src, RawParseMode::RAW_PARSE_PLPGSQL_EXPR, ParseRefHookState::PlpgsqlParams(hooks), to);
        drop((names, types));
        let whole = used.borrow().iter().any(|&d| usize::try_from(d).ok().and_then(|d| vars.get(d)).is_none_or(|v| v.ty.0 == RECORDOID));
        self.vars = vars;
        done?;
        // a whole row is compared and printed column by column
        if whole {
            for a in self.row?.rd_att.attrs.iter().filter(|a| !a.attisdropped) {
                self.plain(a.atttypid).then_some(())?;
            }
        }
        Some(())
    }

    /// `src`, one SELECT of one expression and nothing else, through parse analysis; its value cast to `to`.
    fn analysed(&mut self, src: &str, mode: RawParseMode, hooks: ParseRefHookState<'_>, to: Option<(Oid, i32)>) -> Option<()> {
        let mcx = self.facts.mcx;
        let list = parser_seams::raw_parser::call(mcx, src, mode).ok()?;
        let [one] = &list[..] else { return None };
        bare(one)?;
        let mut pstate = parser_small1::make_parsestate(mcx, None);
        pstate.p_sourcetext = Some(src.as_bytes());
        pstate.p_ref_hook_state = hooks;
        let q = parser_analyze::transformTopLevelStmt(mcx, &mut pstate, one).ok()?;
        if q.hasAggs || q.hasWindowFuncs || q.hasTargetSRFs || q.hasSubLinks || !q.rtable.is_nil() || q.targetList.len() != 1 {
            return None;
        }
        let e = q.targetList.nth(0).as_target_entry()?.expr;
        let from = type_of(e)? as Oid;
        let e = match to {
            Some((to, typmod)) if to != from || typmod >= 0 => {
                // exec_cast_value (pl_exec.c get_cast_hashentry): the cast, or the types' own output and input functions
                let ctx = if self.ret == to && matches!(mode, RawParseMode::RAW_PARSE_DEFAULT) { CoercionContext::COERCION_ASSIGNMENT } else { CoercionContext::COERCION_PLPGSQL };
                (from != RECORDOID).then_some(())?;
                match coerce::coerce_to_target_type(mcx, &pstate, e, from, to, typmod, ctx, CoercionForm::COERCE_IMPLICIT_CAST, -1).ok()? {
                    Some(e) => e,
                    None => {
                        let (out, input) = (self.facts.type_io(from as u32)?.1, self.facts.type_io(to as u32)?.0);
                        self.call(out as Oid)?;
                        self.call(input as Oid)?;
                        e
                    }
                }
            }
            _ => e,
        };
        Nodes { proof: self }.visit(e).ok()?;
        let s = (self.judge)(e);
        self.sees(s)
    }

    fn call(&mut self, oid: Oid) -> Option<()> {
        (oid < FirstNormalObjectId).then_some(())?;
        let p = syscache_seams::lookup_pg_proc_shape::call(oid).ok()??;
        self.sees(builtin(oid as u32, crate::facts::volatility_of(p.provolatile)))
    }

    /// Node `n` of an analysed expression, its children apart: its type and its call.
    fn node(&mut self, n: Node<'m>) -> Option<()> {
        match type_of(n) {
            Some(t) => self.plain(t as Oid).then_some(())?,
            None => matches!(n.node_tag(), NodeTag::T_List | NodeTag::T_CaseWhen).then_some(())?,
        }
        if let Some(f) = n.as_func_expr() {
            // the planner adds the defaults of a call that leaves arguments out
            let p = syscache_seams::lookup_pg_proc_shape::call(f.funcid).ok()??;
            (!f.funcretset && p.pronargs as usize == f.args.len() && p.provariadic == 0 || f.funcid < FirstNormalObjectId).then_some(())?;
            if self.catalog_only && f.funcid < FirstNormalObjectId {
                let name = syscache_seams::pg_proc_proname::call(f.funcid).ok()??;
                let all = syscache_seams::lookup_pg_proc_name_candidates::call(self.facts.mcx, core::str::from_utf8(name.name_str()).ok()?).ok()?;
                all.iter().all(|c| c.oid < FirstNormalObjectId).then_some(())?;
            }
        }
        let op = n.as_op_expr().map(|o| o.opno).or_else(|| n.as_distinct_expr().map(|o| o.opno)).or_else(|| n.as_null_if_expr().map(|o| o.opno)).or_else(|| n.as_scalar_array_op_expr().map(|o| o.opno));
        if let Some(o) = op.filter(|&o| self.catalog_only && o < FirstNormalObjectId) {
            let name = syscache_seams::pg_operator_oprname::call(o).ok()??;
            let all = syscache_seams::lookup_pg_operator_name_candidates::call(self.facts.mcx, core::str::from_utf8(name.name_str()).ok()?).ok()?;
            all.iter().all(|c| c.oid < FirstNormalObjectId).then_some(())?;
        }
        Some(())
    }
}

struct Nodes<'p, 'a, 'm, 'r> {
    proof: &'p mut Proof<'a, 'm, 'r>,
}

fn unproven() -> Box<PgError> {
    Box::new(PgError::error("not proven".to_string())) // alloc: Cold
}

impl<'m> NodeWalker<'m> for Nodes<'_, '_, 'm, '_> {
    fn visit(&mut self, n: Node<'m>) -> PgResult<bool> {
        stack_depth_core::check_stack_depth()?;
        self.proof.node(n).ok_or_else(unproven)?;
        nodes_core::expression_tree_walker(n, self)
    }
}

/// `raw` is a SELECT of one expression with no other clause and no subquery: its analysis opens and locks no relation.
fn bare(raw: &RawStmt<'_>) -> Option<()> {
    struct Flat;
    impl<'m> NodeWalker<'m> for Flat {
        fn visit(&mut self, n: Node<'m>) -> PgResult<bool> {
            stack_depth_core::check_stack_depth()?;
            if matches!(n.node_tag(), NodeTag::T_SubLink | NodeTag::T_SelectStmt) {
                return Err(unproven());
            }
            nodes_core::raw_expression_tree_walker(n, self)
        }
    }
    let s = raw.stmt?.as_select_stmt()?;
    let clauses = s.intoClause.or(s.whereClause).or(s.havingClause).or(s.limitOffset).or(s.limitCount).or(s.withClause);
    let lists = [&s.fromClause, &s.groupClause, &s.windowClause, &s.valuesLists, &s.sortClause, &s.lockingClause];
    if clauses.is_some() || !matches!(s.distinctClause, DistinctClause::None) || !matches!(s.op, SetOperation::SETOP_NONE) || !lists.iter().all(|l| l.is_nil()) || s.targetList.len() != 1 {
        return None;
    }
    let t = s.targetList.nth(0).as_res_target()?;
    t.indirection.is_nil().then_some(())?;
    Flat.visit(t.val?).ok().map(|_| ())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Word,
    Quoted,
    Text,
    Other,
}

#[derive(Clone, Copy, Debug)]
struct Tok {
    kind: Kind,
    from: usize,
    to: usize,
}

/// `src` in tokens as PL/pgSQL's scanner cuts them, its comments out; `None`: a dollar quote, a directive or an open quote.
fn lex(src: &str) -> Option<Vec<Tok>> {
    let b = src.as_bytes();
    let mut out: Vec<Tok> = Vec::new(); // alloc: Cold
    let mut i = 0;
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80;
    while i < b.len() {
        let from = i;
        let c = b[i];
        let kind = match c {
            _ if c.is_ascii_whitespace() || c == 0x0b => {
                i += 1;
                continue;
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                i += b[i..].iter().position(|&c| c == b'\n' || c == b'\r').unwrap_or(b.len() - i);
                continue;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let mut deep = 0;
                loop {
                    match (b.get(i)?, b.get(i + 1)) {
                        (b'/', Some(b'*')) => (deep, i) = (deep + 1, i + 2),
                        (b'*', Some(b'/')) => (deep, i) = (deep - 1, i + 2),
                        _ => i += 1,
                    }
                    if deep == 0 {
                        break;
                    }
                }
                continue;
            }
            b'\'' | b'"' => {
                i += 1;
                loop {
                    match (b.get(i)?, b.get(i + 1)) {
                        (&q, Some(&r)) if q == c && r == c => i += 2,
                        (&q, _) if q == c => break,
                        _ => i += 1,
                    }
                }
                i += 1;
                if c == b'"' { Kind::Quoted } else { Kind::Text }
            }
            _ if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 => {
                while b.get(i).is_some_and(|&c| word(c)) {
                    i += 1;
                }
                Kind::Word
            }
            _ if c.is_ascii_digit() || c == b'$' => {
                i += 1;
                let dollar = c == b'$';
                if dollar && !b.get(i).is_some_and(u8::is_ascii_digit) {
                    return None;
                }
                while b.get(i).is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'_' || c == b'.' && !dollar && b.get(i + 1) != Some(&b'.')) {
                    i += 1;
                }
                Kind::Other
            }
            b'#' if out.is_empty() => return None,
            b':' if matches!(b.get(i + 1), Some(b'=' | b':')) => {
                i += 2;
                Kind::Other
            }
            _ if b"+-*/<>=~!@#%^&|`?".contains(&c) => {
                while b.get(i).is_some_and(|c| b"+-*/<>=~!@#%^&|`?".contains(c)) && (i == from || !matches!(&b[i..(i + 2).min(b.len())], b"--" | b"/*")) {
                    i += 1;
                }
                Kind::Other
            }
            _ => {
                i += 1;
                Kind::Other
            }
        };
        out.push(Tok { kind, from, to: i }); // alloc: Cold
    }
    Some(out)
}

/// A PL/pgSQL body read by the statements the proof takes (module doc); an expression ends where pl_gram.y's
/// `read_sql_construct` ends it, at a keyword or `;` outside parentheses.
struct Body<'t, 'p, 'a, 'm, 'r> {
    src: &'t str,
    toks: Vec<Tok>,
    at: usize,
    /// The blocks and IFs around the statement.
    within: usize,
    proof: &'p mut Proof<'a, 'm, 'r>,
}

impl Body<'_, '_, '_, '_, '_> {
    fn text(&self, t: Tok) -> &str {
        &self.src[t.from..t.to]
    }

    fn is(&self, i: usize, s: &str) -> bool {
        self.toks.get(i).is_some_and(|&t| !matches!(t.kind, Kind::Quoted | Kind::Text) && self.text(t).eq_ignore_ascii_case(s))
    }

    fn take(&mut self, s: &str) -> bool {
        let hit = self.is(self.at, s);
        self.at += hit as usize;
        hit
    }

    fn need(&mut self, s: &str) -> Option<()> {
        self.take(s).then_some(())
    }

    fn name(&mut self) -> Option<String> {
        let t = *self.toks.get(self.at)?;
        self.at += 1;
        match t.kind {
            Kind::Word => Some(self.text(t).to_ascii_lowercase()), // alloc: Cold
            Kind::Quoted => Some(self.src[t.from + 1..t.to - 1].to_string()), // alloc: Cold
            _ => None,
        }
    }

    /// The tokens up to the first of `ends` outside parentheses, which is left.
    fn upto(&mut self, ends: &[&str]) -> Option<String> {
        let first = self.at;
        let mut deep = 0;
        loop {
            if deep == 0 && ends.iter().any(|e| self.is(self.at, e)) {
                break;
            }
            let t = *self.toks.get(self.at)?;
            if t.kind == Kind::Other {
                match self.text(t) {
                    "(" | "[" => deep += 1,
                    ")" | "]" => deep -= 1,
                    ";" => return None,
                    _ => {}
                }
            }
            if deep < 0 {
                return None;
            }
            self.at += 1;
        }
        let last = *self.toks[..self.at].last().filter(|_| self.at > first)?;
        Some(self.src[self.toks[first].from..last.to].to_string()) // alloc: Cold
    }

    fn expr(&mut self, ends: &[&str], to: Option<(Oid, i32)>) -> Option<()> {
        let e = self.upto(ends)?;
        self.proof.expr(&e, to)
    }

    fn function(mut self) -> Option<()> {
        self.block()?;
        self.take(";");
        (self.at == self.toks.len()).then_some(())
    }

    fn block(&mut self) -> Option<()> {
        if self.take("declare") {
            while !self.is(self.at, "begin") {
                self.declare()?;
            }
        }
        self.need("begin")?;
        self.stmts()?;
        self.need("end")
    }

    fn declare(&mut self) -> Option<()> {
        let name = self.name()?;
        self.take("constant");
        let t = self.upto(&["collate", "not", "default", ":=", "=", ";"])?;
        let mcx = self.proof.facts.mcx;
        let t = parse_utilcmd::typeStringToTypeName(mcx, &t).ok()?;
        // under a path of its own a bare name must be pg_catalog's
        let (oid, typmod) = parse_utilcmd::typenameTypeIdAndMod(mcx, None, t).ok()?;
        (!t.setof && (!self.proof.catalog_only || t.names.len() > 1 || oid < FirstNormalObjectId)).then_some(())?;
        if self.take("not") {
            self.need("null")?;
        }
        if self.take("default") || self.take(":=") || self.take("=") {
            self.expr(&[";"], Some((oid, typmod)))?;
        }
        self.need(";")?;
        self.proof.declare(name, oid, typmod)
    }

    fn stmts(&mut self) -> Option<()> {
        (self.within < BLOCKS).then_some(())?;
        self.within += 1;
        while !["end", "elsif", "elseif", "else"].iter().any(|e| self.is(self.at, e)) {
            self.stmt()?;
        }
        self.within -= 1;
        Some(())
    }

    fn stmt(&mut self) -> Option<()> {
        if self.is(self.at, "begin") || self.is(self.at, "declare") {
            self.block()?;
        } else if self.take("if") {
            loop {
                self.expr(&["then"], Some((BOOLOID, -1)))?;
                self.need("then")?;
                self.stmts()?;
                if !self.take("elsif") && !self.take("elseif") {
                    break;
                }
            }
            if self.take("else") {
                self.stmts()?;
            }
            self.need("end")?;
            self.need("if")?;
        } else if self.is(self.at, "null") && self.is(self.at + 1, ";") {
            self.at += 1;
        } else if self.take("return") {
            if self.proof.row.is_some() {
                // a trigger's own row, or none
                ["new", "old", "null"].iter().any(|w| self.take(w)).then_some(())?;
            } else if self.proof.ret != VOIDOID {
                self.expr(&[";"], Some((self.proof.ret, -1)))?;
            }
        } else if self.take("raise") {
            self.raise()?;
        } else {
            self.assign()?;
        }
        self.need(";")
    }

    /// RAISE of an error: `[EXCEPTION] ['format' | condition | SQLSTATE 'code'] [, ..] [USING ..]`.
    fn raise(&mut self) -> Option<()> {
        self.take("exception");
        let t = *self.toks.get(self.at)?;
        if t.kind == Kind::Text {
            self.at += 1;
        } else if self.take("sqlstate") {
            (self.toks.get(self.at)?.kind == Kind::Text).then_some(())?;
            self.at += 1;
        } else if !self.is(self.at, "using") {
            (t.kind == Kind::Word && !["debug", "log", "info", "notice", "warning"].iter().any(|l| self.is(self.at, l))).then_some(())?;
            self.at += 1;
        }
        // each parameter and option is printed by its type's output function
        while self.take(",") {
            self.expr(&[",", "using", ";"], Some((TEXTOID, -1)))?;
        }
        if self.take("using") {
            loop {
                self.name()?;
                if !self.take("=") {
                    self.need(":=")?;
                }
                self.expr(&[",", ";"], Some((TEXTOID, -1)))?;
                if !self.take(",") {
                    break;
                }
            }
        }
        Some(())
    }

    /// `variable := expression`, `NEW.field := expression`.
    fn assign(&mut self) -> Option<()> {
        let mut key = self.name()?;
        if self.take(".") {
            key = format!("{key}\0{}", self.name()?); // alloc: Cold
        }
        if !self.take(":=") {
            self.need("=")?;
        }
        // a TG_ variable or a record takes no assignment the proof follows
        let (to, typmod, _) = self.proof.vars.iter().find(|v| v.key == key && v.ty.0 != RECORDOID)?.ty;
        self.proof.plain(to).then_some(())?;
        self.expr(&[";"], Some((to, typmod)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_is_cut_as_plpgsql_cuts_it() {
        let cut = |s: &str| lex(s).map(|t| t.iter().map(|t| s[t.from..t.to].to_string()).collect::<Vec<_>>().join("|")); // alloc: Cold
        assert_eq!(cut("begin new.a:=b--x;\n+1; /* ; /* */ */ end").as_deref(), Some("begin|new|.|a|:=|b|+|1|;|end"));
        assert_eq!(cut("x = 'a;''b' || \"C;\"").as_deref(), Some("x|=|'a;''b'||||\"C;\""));
        assert_eq!(cut("$1::int<=1.5e3").as_deref(), Some("$1|::|int|<=|1.5e3"));
        for open in ["'a", "\"a", "/* a", "$$ a $$", "#option dump\nbegin"] {
            assert_eq!(cut(open), None, "{open}");
        }
    }
}
