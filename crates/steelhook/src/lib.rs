#![doc = include_str!("../../../README.md")]

mod app;
mod endpoint;
mod error;
pub mod hooks;
mod method;
mod params;
pub mod query;
pub mod rest;
mod service;
pub mod testing;

pub use app::{App, AppBuilder, ResultTransform, ServiceConfig, ServiceRef};
pub use endpoint::EndpointConfig;
pub use error::{Error, Result};
pub use hooks::{AroundHook, Hook, HookContext, Hooks, Next, around_fn, hook_fn};
pub use method::Method;
pub use params::{Params, Provider};
pub use query::{FieldType, Filter, ListQuery, Op, QuerySpec, QueryValue, Sort};
pub use service::{Page, Service};

/// Re-exported so hook closures can name the boxed future type.
pub use futures::future::BoxFuture;
