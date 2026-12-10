//! MongoDB helpers for SteelHook services.
//!
//! Services query MongoDB with the official driver. This crate adds only what
//! should not depend on each query being written right:
//!
//! - [`filter_document`], [`find_options`] and [`paginate`] turn a validated
//!   [`ListQuery`](steelhook::ListQuery) into a BSON filter and options, so a
//!   client can only filter on fields the service allows and can't widen the
//!   server's scope. `paginate` counts the total only when the query spec
//!   asks for it ([`QuerySpec::count_total`](steelhook::QuerySpec::count_total)).
//! - [`scope_filter`] applies a call's scope
//!   ([`Params::restrict`](steelhook::Params::restrict)) to `get`, `patch` and
//!   `remove`, which take an id rather than a list query: a scoped caller gets
//!   a `404` for a record outside its scope.
//! - [`TransactionHook`] and [`run_transaction`] keep a transaction for the
//!   length of a call. Mount `TransactionHook` at the same level as, or
//!   below, any error hook that recovers, and keep side effects outside the
//!   database out of after hooks under it (see its docs).
//! - [`MongoErrorExt`] maps driver errors: a duplicate key or a write conflict
//!   becomes `409 Conflict`, anything else a `500` that hides its details.
//! - [`plain_json`] turns ObjectIds, dates and decimals into strings in
//!   results.

mod connection;
mod error;
mod json;
mod query;
pub mod serde_helpers;
mod transaction;

pub use connection::Mongo;
pub use error::{MongoErrorExt, mongo_error};
pub use json::plain_json;
pub use query::{filter_document, find_options, paginate, query_value_to_bson, scope_filter};
pub use transaction::{Transaction, TransactionHook, run_transaction};

pub use bson;
pub use mongodb;

/// The MongoDB guide, so that its code samples are compiled (and the ones
/// that need no server run) as doctests.
#[cfg(doctest)]
#[doc = include_str!("../../../docs/mongodb.md")]
mod guide {}
