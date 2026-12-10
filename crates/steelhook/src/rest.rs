//! The REST transport: an axum router for an [`App`].
//!
//! | Request                    | Method                     |
//! |----------------------------|----------------------------|
//! | `GET /<path>`              | `find`                     |
//! | `GET /<path>/<id>`         | `get`                      |
//! | `POST /<path>`             | `create`                   |
//! | `POST /<path>/<name>`      | custom method `name`       |
//! | `PATCH /<path>/<id>`       | `patch`                    |
//! | `DELETE /<path>`           | `remove` without an id     |
//! | `DELETE /<path>/<id>`      | `remove`                   |
//!
//! A [`Format`] decides how queries are read and how results and errors are
//! written, and can name a header that turns `POST /<path>` into a custom
//! method call.
//!
//! Only `POST` and `PATCH` read a body. A body that isn't empty must be sent
//! as `application/json` (or `application/<something>+json`), otherwise the
//! answer is `415 Unsupported Media Type`; this keeps browsers from sending
//! JSON cross-origin as a "simple" request without a CORS preflight. Other
//! HTTP methods on a service's paths answer `405 Method Not Allowed` through
//! the format, with an `Allow` header.

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Path, Request};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, get, post};
use futures::future::BoxFuture;
use http::header::{CONTENT_TYPE, HeaderName, HeaderValue};
use http::{HeaderMap, StatusCode};
use serde_json::Value;

use crate::app::App;
use crate::error::{Error, Result};
use crate::hooks::HookContext;
use crate::method::Method;
use crate::params::{Params, Provider};
use crate::query::parse_query_string;

/// How REST requests are read and responses written.
pub trait Format: Send + Sync + 'static {
    /// A header whose value names a custom method on `POST /<path>`.
    fn method_header(&self) -> Option<&HeaderName> {
        None
    }

    /// Turns the URL query string into `params.query`.
    fn parse_query(&self, raw: &str) -> Result<Value> {
        parse_query_string(raw)
    }

    /// The response for a successful call. By default the result as JSON, with
    /// `201 Created` for `create` and `ctx.status` when a hook set one.
    fn success(&self, ctx: &mut HookContext) -> Response {
        let status =
            ctx.status.unwrap_or(if *ctx.method() == Method::Create { StatusCode::CREATED } else { StatusCode::OK });
        let body = ctx.result.take().unwrap_or(Value::Null);
        json_response(status, &body)
    }

    /// The response for a failed call. By default [`Error::to_json`].
    fn error(&self, error: &Error) -> Response {
        json_response(error.status(), &error.to_json())
    }
}

/// SteelHook's own format.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultFormat;

impl Format for DefaultFormat {}

/// A JSON response.
pub fn json_response(status: StatusCode, body: &Value) -> Response {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"null".to_vec());
    (status, [(CONTENT_TYPE, HeaderValue::from_static("application/json"))], bytes).into_response()
}

/// The REST transport for an [`App`]: its format and body limit, and the
/// router built from them.
///
/// ```
/// use steelhook::rest::{DefaultFormat, Rest};
///
/// let app = steelhook::App::builder().build();
/// let rest = Rest::new(app).format(DefaultFormat).body_limit(64 * 1024);
/// let router = axum::Router::new().merge(rest.router()).fallback(rest.not_found_handler());
/// ```
#[derive(Clone)]
pub struct Rest {
    app: App,
    format: Arc<dyn Format>,
    body_limit: usize,
}

impl std::fmt::Debug for Rest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rest").field("app", &self.app).field("body_limit", &self.body_limit).finish()
    }
}

impl Rest {
    /// REST for `app` with [`DefaultFormat`] and a body limit of 2 MiB.
    pub fn new(app: App) -> Self {
        Self { app, format: Arc::new(DefaultFormat), body_limit: 2 * 1024 * 1024 }
    }

    /// The request and response format.
    pub fn format(mut self, format: impl Format) -> Self {
        self.format = Arc::new(format);
        self
    }

