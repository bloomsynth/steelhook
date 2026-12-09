#![cfg_attr(feature = "rest", doc = include_str!("../../../README.md"))]
#![cfg_attr(
    not(feature = "rest"),
    doc = "Services, hooks, typed errors and validated list queries. Built without the `rest` feature: \
           calls run through `App::execute` or `App::service`. The full guide is in the README."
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
