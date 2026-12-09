//! Hooks: code that runs around service methods.
//!
//! For each call Steelhook runs, in order:
//!
//! 1. `around` hooks, app hooks first. Each decides when to call [`Next::run`].
//! 2. `before` hooks, app hooks first. One that sets `ctx.result` skips the
//!    service method (the remaining hooks still run).
//! 3. The service method, which sets `ctx.result`.
//! 4. `after` hooks, service hooks first.
//! 5. If any of steps 2 to 4 failed, `error` hooks, service hooks first, with
//!    `ctx.error` set. An error hook that takes the error out of `ctx.error`
//!    turns the call into a success with `ctx.result`.

use std::future::Future;
use std::sync::Arc;

use futures::future::BoxFuture;
use http::{HeaderMap, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::app::App;
use crate::error::{Error, Result};
use crate::method::Method;
use crate::params::Params;

/// The state of one service call, shared by its hooks.
#[derive(Debug)]
pub struct HookContext {
    pub app: App,
    /// The service path, for example `todos`.
    pub path: Arc<str>,
    pub method: Method,
    /// The id for `get`, `patch` and `remove`.
    pub id: Option<String>,
    /// The request body for `create`, `patch` and custom methods.
    pub data: Option<Value>,
    pub params: Params,
    /// Set by the service method, or by a before hook to skip it.
    pub result: Option<Value>,
    /// Set while error hooks run.
    pub error: Option<Error>,
    /// Response status for REST, instead of the default.
    pub status: Option<StatusCode>,
    /// Extra response headers for REST.
    pub response_headers: HeaderMap,
}

impl HookContext {
    pub fn new(app: App, path: impl Into<Arc<str>>, method: Method, params: Params) -> Self {
        Self {
            app,
            path: path.into(),
            method,
            id: None,
            data: None,
            params,
            result: None,
            error: None,
            status: None,
            response_headers: HeaderMap::new(),
        }
    }

    /// The data deserialized into `T`; `400 Bad Request` if it doesn't fit.
    pub fn data_as<T: DeserializeOwned>(&self) -> Result<T> {
        T::deserialize(self.data.as_ref().unwrap_or(&Value::Null))
            .map_err(|e| Error::bad_request(format!("Invalid data: {e}")))
    }

    /// The result deserialized into `T`.
    pub fn result_as<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        self.result.as_ref().map(|r| T::deserialize(r).map_err(Error::internal)).transpose()
    }

    /// Sets the result, which skips the service method when done in a before hook.
    pub fn set_result<T: Serialize>(&mut self, result: &T) -> Result<()> {
        self.result = Some(serde_json::to_value(result).map_err(Error::internal)?);
        Ok(())
    }
}

/// A before, after or error hook.
///
/// ```
/// use steelhook::{Hook, HookContext, Result, Error};
///
/// struct RequireExternal;
///
/// impl Hook for RequireExternal {
///     async fn run(&self, ctx: &mut HookContext) -> Result<()> {
///         if !ctx.params.is_external() {
///             return Err(Error::forbidden("External calls only"));
///         }
///         Ok(())
///     }
/// }
/// ```
pub trait Hook: Send + Sync + 'static {
    fn run(&self, ctx: &mut HookContext) -> impl Future<Output = Result<()>> + Send;
}

/// A hook that wraps everything after it. It must call [`Next::run`] for the
/// call to go on, and can act on the outcome.
pub trait AroundHook: Send + Sync + 'static {
    fn run(&self, ctx: &mut HookContext, next: Next) -> impl Future<Output = Result<()>> + Send;
}

/// A before, after or error hook from a closure:
/// `hook_fn(|ctx| Box::pin(async move { ... }))`.
pub fn hook_fn<F>(f: F) -> FnHook<F>
where
    F: for<'a> Fn(&'a mut HookContext) -> BoxFuture<'a, Result<()>> + Send + Sync + 'static,
{
    FnHook(f)
}

/// An around hook from a closure:
/// `around_fn(|ctx, next| Box::pin(async move { next.run(ctx).await }))`.
pub fn around_fn<F>(f: F) -> FnAround<F>
where
    F: for<'a> Fn(&'a mut HookContext, Next) -> BoxFuture<'a, Result<()>> + Send + Sync + 'static,
{
    FnAround(f)
}