    /// Largest request body in bytes (default 2 MiB); larger ones get `413`.
    pub fn body_limit(mut self, bytes: usize) -> Self {
        self.body_limit = bytes;
        self
    }

    /// An axum router with every service mounted. Add middleware with
    /// `Router::layer` and merge it into a larger router as needed.
    ///
    /// The router has no fallback for unknown paths, so it can be merged into
    /// a router that has one (axum refuses to merge two routers that both
    /// have a fallback). See [`Rest::not_found_handler`] for a 404 in the
    /// format.
    pub fn router(&self) -> Router {
        let shared = Arc::new(self.clone());
        let mut router = Router::new();
        for path in self.app.paths() {
            let collection = format!("/{path}");
            let item = format!("/{path}/{{id}}");
            router =
                router.route(&collection, collection_routes(&shared, path)).route(&item, item_routes(&shared, path));
        }
        router
    }

    /// A handler for `Router::fallback` that answers `404 Not Found` through
    /// the [`Format`]. Not installed by [`Rest::router`]; add it to the
    /// outermost router, as in the example on [`Rest`].
    pub fn not_found_handler(
        &self,
    ) -> impl Fn(Request) -> BoxFuture<'static, Response> + Clone + Send + Sync + 'static {
        let format = self.format.clone();
        move |req: Request| {
            let error = Error::not_found("No such route");
            tracing::debug!(path = %req.uri().path(), method = %req.method(), status = 404, "unknown path");
            let response = format.error(&error);
            Box::pin(async move { response })
        }
    }

    /// The answer for an HTTP method a route doesn't have. axum adds the
    /// `Allow` header.
    fn method_not_allowed(&self) -> impl Fn(Request) -> BoxFuture<'static, Response> + Clone + Send + Sync + 'static {
        let format = self.format.clone();
        move |req: Request| {
            let error = Error::method_not_allowed(format!("`{}` is not supported here", req.method()));
            tracing::debug!(path = %req.uri().path(), method = %req.method(), status = 405, "unsupported HTTP method");
            let response = format.error(&error);
            Box::pin(async move { response })
        }
    }

    fn custom_method_from_header(&self, req: &Request) -> Option<Method> {
        let header = self.format.method_header()?;
        let name = req.headers().get(header)?.to_str().ok()?.trim();
        (!name.is_empty()).then(|| Method::custom(name.to_owned()))
    }

    async fn handle(&self, path: String, method: Method, id: Option<String>, req: Request) -> Response {
        let ctx = match self.read_request(path.clone(), method.clone(), id, req).await {
            Ok(ctx) => ctx,
            Err(error) => {
                log_error(&path, &method, &error);
                return self.format.error(&error);
            }
        };
        let mut ctx = self.app.execute(ctx).await;
        let mut response = match ctx.error.take() {
            Some(error) => {
                log_error(ctx.path(), ctx.method(), &error);
                self.format.error(&error)
            }
            None => self.format.success(&mut ctx),
        };
        // Headers set by hooks replace those of the format, and keep every
        // value (several `Set-Cookie`, for example).
        let extra = std::mem::take(&mut ctx.response_headers);
        let headers = response.headers_mut();
        for name in extra.keys() {
            headers.remove(name);
        }
        for (name, value) in &extra {
            headers.append(name.clone(), value.clone());
        }
        response
    }

    async fn read_request(
        &self,
        path: String,
        method: Method,
        id: Option<String>,
        req: Request,
    ) -> Result<HookContext> {
        let (parts, body) = req.into_parts();
        let query = self.format.parse_query(parts.uri.query().unwrap_or(""))?;
        let data = if parts.method == http::Method::POST || parts.method == http::Method::PATCH {
            read_body(&parts.headers, body, self.body_limit).await?
        } else {
            None
        };
        let mut params = Params::new(Provider::Rest);
        params.query = query;
        params.headers = parts.headers;
        params.extensions = parts.extensions;
        let mut ctx = HookContext::new(self.app.clone(), path, method, params);
        ctx.id = id;
        ctx.data = data;
        Ok(ctx)
    }
}

