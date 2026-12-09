//! Hooks: code that runs around service methods.
//!
//! Hooks are registered on the app (for every service) and on each service.
//! For each call Steelhook nests them like this, outermost first:
//!
//! ```text
//! app error hooks
//!   app around hooks
//!     service error hooks
//!       service around hooks
//!         before hooks (app, then service) -> method -> after hooks (service, then app)
//! ```
//!
//! - `around` hooks run in the order they were added; each decides when to
//!   call [`Next::run`] and sees its outcome.
//! - `before` hooks run app hooks first. One that sets `ctx.result` skips the
//!   service method (the remaining before and after hooks still run).
//! - The service method sets `ctx.result`.
//! - `after` hooks run service hooks first.
//! - `error` hooks run when anything inside them failed, with `ctx.error` set:
//!   the service's error hooks for failures in its around, before and after
//!   hooks or the method, the app's error hooks for any failure, including in
//!   app around hooks. An error hook that takes the error out of `ctx.error`
//!   turns the call into a success with `ctx.result` for everything outside
//!   it; one that returns `Err` replaces the error. All error hooks of a level
//!   run, even after one has recovered.
//!
//! `*_on` hooks run only for the methods listed and `*_except` hooks for every
//! method but those listed. Names are checked when the app is built: a name
//! that is neither a standard method nor a custom method of the service (for
//! app hooks: of any service) panics, so a typo can't leave a method
//! unguarded.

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
///
/// The app, the service path and the method are fixed for the call and can
/// only be read, so a hook can't switch a call to a method whose hooks didn't
/// run. A hook that replaces the whole context with one for another path or
/// method fails the call with a 500 before the method runs.
///
/// ```compile_fail
/// fn switch(ctx: &mut steelhook::HookContext) {
///     ctx.method = steelhook::Method::Remove;
/// }
/// ```
#[derive(Debug)]
#[non_exhaustive]
pub struct HookContext {
    app: App,
    path: Arc<str>,
    method: Method,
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

    /// The app running the call.
    pub fn app(&self) -> &App {
        &self.app
    }

    /// The service path, for example `todos`.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The method being called.
    pub fn method(&self) -> &Method {
        &self.method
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

/// What runs inside one layer of hooks.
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

/// Which methods a hook runs for.
#[derive(Clone)]
enum Methods {
    All,
    Only(Vec<Method>),
    Except(Vec<Method>),
}

impl Methods {
    fn only<M: Into<Method>>(methods: impl IntoIterator<Item = M>) -> Self {
        Methods::Only(methods.into_iter().map(Into::into).collect())
    }

    fn except<M: Into<Method>>(methods: impl IntoIterator<Item = M>) -> Self {
        Methods::Except(methods.into_iter().map(Into::into).collect())
    }

    fn applies(&self, method: &Method) -> bool {
        match self {
            Methods::All => true,
            Methods::Only(list) => list.contains(method),
            Methods::Except(list) => !list.contains(method),
        }
    }

    fn named(&self) -> &[Method] {
        match self {
            Methods::All => &[],
            Methods::Only(list) | Methods::Except(list) => list,
        }
    }
}

struct Entry<T: ?Sized> {
    methods: Methods,
    hook: Arc<T>,
}

impl<T: ?Sized> Clone for Entry<T> {
    fn clone(&self) -> Self {
        Self { methods: self.methods.clone(), hook: self.hook.clone() }
    }
}

/// Hooks registered on the app or on one service.
///
/// `*_on` adds a hook for the listed methods only, `*_except` for every
/// method but the listed ones. Method names are checked when the app is
/// built; see the [module docs](self).
///
/// ```
/// use steelhook::{Hooks, hook_fn};
///
/// let hooks = Hooks::new()
///     .before(hook_fn(|ctx| Box::pin(async move { Ok(()) })))
///     .after_on(["create", "patch"], hook_fn(|ctx| Box::pin(async move { Ok(()) })))
///     .before_except(["find", "get"], hook_fn(|ctx| Box::pin(async move { Ok(()) })));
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

impl Hooks {
    pub fn new() -> Self {
        Self::default()
    }

    /// An around hook for every method.
    pub fn around(self, hook: impl AroundHook) -> Self {
        self.add_around(Methods::All, hook)
    }

    /// An around hook for some methods, such as `["create", "patch"]`.
    pub fn around_on<M: Into<Method>>(self, on: impl IntoIterator<Item = M>, hook: impl AroundHook) -> Self {
        self.add_around(Methods::only(on), hook)
    }

    /// An around hook for every method except the listed ones.
    pub fn around_except<M: Into<Method>>(self, except: impl IntoIterator<Item = M>, hook: impl AroundHook) -> Self {
        self.add_around(Methods::except(except), hook)
    }

    pub fn before(mut self, hook: impl Hook) -> Self {
        self.before.push(Entry { methods: Methods::All, hook: Arc::new(hook) });
        self
    }

    pub fn before_on<M: Into<Method>>(mut self, on: impl IntoIterator<Item = M>, hook: impl Hook) -> Self {
        self.before.push(Entry { methods: Methods::only(on), hook: Arc::new(hook) });
        self
    }

    /// A before hook for every method except the listed ones, so that a
    /// custom method added later is covered too.
    pub fn before_except<M: Into<Method>>(mut self, except: impl IntoIterator<Item = M>, hook: impl Hook) -> Self {
        self.before.push(Entry { methods: Methods::except(except), hook: Arc::new(hook) });
        self
    }

    pub fn after(mut self, hook: impl Hook) -> Self {
        self.after.push(Entry { methods: Methods::All, hook: Arc::new(hook) });
        self
    }

    pub fn after_on<M: Into<Method>>(mut self, on: impl IntoIterator<Item = M>, hook: impl Hook) -> Self {
        self.after.push(Entry { methods: Methods::only(on), hook: Arc::new(hook) });
        self
    }

    pub fn after_except<M: Into<Method>>(mut self, except: impl IntoIterator<Item = M>, hook: impl Hook) -> Self {
        self.after.push(Entry { methods: Methods::except(except), hook: Arc::new(hook) });
        self
    }

    pub fn error(mut self, hook: impl Hook) -> Self {
        self.error.push(Entry { methods: Methods::All, hook: Arc::new(hook) });
        self
    }

    pub fn error_on<M: Into<Method>>(mut self, on: impl IntoIterator<Item = M>, hook: impl Hook) -> Self {
        self.error.push(Entry { methods: Methods::only(on), hook: Arc::new(hook) });
        self
    }

    pub fn error_except<M: Into<Method>>(mut self, except: impl IntoIterator<Item = M>, hook: impl Hook) -> Self {
        self.error.push(Entry { methods: Methods::except(except), hook: Arc::new(hook) });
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

    fn add_around(mut self, methods: Methods, hook: impl AroundHook) -> Self {
        self.around.push(Entry { methods, hook: Arc::new(hook) });
        self
    }

    /// Panics if a hook names a custom method that `known` doesn't accept.
    /// `owner` names the hooks in the message, such as "app hooks".
    pub(crate) fn check_methods(&self, owner: &str, known: impl Fn(&str) -> bool) {
        let named = (self.around.iter().map(|e| &e.methods))
            .chain(self.before.iter().map(|e| &e.methods))
            .chain(self.after.iter().map(|e| &e.methods))
            .chain(self.error.iter().map(|e| &e.methods))
            .flat_map(Methods::named);
        for method in named {
            if let Method::Custom(name) = method {
                assert!(known(name), "{owner} name unknown method `{name}`");
            }
        }
    }
}

pub(crate) trait Target: Send + Sync {
    fn call<'a>(&'a self, ctx: &'a mut HookContext) -> BoxFuture<'a, Result<()>>;
}

/// The innermost layer: before hooks, the method and after hooks.
struct Core {
    path: Arc<str>,
    method: Method,
    before: Vec<Arc<dyn DynHook>>,
    target: Arc<dyn Target>,
    after: Vec<Arc<dyn DynHook>>,
}

impl Inner for Core {
    fn run<'a>(&'a self, ctx: &'a mut HookContext) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            for hook in &self.before {
                hook.run_dyn(ctx).await?;
            }
            if ctx.result.is_none() {
                // The hooks were picked for this path and method; a hook that
                // swapped in another context must not run a different method.
                if *ctx.path != *self.path || ctx.method != self.method {
                    return Err(Error::internal("a hook replaced the call's path or method"));
                }
                self.target.call(ctx).await?;
            }
            for hook in &self.after {
                hook.run_dyn(ctx).await?;
            }
            Ok(())
        })
    }
}