/// See [`hook_fn`].
pub struct FnHook<F>(F);

impl<F> Hook for FnHook<F>
where
    F: for<'a> Fn(&'a mut HookContext) -> BoxFuture<'a, Result<()>> + Send + Sync + 'static,
{
    fn run(&self, ctx: &mut HookContext) -> impl Future<Output = Result<()>> + Send {
        (self.0)(ctx)
    }
}

/// See [`around_fn`].
pub struct FnAround<F>(F);

impl<F> AroundHook for FnAround<F>
where
    F: for<'a> Fn(&'a mut HookContext, Next) -> BoxFuture<'a, Result<()>> + Send + Sync + 'static,
{
    fn run(&self, ctx: &mut HookContext, next: Next) -> impl Future<Output = Result<()>> + Send {
        (self.0)(ctx, next)
    }
}

pub(crate) trait DynHook: Send + Sync {
    fn run_dyn<'a>(&'a self, ctx: &'a mut HookContext) -> BoxFuture<'a, Result<()>>;
}

impl<H: Hook> DynHook for H {
    fn run_dyn<'a>(&'a self, ctx: &'a mut HookContext) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.run(ctx))
    }
}

pub(crate) trait DynAround: Send + Sync {
    fn run_dyn<'a>(&'a self, ctx: &'a mut HookContext, next: Next) -> BoxFuture<'a, Result<()>>;
}

impl<H: AroundHook> DynAround for H {
    fn run_dyn<'a>(&'a self, ctx: &'a mut HookContext, next: Next) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.run(ctx, next))
    }
}

/// What runs inside the around hooks: before hooks, the method, after and
/// error hooks.
pub(crate) trait Inner: Send + Sync {
    fn run<'a>(&'a self, ctx: &'a mut HookContext) -> BoxFuture<'a, Result<()>>;
}

/// The rest of the chain, handed to an around hook.
pub struct Next {
    chain: Arc<[Arc<dyn DynAround>]>,
    index: usize,
    inner: Arc<dyn Inner>,
}

impl std::fmt::Debug for Next {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Next").field("remaining_around_hooks", &(self.chain.len() - self.index)).finish()
    }
}

impl Next {
    pub(crate) fn new(chain: Arc<[Arc<dyn DynAround>]>, inner: Arc<dyn Inner>) -> Self {
        Self { chain, index: 0, inner }
    }

    /// Runs the rest of the call.
    pub fn run(self, ctx: &mut HookContext) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            match self.chain.get(self.index).cloned() {
                Some(hook) => {
                    let next = Next { chain: self.chain, index: self.index + 1, inner: self.inner };
                    hook.run_dyn(ctx, next).await
                }
                None => self.inner.run(ctx).await,
            }
        })
    }
}

struct Entry<T: ?Sized> {
    methods: Option<Vec<Method>>,
    hook: Arc<T>,
}

impl<T: ?Sized> Clone for Entry<T> {
    fn clone(&self) -> Self {
        Self { methods: self.methods.clone(), hook: self.hook.clone() }
    }
}

impl<T: ?Sized> Entry<T> {
    fn applies(&self, method: &Method) -> bool {
        self.methods.as_ref().is_none_or(|m| m.contains(method))
    }
}

/// Hooks registered on the app or on one service.
///
/// ```
/// use steelhook::{Hooks, hook_fn};
///
/// let hooks = Hooks::new()
///     .before(hook_fn(|ctx| Box::pin(async move { Ok(()) })))
///     .after_on(["create", "patch"], hook_fn(|ctx| Box::pin(async move { Ok(()) })));
/// ```
#[derive(Clone, Default)]
pub struct Hooks {
    around: Vec<Entry<dyn DynAround>>,
    before: Vec<Entry<dyn DynHook>>,
    after: Vec<Entry<dyn DynHook>>,
    error: Vec<Entry<dyn DynHook>>,
}

impl std::fmt::Debug for Hooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hooks")
            .field("around", &self.around.len())
            .field("before", &self.before.len())
            .field("after", &self.after.len())
            .field("error", &self.error.len())
            .finish()
    }
}

fn methods<M: Into<Method>>(methods: impl IntoIterator<Item = M>) -> Option<Vec<Method>> {
    Some(methods.into_iter().map(Into::into).collect())
}

