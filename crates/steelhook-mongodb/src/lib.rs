//! MongoDB helpers for Steelhook services.
//!
//! Services query MongoDB with the official driver. This crate adds only what
//! should not depend on each query being written right:
//!
//! - [`filter_document`], [`find_options`] and [`paginate`] turn a validated
//!   [`ListQuery`](steelhook::ListQuery) into a BSON filter and options, so a
//!   client can only filter on fields the service allows;
//! - [`TransactionHook`] and [`run_transaction`] keep a transaction for the
//!   length of a call;
//! - [`MongoErrorExt`] maps driver errors (a duplicate key becomes
//!   `409 Conflict`; anything else a `500` that hides its details);
//! - [`plain_json`] turns ObjectIds and dates into strings in results.

mod connection;
mod error;
mod json;
mod query;
pub mod serde_helpers;
mod transaction;

pub use connection::Mongo;
pub use error::{MongoErrorExt, mongo_error};
pub use json::plain_json;
pub use query::{filter_document, find_options, paginate, query_value_to_bson};
pub use transaction::{Transaction, TransactionHook, run_transaction};

pub use bson;
pub use mongodb;
