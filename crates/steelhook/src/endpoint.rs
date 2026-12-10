use std::collections::HashMap;
use std::future::Future;
use std::marker::PhantomData;
use std::str::FromStr;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::Result;
use crate::hooks::{HookContext, Hooks, Target};
use crate::method::Method;
use crate::params::Params;
use crate::service::{custom_method, no_remove_without_id, not_offered, parse_id, to_json};

/// The methods and hooks of an endpoint: a service that isn't bound to the
/// [`Service`](crate::Service) trait's shapes. Each standard method is a
/// closure that is offered only when registered and can return any
/// serializable value, for example a plain list from `find`. Calls run through
/// the same hooks, errors and REST format as a service.
///
/// The closures get the endpoint's state (`Arc<S>`), which holds whatever it
/// needs, such as a database handle. An endpoint's `find` doesn't page by
/// itself: read [`ListQuery`](crate::ListQuery) from the params and bound the
/// list in the closure.
///
/// ```
/// use std::sync::Arc;
///
/// use serde::Deserialize;
/// use steelhook::{App, Error, Params, QuerySpec};
///
/// struct Names(Vec<String>);
///
/// #[derive(Deserialize)]
/// struct NewName {
///     name: String,
/// }
///
/// let app = App::builder()
///     .endpoint("names", Names(vec!["Ada".into(), "Grace".into()]), |e| {
///         e.find(|names: Arc<Names>, params: Params| async move {
///             let query = params.list_query(&QuerySpec::new().max_limit(20))?;
///             Ok(names.0.iter().skip(query.skip as usize).take(query.limit as usize).cloned().collect::<Vec<_>>())
///         })
///         .get(|names: Arc<Names>, index: usize, _params| async move {
///             names.0.get(index).cloned().ok_or_else(|| Error::not_found("No such name"))
///         })
///         .create(|_names: Arc<Names>, data: NewName, _params| async move { Ok(data.name.len()) })
///     })
///     .build();
/// # let _ = app;
/// ```
pub struct EndpointConfig<S> {
    state: Arc<S>,
    standard: HashMap<Method, Arc<dyn Target>>,
    remove_without_id: Option<Arc<dyn Target>>,
    pub(crate) methods: HashMap<String, Arc<dyn Target>>,
    pub(crate) hooks: Hooks,
}