/// Error hooks around an inner layer.
struct ErrorLayer {
    hooks: Vec<Arc<dyn DynHook>>,
    inner: Arc<dyn Inner>,
}

impl Inner for ErrorLayer {
    fn run<'a>(&'a self, ctx: &'a mut HookContext) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let Err(error) = self.inner.run(ctx).await else {
                return Ok(());
            };
            ctx.error = Some(error);
            for hook in &self.hooks {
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

/// Around hooks around an inner layer.
struct AroundLayer {
    chain: Arc<[Arc<dyn DynAround>]>,
    inner: Arc<dyn Inner>,
}

impl Inner for AroundLayer {
    fn run<'a>(&'a self, ctx: &'a mut HookContext) -> BoxFuture<'a, Result<()>> {
        Next::new(self.chain.clone(), self.inner.clone()).run(ctx)
    }
}

/// Runs `target` with the app's and the service's hooks for `ctx.method`,
/// nested as the [module docs](self) describe.
pub(crate) async fn run_with_hooks(
    ctx: &mut HookContext,
    app_hooks: &Hooks,
    service_hooks: &Hooks,
    target: Arc<dyn Target>,
) -> Result<()> {
    let method = ctx.method.clone();
    fn pick<T: ?Sized>(lists: &[&[Entry<T>]], method: &Method) -> Vec<Arc<T>> {
        lists
            .iter()
            .flat_map(|list| list.iter())
            .filter(|e| e.methods.applies(method))
            .map(|e| e.hook.clone())
            .collect()
    }
    fn errors(hooks: Vec<Arc<dyn DynHook>>, inner: Arc<dyn Inner>) -> Arc<dyn Inner> {
        if hooks.is_empty() { inner } else { Arc::new(ErrorLayer { hooks, inner }) }
    }
    fn around(chain: Vec<Arc<dyn DynAround>>, inner: Arc<dyn Inner>) -> Arc<dyn Inner> {
        if chain.is_empty() { inner } else { Arc::new(AroundLayer { chain: chain.into(), inner }) }
    }
    let core: Arc<dyn Inner> = Arc::new(Core {
        path: ctx.path.clone(),
        method: method.clone(),
        before: pick(&[&app_hooks.before, &service_hooks.before], &method),
        target,
        after: pick(&[&service_hooks.after, &app_hooks.after], &method),
    });
    let service = around(pick(&[&service_hooks.around], &method), core);
    let service = errors(pick(&[&service_hooks.error], &method), service);
    let app = around(pick(&[&app_hooks.around], &method), service);
    let app = errors(pick(&[&app_hooks.error], &method), app);
    app.run(ctx).await
}