fn collection_routes(rest: &Arc<Rest>, path: &str) -> MethodRouter {
    let (find, find_path) = (rest.clone(), path.to_owned());
    let (post_rest, post_path) = (rest.clone(), path.to_owned());
    let (remove, remove_path) = (rest.clone(), path.to_owned());
    get(move |req: Request| async move { find.handle(find_path, Method::Find, None, req).await })
        .post(move |req: Request| async move {
            let method = post_rest.custom_method_from_header(&req).unwrap_or(Method::Create);
            post_rest.handle(post_path, method, None, req).await
        })
        .delete(move |req: Request| async move { remove.handle(remove_path, Method::Remove, None, req).await })
        .fallback(rest.method_not_allowed())
}

fn item_routes(rest: &Arc<Rest>, path: &str) -> MethodRouter {
    let route = |method: Method| {
        let (rest, path) = (rest.clone(), path.to_owned());
        move |Path(id): Path<String>, req: Request| async move { rest.handle(path, method, Some(id), req).await }
    };
    let (custom, custom_path) = (rest.clone(), path.to_owned());
    get(route(Method::Get))
        .patch(route(Method::Patch))
        .delete(route(Method::Remove))
        .merge(post(move |Path(name): Path<String>, req: Request| async move {
            custom.handle(custom_path, Method::custom(name), None, req).await
        }))
        .fallback(rest.method_not_allowed())
}

impl App {
    /// The REST router with the default format and body limit: a shortcut
    /// for `Rest::new(app.clone()).router()`. Use [`Rest`] to change them.
    pub fn router(&self) -> Router {
        Rest::new(self.clone()).router()
    }
}

/// Server errors at `error`; client errors at `debug`, to find the cause of a
/// 401 or a 409 when needed.
fn log_error(path: &str, method: &Method, error: &Error) {
    let status = error.status().as_u16();
    if error.is_server_error() {
        tracing::error!(path, method = %method, status, error = ?error, "service call failed");
    } else {
        tracing::debug!(path, method = %method, status, error = ?error, "service call refused");
    }
}

async fn read_body(headers: &HeaderMap, body: Body, limit: usize) -> Result<Option<Value>> {
    let bytes = to_bytes(body, limit)
        .await
        .map_err(|_| Error::payload_too_large(format!("The request body is larger than {limit} bytes")))?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    if !is_json(headers) {
        return Err(Error::unsupported_media_type("The request body must be sent as `application/json`"));
    }
    serde_json::from_slice(&bytes).map(Some).map_err(|e| Error::bad_request(format!("Invalid JSON: {e}")))
}

/// Whether the `Content-Type` is `application/json` or
/// `application/<something>+json`, with any parameters.
fn is_json(headers: &HeaderMap) -> bool {
    let Some(value) = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let essence = value.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let Some(subtype) = essence.strip_prefix("application/") else {
        return false;
    };
    subtype == "json" || subtype.strip_suffix("+json").is_some_and(|s| !s.is_empty() && !s.contains('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_content_types() {
        let check = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, HeaderValue::from_str(value).unwrap());
            is_json(&headers)
        };
        for ok in [
            "application/json",
            "Application/JSON",
            "application/json; charset=utf-8",
            "application/merge-patch+json",
            " application/vnd.api+json ;x=1",
        ] {
            assert!(check(ok), "{ok}");
        }
        for bad in [
            "text/plain",
            "application/x-www-form-urlencoded",
            "multipart/form-data",
            "application/+json",
            "application/jsonx",
            "text/json",
            "application/json5",
            "",
        ] {
            assert!(!check(bad), "{bad}");
        }
        assert!(!is_json(&HeaderMap::new()));
    }
}
