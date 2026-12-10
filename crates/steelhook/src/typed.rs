use std::any::TypeId;
use std::fmt::Display;
use std::marker::PhantomData;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::app::{App, ServiceRef};
use crate::error::{Error, Result};
use crate::method::Method;
use crate::params::Params;
use crate::service::{Page, Service};

impl App {
    /// A typed handle to the service of type `S` mounted at `path`, for
    /// calls from server code with `S`'s own id, data and item types.
    ///
    /// Fails with a `500` (the message, for logs, names the problem) when
    /// nothing is mounted at `path` or the service there isn't an `S`.
    /// Endpoints have no service type and can't be called this way.
    ///
    /// Calls run the hooks like [`App::service`], so data and results go
    /// through JSON: `S::Create` and `S::Patch` must be `Serialize` and
    /// `S::Item` `DeserializeOwned` (each method states the bounds it needs),
    /// and a result that hooks have reshaped so that it no longer fits
    /// `S::Item` is a `500`. Custom methods have no typed form; call them
    /// through [`TypedService::untyped`].
    ///
    /// ```
    /// use steelhook::{App, Params, Result, Service};
    ///
    /// struct Numbers;
    ///
    /// impl Service for Numbers {
    ///     type Id = u32;
    ///     type Item = u32;
    ///     type Create = u32;
    ///     type Patch = u32;
    ///
    ///     async fn get(&self, id: u32, _params: &Params) -> Result<u32> {
    ///         Ok(id * 2)
    ///     }
    /// }
    ///
    /// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
    /// let app = App::builder().service("numbers", Numbers).build();
    /// let numbers = app.typed::<Numbers>("numbers").unwrap();
    /// assert_eq!(numbers.get(21, Params::internal()).await.unwrap(), 42);
    /// # });
    /// ```
    pub fn typed<S: Service>(&self, path: &str) -> Result<TypedService<S>> {
        let path = path.trim_matches('/');
        let mounted = self
            .inner
            .services
            .get(path)
            .ok_or_else(|| Error::internal(format!("no service is mounted at `{path}`")))?;
        match mounted.service_type {
            Some((id, _)) if id == TypeId::of::<S>() => {
                Ok(TypedService { inner: self.service(path), _service: PhantomData })
            }
            other => Err(Error::internal(format!(
                "the service at `{path}` is {}, not `{}`",
                other.map_or("an endpoint".to_owned(), |(_, name)| format!("`{name}`")),
                std::any::type_name::<S>()
            ))),
        }
    }
}

/// Calls one service with its own types. Calls go through JSON, so the
/// service's `Create` and `Patch` must be `Serialize` and its `Item`
/// `DeserializeOwned`. See [`App::typed`].
pub struct TypedService<S> {
    inner: ServiceRef,
    _service: PhantomData<fn() -> S>,
}

impl<S> Clone for TypedService<S> {
    fn clone(&self) -> Self {
        Self { inner: self.inner.clone(), _service: PhantomData }
    }
}

impl<S> std::fmt::Debug for TypedService<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TypedService").field("service", &std::any::type_name::<S>()).field("ref", &self.inner).finish()
    }
}

impl<S: Service> TypedService<S> {
    /// The JSON handle to the same service, for its custom methods.
    pub fn untyped(&self) -> &ServiceRef {
        &self.inner
    }

    pub async fn find(&self, params: Params) -> Result<Page<S::Item>>
    where
        S::Item: DeserializeOwned,
    {
        let value = self.inner.call(Method::Find, None, None, params).await?;
        self.decode(Method::Find, value)
    }

    pub async fn get(&self, id: S::Id, params: Params) -> Result<S::Item>
    where
        S::Id: Display,
        S::Item: DeserializeOwned,
    {
        let value = self.inner.call(Method::Get, Some(id.to_string()), None, params).await?;
        self.decode(Method::Get, value)
    }

    pub async fn create(&self, data: S::Create, params: Params) -> Result<S::Item>
    where
        S::Create: Serialize,
        S::Item: DeserializeOwned,
    {
        let value = self.inner.call(Method::Create, None, Some(encode(&data)?), params).await?;
        self.decode(Method::Create, value)
    }

    pub async fn patch(&self, id: S::Id, data: S::Patch, params: Params) -> Result<S::Item>
    where
        S::Id: Display,
        S::Patch: Serialize,
        S::Item: DeserializeOwned,
    {
        let value = self.inner.call(Method::Patch, Some(id.to_string()), Some(encode(&data)?), params).await?;
        self.decode(Method::Patch, value)
    }

    pub async fn remove(&self, id: S::Id, params: Params) -> Result<S::Item>
    where
        S::Id: Display,
        S::Item: DeserializeOwned,
    {
        let value = self.inner.call(Method::Remove, Some(id.to_string()), None, params).await?;
        self.decode(Method::Remove, value)
    }

    pub async fn remove_without_id(&self, params: Params) -> Result<S::Item>
    where
        S::Item: DeserializeOwned,
    {
        let value = self.inner.call(Method::Remove, None, None, params).await?;
        self.decode(Method::Remove, value)
    }

    fn decode<T: DeserializeOwned>(&self, method: Method, value: Value) -> Result<T> {
        serde_json::from_value(value).map_err(|e| {
            Error::internal(format!(
                "the result of `{}` on `{}` doesn't fit `{}`: {e}",
                method,
                self.inner.path(),
                std::any::type_name::<T>()
            ))
        })
    }
}

fn encode<T: Serialize>(data: &T) -> Result<Value> {
    serde_json::to_value(data).map_err(Error::internal)
}
