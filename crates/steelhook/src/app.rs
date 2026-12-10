use std::any::TypeId;
use std::collections::HashMap;
use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::endpoint::EndpointConfig;
use crate::error::{Error, Result};
use crate::hooks::{HookContext, Hooks, Target, run_with_hooks};
use crate::method::Method;
use crate::params::Params;
use crate::service::{Service, ServiceTarget, custom_method, not_offered};

/// Rewrites every result before after hooks see it, for example to turn
/// database-specific JSON into plain values.
pub type ResultTransform = fn(&mut Value);

pub(crate) struct Mounted {
    pub path: Arc<str>,
    /// The [`Service`] type, for [`App::typed`]; `None` for endpoints.
    pub service_type: Option<(TypeId, &'static str)>,
    pub target: Arc<dyn Target>,
    pub methods: HashMap<String, Arc<dyn Target>>,
    pub hooks: Hooks,
}

pub(crate) struct AppInner {
    pub services: HashMap<String, Mounted>,
    pub order: Vec<Arc<str>>,
    pub hooks: Hooks,
    pub transform: Option<ResultTransform>,
}

/// A set of services with their hooks. Cheap to clone.
#[derive(Clone)]
pub struct App {
    pub(crate) inner: Arc<AppInner>,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App").field("services", &self.inner.order).finish()
    }
}

impl App {
    pub fn builder() -> AppBuilder {
        AppBuilder::default()
    }

    /// The paths of all services, in the order they were added.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.inner.order.iter().map(|p| &**p)
    }

    /// A handle to call a service from server code. Calls run its hooks with
    /// `Provider::Internal` unless the params say otherwise.
    pub fn service(&self, path: &str) -> ServiceRef {
        ServiceRef { app: self.clone(), path: Arc::from(path.trim_matches('/')) }
    }

    /// Runs one call through the hooks and returns its context: `ctx.error`
    /// holds the failure, `ctx.result` the result.
    pub async fn execute(&self, mut ctx: HookContext) -> HookContext {
        if let Err(error) = self.run(&mut ctx).await {
            ctx.error = Some(error);
        }
        ctx
    }

    async fn run(&self, ctx: &mut HookContext) -> Result<()> {
        let mounted = self
            .inner
            .services
            .get(ctx.path())
            .ok_or_else(|| Error::not_found(format!("Service `{}` not found", ctx.path())))?;
        // An unknown custom method still runs the hooks (authentication, rate
        // limits, logging) and fails where the method would run.
        let target = match ctx.method() {
            Method::Custom(name) => mounted.methods.get(name.as_ref()).cloned().unwrap_or_else(|| Arc::new(NotOffered)),
            _ => mounted.target.clone(),
        };
        if ctx.params.app().is_none() {
            ctx.params.insert(self.clone());
        }
        let target: Arc<dyn Target> = match self.inner.transform {
            Some(transform) => Arc::new(Transformed { target, transform }),
            None => target,
        };
        run_with_hooks(ctx, &self.inner.hooks, &mounted.hooks, target).await
    }
}

/// The target of a custom method the service doesn't have.
struct NotOffered;

impl Target for NotOffered {
    fn call<'a>(&'a self, ctx: &'a mut HookContext) -> futures::future::BoxFuture<'a, Result<()>> {
        Box::pin(async move { Err(not_offered(ctx.method())) })
    }
}

struct Transformed {
    target: Arc<dyn Target>,
    transform: ResultTransform,
}

impl Target for Transformed {
    fn call<'a>(&'a self, ctx: &'a mut HookContext) -> futures::future::BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.target.call(ctx).await?;
            if let Some(result) = ctx.result.as_mut() {
                (self.transform)(result);
            }
            Ok(())
        })
    }
}

/// Builds an [`App`].
pub struct AppBuilder {
    services: Vec<Mounted>,
    hooks: Hooks,
    transform: Option<ResultTransform>,
}

impl Default for AppBuilder {
    fn default() -> Self {
        Self { services: Vec::new(), hooks: Hooks::new(), transform: None }
    }
}

impl std::fmt::Debug for AppBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppBuilder")
            .field("services", &self.services.iter().map(|s| &s.path).collect::<Vec<_>>())
            .finish()
    }
}

impl AppBuilder {
    /// Mounts a service at `path` (for example `todos` or `admin/users`).
    pub fn service<S: Service>(self, path: &str, service: S) -> Self {
        self.service_with(path, service, |s| s)
    }