impl Hooks {
    pub fn new() -> Self {
        Self::default()
    }

    /// An around hook for every method.
    pub fn around(mut self, hook: impl AroundHook) -> Self {
        self.around.push(Entry { methods: None, hook: Arc::new(hook) });
        self
    }

    /// An around hook for some methods, such as `["create", "patch"]`.
    pub fn around_on<M: Into<Method>>(mut self, on: impl IntoIterator<Item = M>, hook: impl AroundHook) -> Self {
        self.around.push(Entry { methods: methods(on), hook: Arc::new(hook) });
        self
    }

    pub fn before(mut self, hook: impl Hook) -> Self {
        self.before.push(Entry { methods: None, hook: Arc::new(hook) });
        self
    }

    pub fn before_on<M: Into<Method>>(mut self, on: impl IntoIterator<Item = M>, hook: impl Hook) -> Self {
        self.before.push(Entry { methods: methods(on), hook: Arc::new(hook) });
        self
    }

    pub fn after(mut self, hook: impl Hook) -> Self {
        self.after.push(Entry { methods: None, hook: Arc::new(hook) });
        self
    }

    pub fn after_on<M: Into<Method>>(mut self, on: impl IntoIterator<Item = M>, hook: impl Hook) -> Self {
        self.after.push(Entry { methods: methods(on), hook: Arc::new(hook) });
        self
    }

    pub fn error(mut self, hook: impl Hook) -> Self {
        self.error.push(Entry { methods: None, hook: Arc::new(hook) });
        self
    }

    pub fn error_on<M: Into<Method>>(mut self, on: impl IntoIterator<Item = M>, hook: impl Hook) -> Self {
        self.error.push(Entry { methods: methods(on), hook: Arc::new(hook) });
        self
    }

    /// Adds another set of hooks after these.
    pub fn extend(mut self, other: Hooks) -> Self {
        self.around.extend(other.around);
        self.before.extend(other.before);
        self.after.extend(other.after);
        self.error.extend(other.error);
        self
    }
}

pub(crate) trait Target: Send + Sync {
    fn call<'a>(&'a self, ctx: &'a mut HookContext) -> BoxFuture<'a, Result<()>>;
}

struct Pipeline {
    before: Vec<Arc<dyn DynHook>>,
    target: Arc<dyn Target>,
    after: Vec<Arc<dyn DynHook>>,
    error: Vec<Arc<dyn DynHook>>,
}

impl Inner for Pipeline {
    fn run<'a>(&'a self, ctx: &'a mut HookContext) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let outcome = async {
                for hook in &self.before {
                    hook.run_dyn(ctx).await?;
                }
                if ctx.result.is_none() {
                    self.target.call(ctx).await?;
                }
                for hook in &self.after {
                    hook.run_dyn(ctx).await?;
                }
                Ok::<_, Error>(())
            }
            .await;
            let Err(error) = outcome else {
                return Ok(());
            };
            ctx.error = Some(error);
            for hook in &self.error {
                if let Err(replaced) = hook.run_dyn(ctx).await {
                    ctx.error = Some(replaced);
                }
            }
            match ctx.error.take() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        })
    }
}

/// Runs `target` with the app's and the service's hooks for `ctx.method`.
pub(crate) async fn run_with_hooks(
    ctx: &mut HookContext,
    app_hooks: &Hooks,
    service_hooks: &Hooks,
    target: Arc<dyn Target>,
) -> Result<()> {
    let method = ctx.method.clone();
    let pick = |entries: &[&Vec<Entry<dyn DynHook>>]| -> Vec<Arc<dyn DynHook>> {
        entries.iter().flat_map(|list| list.iter()).filter(|e| e.applies(&method)).map(|e| e.hook.clone()).collect()
    };
    let around: Arc<[Arc<dyn DynAround>]> = app_hooks
        .around
        .iter()
        .chain(&service_hooks.around)
        .filter(|e| e.applies(&method))
        .map(|e| e.hook.clone())
        .collect();
    let pipeline = Pipeline {
        before: pick(&[&app_hooks.before, &service_hooks.before]),
        target,
        after: pick(&[&service_hooks.after, &app_hooks.after]),
        error: pick(&[&service_hooks.error, &app_hooks.error]),
    };
    Next::new(around, Arc::new(pipeline)).run(ctx).await
}
