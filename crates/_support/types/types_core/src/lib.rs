#![no_std]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(non_upper_case_globals)]

// `alloc` exists only for `FmgrInfo.fn_expr`'s `Rc<dyn Any>` carrier; the
// crate is otherwise core-only.
extern crate alloc;

pub mod cast;
pub mod catalog;
pub mod cmdtag;
pub mod eq_alike;
pub mod fmgr;
pub mod geo;
pub mod init;
pub mod instrument;
pub mod keywords;
pub mod primitive;
pub mod quiet;
pub mod xact;

pub use catalog::*;
pub use cmdtag::*;
pub use fmgr::*;
pub use geo::*;
pub use init::*;
pub use instrument::*;
pub use keywords::*;
pub use primitive::*;
pub use xact::*;

/// The collation gravity gives a `pg_column_size` call whose argument crossed a tuple copy: such a call ignores it, and
/// refuses a value whose header that copy may have packed.
pub const COPIED_VARLENA: Oid = Oid::MAX;