    /// Mounts a service and configures its custom methods and hooks.
    ///
    /// Panics if the path is already mounted or a hook names a method that is
    /// neither standard nor one of the service's custom methods.
    ///
    /// ```
    /// use std::sync::{Arc, Mutex};
    ///
    /// use serde::Deserialize;
    /// use serde_json::Value;
    /// use steelhook::{App, Error, Hooks, Service, hook_fn};
    ///
    /// #[derive(Default)]
    /// struct Counter(Mutex<i64>);
    ///
    /// impl Service for Counter {
    ///     type Id = String;
    ///     type Item = Value;
    ///     type Create = Value;
    ///     type Patch = Value;
    /// }
    ///
    /// #[derive(Deserialize)]
    /// struct AddInput {
    ///     by: i64,
    /// }
    ///
    /// let internal_only = hook_fn(|ctx| {
    ///     Box::pin(async move {
    ///         if ctx.params.is_external() {
    ///             return Err(Error::forbidden("Internal calls only"));
    ///         }
    ///         Ok(())
    ///     })
    /// });
    /// let app = App::builder()
    ///     .service_with("counter", Counter::default(), |s| {
    ///         s.method("add", |counter: Arc<Counter>, input: AddInput, _params| async move {
    ///             let mut value = counter.0.lock().unwrap();
    ///             *value += input.by;
    ///             Ok(*value)
    ///         })
    ///         .hooks(Hooks::new().before_on(["add"], internal_only))
    ///     })
    ///     .build();
    /// # let _ = app;
    /// ```
    pub fn service_with<S: Service>(
        mut self,
        path: &str,
        service: S,
        configure: impl FnOnce(ServiceConfig<S>) -> ServiceConfig<S>,
    ) -> Self {
        let path = normalize_path(path);
        assert!(!self.services.iter().any(|s| *s.path == *path), "service `{path}` is mounted twice");
        let service = Arc::new(service);
        let config =
            configure(ServiceConfig { service: service.clone(), methods: HashMap::new(), hooks: Hooks::new() });
        check_service_hooks(&path, &config.hooks, &config.methods);
        self.services.push(Mounted {
            path: Arc::from(path),
            service_type: Some((TypeId::of::<S>(), std::any::type_name::<S>())),
            target: Arc::new(ServiceTarget(service)),
            methods: config.methods,
            hooks: config.hooks,
        });
        self
    }

    /// Mounts an endpoint at `path`: a service built from closures instead of
    /// the [`Service`] trait, offering only the methods it registers, each
    /// with any result type. See [`EndpointConfig`].
    ///
    /// ```
    /// use std::sync::Arc;
    ///
    /// use steelhook::{App, Params};
    ///
    /// let app = App::builder()
    ///     .endpoint("tags", vec!["home", "work"], |e| {
    ///         e.find(|tags: Arc<Vec<&'static str>>, _params: Params| async move { Ok(tags.to_vec()) })
    ///     })
    ///     .build();
    /// # let _ = app;
    /// ```
    pub fn endpoint<S: Send + Sync + 'static>(
        mut self,
        path: &str,
        state: S,
        configure: impl FnOnce(EndpointConfig<S>) -> EndpointConfig<S>,
    ) -> Self {
        let path = normalize_path(path);
        assert!(!self.services.iter().any(|s| *s.path == *path), "service `{path}` is mounted twice");
        let mut config = configure(EndpointConfig::new(Arc::new(state)));
        let methods = std::mem::take(&mut config.methods);
        let hooks = std::mem::replace(&mut config.hooks, Hooks::new());
        check_service_hooks(&path, &hooks, &methods);
        self.services.push(Mounted {
            path: Arc::from(path),
            service_type: None,
            target: config.into_target(),
            methods,
            hooks,
        });
        self
    }

    /// App-wide hooks, which run for every service.
    pub fn hooks(mut self, hooks: Hooks) -> Self {
        self.hooks = self.hooks.extend(hooks);
        self
    }

    /// See [`ResultTransform`].
    pub fn transform_results(mut self, transform: ResultTransform) -> Self {
        self.transform = Some(transform);
        self
    }

    /// Builds the app.
    ///
    /// Panics if an app hook names a custom method that no service has.
    pub fn build(self) -> App {
        self.hooks.check_methods("app hooks", |name| self.services.iter().any(|s| s.methods.contains_key(name)));
        let order = self.services.iter().map(|s| s.path.clone()).collect();
        let services = self.services.into_iter().map(|s| (s.path.to_string(), s)).collect();
        App { inner: Arc::new(AppInner { services, order, hooks: self.hooks, transform: self.transform }) }
    }
}

