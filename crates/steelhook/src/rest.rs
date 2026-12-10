//! The REST transport: an axum router for an [`App`].
//!
//! | Request                    | Method                     |
//! |----------------------------|----------------------------|
//! | `GET /<path>`              | `find`                     |
//! | `GET /<path>/<id>`         | `get`                      |
//! | `POST /<path>`             | `create`                   |
//! | `POST /<path>/<name>`      | custom method `name`       |
//! | `PATCH /<path>/<id>`       | `patch`                    |
//! | `DELETE /<path>/<id>`      | `remove`                   |
//!
//! A [`Format`] decides how queries are read and how results and errors are
//! written, and can name a header that turns `POST /<path>` into a custom
//! method call.

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Path, Request};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, get, post};
use http::StatusCode;
use http::header::{CONTENT_TYPE, HeaderName, HeaderValue};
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
            ctx.status.unwrap_or(if ctx.method == Method::Create { StatusCode::CREATED } else { StatusCode::OK });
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

impl App {
    /// An axum router with every service mounted. Add middleware with
    /// `Router::layer` and merge it into a larger router as needed.
    pub fn router(&self) -> Router {
        let mut router = Router::new();
        for path in self.paths() {
            let collection = format!("/{path}");
            let item = format!("/{path}/{{id}}");
            router = router.route(&collection, self.collection_routes(path)).route(&item, self.item_routes(path));
        }
        router
    }

    fn collection_routes(&self, path: &str) -> MethodRouter {
        let (find_app, find_path) = (self.clone(), path.to_owned());
        let (post_app, post_path) = (self.clone(), path.to_owned());
        get(move |req: Request| async move { find_app.handle(find_path, Method::Find, None, req).await }).post(
            move |req: Request| async move {
                let method = post_app.custom_method_from_header(&req).unwrap_or(Method::Create);
                post_app.handle(post_path, method, None, req).await
            },
        )
    }

    fn item_routes(&self, path: &str) -> MethodRouter {
        let route = |method: Method| {
            let (app, path) = (self.clone(), path.to_owned());
            move |Path(id): Path<String>, req: Request| async move { app.handle(path, method, Some(id), req).await }
        };
        let (app, custom_path) = (self.clone(), path.to_owned());
        get(route(Method::Get)).patch(route(Method::Patch)).delete(route(Method::Remove)).merge(post(
            move |Path(name): Path<String>, req: Request| async move {
                app.handle(custom_path, Method::custom(name), None, req).await
            },
        ))
    }

    fn custom_method_from_header(&self, req: &Request) -> Option<Method> {
        let header = self.inner.format.method_header()?;
        let name = req.headers().get(header)?.to_str().ok()?.trim();
        (!name.is_empty()).then(|| Method::custom(name.to_owned()))
    }

    async fn handle(&self, path: String, method: Method, id: Option<String>, req: Request) -> Response {
        let format = self.inner.format.clone();
        let ctx = match self.read_request(path, method, id, req).await {
            Ok(ctx) => ctx,
            Err(error) => return format.error(&error),
        };
        let mut ctx = self.execute(ctx).await;
        let mut response = match ctx.error.take() {
            Some(error) => {
                if error.is_server_error() {
                    tracing::error!(path = %ctx.path, method = %ctx.method, error = ?error, "service call failed");
                }
                format.error(&error)
            }
            None => format.success(&mut ctx),
        };
        response.headers_mut().extend(ctx.response_headers.drain().filter_map(|(k, v)| k.map(|k| (k, v))));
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
        let query = self.inner.format.parse_query(parts.uri.query().unwrap_or(""))?;
        let data = read_body(body, self.inner.body_limit).await?;
        let params = Params { provider: Provider::Rest, query, headers: parts.headers, extensions: parts.extensions };
        let mut ctx = HookContext::new(self.clone(), path, method, params);
        ctx.id = id;
        ctx.data = data;
        Ok(ctx)
    }
}

async fn read_body(body: Body, limit: usize) -> Result<Option<Value>> {
    let bytes = to_bytes(body, limit)
        .await
        .map_err(|_| Error::payload_too_large(format!("The request body is larger than {limit} bytes")))?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    serde_json::from_slice(&bytes).map(Some).map_err(|e| Error::bad_request(format!("Invalid JSON: {e}")))
}