impl<S> std::fmt::Debug for EndpointConfig<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EndpointConfig")
            .field("standard", &self.standard.keys().collect::<Vec<_>>())
            .field("remove_without_id", &self.remove_without_id.is_some())
            .field("methods", &self.methods.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl<S: Send + Sync + 'static> EndpointConfig<S> {
    pub(crate) fn new(state: Arc<S>) -> Self {
        Self { state, standard: HashMap::new(), remove_without_id: None, methods: HashMap::new(), hooks: Hooks::new() }
    }

    pub(crate) fn into_target(self) -> Arc<dyn Target> {
        Arc::new(EndpointTarget { standard: self.standard, remove_without_id: self.remove_without_id })
    }

    /// `find`: `GET /<path>`.
    pub fn find<F, Fut, R>(self, f: F) -> Self
    where
        F: Fn(Arc<S>, Params) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R>> + Send + 'static,
        R: Serialize + Send + 'static,
    {
        self.standard_method(Method::Find, move |state, ctx| {
            let fut = f(state, ctx.params.clone());
            Box::pin(async move { to_json(fut.await?) })
        })
    }

    /// `get`: `GET /<path>/<id>`. An id that doesn't parse into `I` is a
    /// `400 Bad Request`.
    pub fn get<F, Fut, I, R>(self, f: F) -> Self
    where
        F: Fn(Arc<S>, I, Params) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R>> + Send + 'static,
        I: FromStr + Send + 'static,
        R: Serialize + Send + 'static,
    {
        self.standard_method(Method::Get, move |state, ctx| {
            let fut = parse_id(ctx).map(|id| f(state, id, ctx.params.clone()));
            Box::pin(async move { to_json(fut?.await?) })
        })
    }

    /// `create`: `POST /<path>`. The body is deserialized into `D`.
    pub fn create<F, Fut, D, R>(self, f: F) -> Self
    where
        F: Fn(Arc<S>, D, Params) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R>> + Send + 'static,
        D: DeserializeOwned + Send + 'static,
        R: Serialize + Send + 'static,
    {
        self.standard_method(Method::Create, move |state, ctx| {
            let fut = ctx.data_as().map(|data| f(state, data, ctx.params.clone()));
            Box::pin(async move { to_json(fut?.await?) })
        })
    }

    /// `patch`: `PATCH /<path>/<id>`.
    pub fn patch<F, Fut, I, D, R>(self, f: F) -> Self
    where
        F: Fn(Arc<S>, I, D, Params) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R>> + Send + 'static,
        I: FromStr + Send + 'static,
        D: DeserializeOwned + Send + 'static,
        R: Serialize + Send + 'static,
    {
        self.standard_method(Method::Patch, move |state, ctx| {
            let fut = parse_id(ctx).and_then(|id| Ok(f(state, id, ctx.data_as()?, ctx.params.clone())));
            Box::pin(async move { to_json(fut?.await?) })
        })
    }

    /// `remove`: `DELETE /<path>/<id>`.
    pub fn remove<F, Fut, I, R>(self, f: F) -> Self
    where
        F: Fn(Arc<S>, I, Params) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R>> + Send + 'static,
        I: FromStr + Send + 'static,
        R: Serialize + Send + 'static,
    {
        self.standard_method(Method::Remove, move |state, ctx| {
            let fut = parse_id(ctx).map(|id| f(state, id, ctx.params.clone()));
            Box::pin(async move { to_json(fut?.await?) })
        })
    }

    /// `remove` without an id: `DELETE /<path>`. Without it, that request
    /// answers `405`, also when [`EndpointConfig::remove`] is registered.
    ///
    /// ```
    /// use std::sync::{Arc, Mutex};
    ///
    /// use steelhook::App;
    ///
    /// let app = App::builder()
    ///     .endpoint("drafts", Mutex::new(vec!["a".to_owned()]), |e| {
    ///         e.remove_without_id(|drafts: Arc<Mutex<Vec<String>>>, _params| async move {
    ///             let removed = std::mem::take(&mut *drafts.lock().unwrap());
    ///             Ok(removed)
    ///         })
    ///     })
    ///     .build();
    /// # let _ = app;
    /// ```
    pub fn remove_without_id<F, Fut, R>(mut self, f: F) -> Self
    where
        F: Fn(Arc<S>, Params) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R>> + Send + 'static,
        R: Serialize + Send + 'static,
    {
        assert!(self.remove_without_id.is_none(), "`remove` without an id is registered twice");
        let call = move |state, ctx: &HookContext| -> BoxFuture<'static, Result<serde_json::Value>> {
            let fut = f(state, ctx.params.clone());
            Box::pin(async move { to_json(fut.await?) })
        };
        self.remove_without_id =
            Some(Arc::new(StandardTarget { state: self.state.clone(), call, _state: PhantomData }));
        self
    }

    /// A custom method, as [`ServiceConfig::method`](crate::ServiceConfig::method).
    pub fn method<F, Fut, D, R>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(Arc<S>, D, Params) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R>> + Send + 'static,
        D: DeserializeOwned + Send + 'static,
        R: Serialize + Send + 'static,
    {
        let target = custom_method(name, self.state.clone(), f);
        self.methods.insert(name.to_owned(), target);
        self
    }

    pub fn hooks(mut self, hooks: Hooks) -> Self {
        self.hooks = self.hooks.extend(hooks);
        self
    }

    fn standard_method<F>(mut self, method: Method, call: F) -> Self
    where
        F: for<'a> Fn(Arc<S>, &'a HookContext) -> BoxFuture<'static, Result<serde_json::Value>> + Send + Sync + 'static,
    {
        assert!(!self.standard.contains_key(&method), "`{method}` is registered twice");
        let target = StandardTarget { state: self.state.clone(), call, _state: PhantomData };
        self.standard.insert(method, Arc::new(target));
        self
    }
}

struct StandardTarget<S, F> {
    state: Arc<S>,
    call: F,
    _state: PhantomData<fn() -> S>,
}

impl<S, F> Target for StandardTarget<S, F>
where
    S: Send + Sync + 'static,
    F: for<'a> Fn(Arc<S>, &'a HookContext) -> BoxFuture<'static, Result<serde_json::Value>> + Send + Sync + 'static,
{
    fn call<'a>(&'a self, ctx: &'a mut HookContext) -> BoxFuture<'a, Result<()>> {
        let fut = (self.call)(self.state.clone(), ctx);
        Box::pin(async move {
            ctx.result = Some(fut.await?);
            Ok(())
        })
    }
}

struct EndpointTarget {
    standard: HashMap<Method, Arc<dyn Target>>,
    remove_without_id: Option<Arc<dyn Target>>,
}

impl Target for EndpointTarget {
    fn call<'a>(&'a self, ctx: &'a mut HookContext) -> BoxFuture<'a, Result<()>> {
        if *ctx.method() == Method::Remove && ctx.id.is_none() {
            return match self.remove_without_id.clone() {
                Some(target) => Box::pin(async move { target.call(ctx).await }),
                None => Box::pin(async move { Err(no_remove_without_id()) }),
            };
        }
        match self.standard.get(ctx.method()).cloned() {
            Some(target) => Box::pin(async move { target.call(ctx).await }),
            None => Box::pin(async move { Err(not_offered(ctx.method())) }),
        }
    }
}