/// Panics if a service's hooks name a custom method it doesn't have.
fn check_service_hooks(path: &str, hooks: &Hooks, methods: &HashMap<String, Arc<dyn Target>>) {
    hooks.check_methods(&format!("hooks of service `{path}`"), |name| methods.contains_key(name));
}

fn normalize_path(path: &str) -> String {
    let path = path.trim_matches('/');
    assert!(!path.is_empty(), "a service path can't be empty");
    assert!(
        path.split('/').all(|seg| !seg.is_empty() && !seg.contains(['{', '}', '*', ':'])),
        "invalid service path `{path}`"
    );
    path.to_owned()
}

/// Custom methods and hooks of one service.
pub struct ServiceConfig<S> {
    service: Arc<S>,
    methods: HashMap<String, Arc<dyn Target>>,
    hooks: Hooks,
}

impl<S> std::fmt::Debug for ServiceConfig<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceConfig").field("methods", &self.methods.keys().collect::<Vec<_>>()).finish()
    }
}

impl<S: Service> ServiceConfig<S> {
    /// A custom method. Over REST it is `POST /<path>/<name>` (and the format's
    /// method header, if it has one). The data is deserialized into `D`.
    pub fn method<F, Fut, D, R>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(Arc<S>, D, Params) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<R>> + Send + 'static,
        D: DeserializeOwned + Send + 'static,
        R: Serialize + Send + 'static,
    {
        let target = custom_method(name, self.service.clone(), f);
        self.methods.insert(name.to_owned(), target);
        self
    }

    pub fn hooks(mut self, hooks: Hooks) -> Self {
        self.hooks = self.hooks.extend(hooks);
        self
    }
}

/// Calls one service from server code. See [`App::service`].
#[derive(Clone, Debug)]
pub struct ServiceRef {
    app: App,
    path: Arc<str>,
}

impl ServiceRef {
    /// The service path.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Calls any method and returns its result as JSON.
    pub async fn call(
        &self,
        method: impl Into<Method>,
        id: Option<String>,
        data: Option<Value>,
        params: Params,
    ) -> Result<Value> {
        let mut ctx = HookContext::new(self.app.clone(), self.path.clone(), method.into(), params);
        ctx.id = id;
        ctx.data = data;
        let mut ctx = self.app.execute(ctx).await;
        match ctx.error.take() {
            Some(error) => Err(error),
            None => Ok(ctx.result.take().unwrap_or(Value::Null)),
        }
    }

    /// Calls any method and deserializes its result.
    pub async fn call_as<T: DeserializeOwned>(
        &self,
        method: impl Into<Method>,
        id: Option<String>,
        data: Option<Value>,
        params: Params,
    ) -> Result<T> {
        let value = self.call(method, id, data, params).await?;
        serde_json::from_value(value).map_err(Error::internal)
    }

    pub async fn find(&self, params: Params) -> Result<Value> {
        self.call(Method::Find, None, None, params).await
    }

    pub async fn get(&self, id: impl ToString, params: Params) -> Result<Value> {
        self.call(Method::Get, Some(id.to_string()), None, params).await
    }

    pub async fn create(&self, data: impl Serialize, params: Params) -> Result<Value> {
        self.call(Method::Create, None, Some(json(data)?), params).await
    }

    pub async fn patch(&self, id: impl ToString, data: impl Serialize, params: Params) -> Result<Value> {
        self.call(Method::Patch, Some(id.to_string()), Some(json(data)?), params).await
    }

    pub async fn remove(&self, id: impl ToString, params: Params) -> Result<Value> {
        self.call(Method::Remove, Some(id.to_string()), None, params).await
    }

    /// `remove` without an id; see
    /// [`Service::remove_without_id`](crate::Service::remove_without_id).
    pub async fn remove_without_id(&self, params: Params) -> Result<Value> {
        self.call(Method::Remove, None, None, params).await
    }

    /// Calls a custom method.
    pub async fn method(&self, name: &str, data: impl Serialize, params: Params) -> Result<Value> {
        self.call(Method::custom(name.to_owned()), None, Some(json(data)?), params).await
    }
}

fn json(data: impl Serialize) -> Result<Value> {
    serde_json::to_value(data).map_err(Error::internal)
}
