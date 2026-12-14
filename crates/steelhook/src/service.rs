use std::future::Future;
use std::marker::PhantomData;
use std::str::FromStr;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::hooks::{HookContext, Target};
use crate::method::Method;
use crate::params::Params;
use crate::query::ListQuery;

/// One page of a list: `{ "total"?, "limit", "skip", "data" }`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Page<T> {
    /// How many items match in all, when counted (see
    /// [`QuerySpec::count_total`](crate::QuerySpec::count_total)); left out
    /// of the JSON when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    pub limit: u64,
    pub skip: u64,
    pub data: Vec<T>,
}

impl<T> Page<T> {
    /// A page of `data` for `query`, with its limit and skip, and `total`
    /// when it was counted.
    pub fn new(query: &ListQuery, data: Vec<T>, total: Option<u64>) -> Self {
        Self { total, limit: query.limit, skip: query.skip, data }
    }

    pub fn map<U>(self, f: impl FnMut(T) -> U) -> Page<U> {
        Page { total: self.total, limit: self.limit, skip: self.skip, data: self.data.into_iter().map(f).collect() }
    }
}

/// A resource with up to five standard methods. Methods left out answer
/// `405 Method Not Allowed`.
///
/// `remove` has two forms: [`Service::remove`] for one record
/// (`DELETE /<path>/<id>`) and [`Service::remove_without_id`] for a call
/// without an id (`DELETE /<path>`), such as logging out the caller. A service
/// answers the second only when it implements it, so a `DELETE` with a missing
/// id never reaches a method written for one record.
///
/// `Create` and `Patch` are the request bodies, deserialized after the before
/// hooks, just before the method runs (a body that doesn't fit is a
/// `400 Bad Request`). Before hooks see the body as raw JSON, and their errors
/// come first. `Item` is what the methods return. Use `serde_json::Value` for a
/// type a service doesn't need.
///
/// Hooks may restrict a call with [`Params::restrict`]. `find` gets that
/// scope through [`Params::list_query`], but `get`, `patch` and `remove` don't
/// parse a list query: a service that supports scoping must apply
/// [`Params::scope`] to its id lookups too.
pub trait Service: Send + Sync + 'static {
    type Id: FromStr + Send + 'static;
    type Item: Serialize + Send + 'static;
    type Create: DeserializeOwned + Send + 'static;
    type Patch: DeserializeOwned + Send + 'static;

    fn find(&self, params: &Params) -> impl Future<Output = Result<Page<Self::Item>>> + Send {
        let _ = params;
        async { Err(not_offered(&Method::Find)) }
    }

    fn get(&self, id: Self::Id, params: &Params) -> impl Future<Output = Result<Self::Item>> + Send {
        let _ = (id, params);
        async { Err(not_offered(&Method::Get)) }
    }

    fn create(&self, data: Self::Create, params: &Params) -> impl Future<Output = Result<Self::Item>> + Send {
        let _ = (data, params);
        async { Err(not_offered(&Method::Create)) }
    }

    fn patch(
        &self,
        id: Self::Id,
        data: Self::Patch,
        params: &Params,
    ) -> impl Future<Output = Result<Self::Item>> + Send {
        let _ = (id, data, params);
        async { Err(not_offered(&Method::Patch)) }
    }

    fn remove(&self, id: Self::Id, params: &Params) -> impl Future<Output = Result<Self::Item>> + Send {
        let _ = (id, params);
        async { Err(not_offered(&Method::Remove)) }
    }

    /// `remove` without an id. What it removes is up to the service: the
    /// caller's session, or every record within [`Params::scope`], for
    /// example. Hooks run as for any `remove`, with `ctx.id` set to `None`.
    ///
    /// The query string is parsed into `params.query` but not checked
    /// against any [`QuerySpec`](crate::QuerySpec). Ignore it, or read it with
    /// [`Params::list_query`] and a spec, so a client can't widen what is
    /// removed.
    ///
    /// Which form runs is decided by `ctx.id` when the method is called, so a
    /// hook that clears the id of `DELETE /<path>/<id>` turns it into this
    /// call.
    fn remove_without_id(&self, params: &Params) -> impl Future<Output = Result<Self::Item>> + Send {
        let _ = params;
        async { Err(no_remove_without_id()) }
    }
}

pub(crate) fn not_offered(method: &Method) -> Error {
    Error::method_not_allowed(format!("This service has no `{method}` method"))
}

pub(crate) fn no_remove_without_id() -> Error {
    Error::method_not_allowed("This service has no `remove` without an id")
}

pub(crate) fn to_json<T: Serialize>(value: T) -> Result<Value> {
    serde_json::to_value(value).map_err(Error::internal)
}

pub(crate) fn parse_id<I: FromStr>(ctx: &HookContext) -> Result<I> {
    let raw = ctx.id.as_deref().ok_or_else(|| Error::bad_request("An id is required"))?;
    raw.parse().map_err(|_| Error::bad_request(format!("Invalid id `{raw}`")))
}

/// Checks a custom method's name and wraps its closure.
pub(crate) fn custom_method<S, F, Fut, D, R>(name: &str, service: Arc<S>, f: F) -> Arc<dyn Target>
where
    S: Send + Sync + 'static,
    F: Fn(Arc<S>, D, Params) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<R>> + Send + 'static,
    D: DeserializeOwned + Send + 'static,
    R: Serialize + Send + 'static,
{
    assert!(matches!(Method::from(name), Method::Custom(_)), "`{name}` is a standard method name");
    assert!(
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
        "invalid method name `{name}`"
    );
    Arc::new(MethodTarget { service, f, _types: PhantomData })
}

pub(crate) struct ServiceTarget<S>(pub Arc<S>);

impl<S: Service> Target for ServiceTarget<S> {
    fn call<'a>(&'a self, ctx: &'a mut HookContext) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let service = &*self.0;
            let result = match ctx.method() {
                Method::Find => to_json(service.find(&ctx.params).await?)?,
                Method::Get => to_json(service.get(parse_id(ctx)?, &ctx.params).await?)?,
                Method::Create => to_json(service.create(ctx.data_as()?, &ctx.params).await?)?,
                Method::Patch => to_json(service.patch(parse_id(ctx)?, ctx.data_as()?, &ctx.params).await?)?,
                Method::Remove if ctx.id.is_none() => to_json(service.remove_without_id(&ctx.params).await?)?,
                Method::Remove => to_json(service.remove(parse_id(ctx)?, &ctx.params).await?)?,
                Method::Custom(_) => return Err(not_offered(ctx.method())),
            };
            ctx.result = Some(result);
            Ok(())
        })
    }
}

/// A custom method: a closure that gets the service, the deserialized data and
/// the params.
struct MethodTarget<S, F, D, R> {
    service: Arc<S>,
    f: F,
    _types: PhantomData<fn(D) -> R>,
}

impl<S, F, Fut, D, R> Target for MethodTarget<S, F, D, R>
where
    S: Send + Sync + 'static,
    F: Fn(Arc<S>, D, Params) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<R>> + Send + 'static,
    D: DeserializeOwned + Send + 'static,
    R: Serialize + Send + 'static,
{
    fn call<'a>(&'a self, ctx: &'a mut HookContext) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let data: D = ctx.data_as()?;
            let result = (self.f)(self.service.clone(), data, ctx.params.clone()).await?;
            ctx.result = Some(to_json(result)?);
            Ok(())
        })
    }
}
