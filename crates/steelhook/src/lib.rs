//! A backend framework built from services and hooks.
//!
//! An [`App`] is a set of services mounted at paths. A [`Service`] has up to
//! five standard methods (`find`, `get`, `create`, `patch`, `remove`) and any
//! number of custom ones, and [`Hooks`] run before, after and around them.
//! [`QuerySpec`] says what clients may ask of a list, [`Params::restrict`]
//! scopes a call on the server's side, and [`Error`] carries an HTTP status
//! and a stable name.
//!
//! ```
//! use serde_json::{Value, json};
//! use steelhook::{App, Error, Hooks, Params, Result, Service, hook_fn};
//!
//! struct Greeter;
//!
//! impl Service for Greeter {
//!     type Id = String;
//!     type Item = Value;
//!     type Create = Value;
//!     type Patch = Value;
//!
//!     async fn get(&self, name: String, _params: &Params) -> Result<Value> {
//!         Ok(json!({ "greeting": format!("Hello, {name}!") }))
//!     }
//! }
//!
//! // A before hook: only server code may call this service.
//! let internal_only = hook_fn(|ctx| {
//!     Box::pin(async move {
//!         if ctx.params.is_external() {
//!             return Err(Error::forbidden("Internal calls only"));
//!         }
//!         Ok(())
//!     })
//! });
//!
//! # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
//! let app = App::builder().service_with("greeter", Greeter, |s| s.hooks(Hooks::new().before(internal_only))).build();
//!
//! let greeting = app.service("greeter").get("Ada", Params::internal()).await.unwrap();
//! assert_eq!(greeting["greeting"], "Hello, Ada!");
//! # });
//! ```
//!
//! The guides in the repository's `docs` directory cover each part:
//! <https://github.com/bloomsynth/steelhook/tree/main/docs>.
#![cfg_attr(
    feature = "rest",
    doc = "\n\nWith the `rest` feature (on by default), [`App::router`] turns the app into an axum router; \
           see [`rest`]. [`testing::TestClient`] sends requests to it without a network."
)]
#![cfg_attr(
    not(feature = "rest"),
    doc = "\n\nBuilt without the `rest` feature: calls run through [`App::execute`] or [`App::service`]."
)]

mod app;
mod endpoint;
mod error;
pub mod hooks;
mod method;
mod params;
pub mod query;
#[cfg(feature = "rest")]
pub mod rest;
mod service;
#[cfg(feature = "rest")]
pub mod testing;
mod timestamp;
mod typed;

pub use app::{App, AppBuilder, ResultTransform, ServiceConfig, ServiceRef};
pub use endpoint::EndpointConfig;
pub use error::{Error, Result};
pub use hooks::{AroundHook, Hook, HookContext, Hooks, Next, around_fn, hook_fn};
pub use method::Method;
pub use params::{Params, Provider};
pub use query::{FieldType, Filter, ListQuery, Op, QuerySpec, QueryValue, Sort};
pub use service::{Page, Service};
pub use timestamp::Timestamp;
pub use typed::TypedService;

/// Re-exported so hook closures can name the boxed future type.
pub use futures::future::BoxFuture;

/// The README and the guides, so that their code samples are compiled and run
/// as doctests.
#[cfg(all(doctest, feature = "rest"))]
mod guides {
    #[doc = include_str!("../../../README.md")]
    mod readme {}
    #[doc = include_str!("../../../docs/services.md")]
    mod services {}
    #[doc = include_str!("../../../docs/queries.md")]
    mod queries {}
    #[doc = include_str!("../../../docs/hooks.md")]
    mod hooks {}
    #[doc = include_str!("../../../docs/rest.md")]
    mod rest {}
    #[doc = include_str!("../../../docs/errors.md")]
    mod errors {}
    #[doc = include_str!("../../../docs/testing.md")]
    mod testing {}
}
