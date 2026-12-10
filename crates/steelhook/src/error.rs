use std::borrow::Cow;
use std::fmt;

use http::StatusCode;
use serde_json::{Map, Value, json};

/// The result type used across SteelHook.
pub type Result<T, E = Error> = std::result::Result<T, E>;

type Source = Box<dyn std::error::Error + Send + Sync + 'static>;

/// An error with an HTTP status, a stable name and a message for the client.
///
/// `data` and `errors` carry structured details (for example which fields
/// failed validation). The optional `source` is never sent to clients; it is
/// kept for logs.
pub struct Error(Box<Inner>);

struct Inner {
    status: StatusCode,
    name: Cow<'static, str>,
    message: String,
    data: Option<Value>,
    errors: Option<Value>,
    source: Option<Source>,
}

macro_rules! kinds {
    ($($(#[$doc:meta])* $fn:ident => $status:ident, $name:literal;)*) => {
        impl Error {
            $(
                $(#[$doc])*
                pub fn $fn(message: impl Into<String>) -> Self {
                    Self::new(StatusCode::$status, $name, message)
                }
            )*
        }
    };
}

kinds! {
    /// 400: the request is malformed or its data is invalid.
    bad_request => BAD_REQUEST, "BadRequest";
    /// 401: no valid credentials were given.
    not_authenticated => UNAUTHORIZED, "NotAuthenticated";
    /// 402
    payment_required => PAYMENT_REQUIRED, "PaymentRequired";
    /// 403: the caller is known but not allowed to do this.
    forbidden => FORBIDDEN, "Forbidden";
    /// 404
    not_found => NOT_FOUND, "NotFound";
    /// 405: the service does not offer this method.
    method_not_allowed => METHOD_NOT_ALLOWED, "MethodNotAllowed";
    /// 406
    not_acceptable => NOT_ACCEPTABLE, "NotAcceptable";
    /// 408
    timeout => REQUEST_TIMEOUT, "Timeout";
    /// 409: for example a duplicate unique key.
    conflict => CONFLICT, "Conflict";
    /// 410
    gone => GONE, "Gone";
    /// 411
    length_required => LENGTH_REQUIRED, "LengthRequired";
    /// 413
    payload_too_large => PAYLOAD_TOO_LARGE, "PayloadTooLarge";
    /// 415: the request body has a content type the server doesn't read.
    unsupported_media_type => UNSUPPORTED_MEDIA_TYPE, "UnsupportedMediaType";
    /// 422
    unprocessable => UNPROCESSABLE_ENTITY, "Unprocessable";
    /// 429
    too_many_requests => TOO_MANY_REQUESTS, "TooManyRequests";
    /// 500 with a message of your own. Prefer [`Error::internal`] for unexpected failures.
    general => INTERNAL_SERVER_ERROR, "InternalError";
    /// 501
    not_implemented => NOT_IMPLEMENTED, "NotImplemented";
    /// 502
    bad_gateway => BAD_GATEWAY, "BadGateway";
    /// 503
    unavailable => SERVICE_UNAVAILABLE, "Unavailable";
}

impl Error {
    /// An error with any status and name, such as `426 UpgradeRequired`.
    pub fn new(status: StatusCode, name: impl Into<Cow<'static, str>>, message: impl Into<String>) -> Self {
        Self(Box::new(Inner {
            status,
            name: name.into(),
            message: message.into(),
            data: None,
            errors: None,
            source: None,
        }))
    }

    /// An unexpected failure. Clients see only "Internal server error"; the
    /// source is kept for logs.
    pub fn internal(source: impl Into<Source>) -> Self {
        Self::general("Internal server error").with_source(source)
    }

    /// Structured details for the client.
    pub fn with_data(mut self, data: impl Into<Value>) -> Self {
        self.0.data = Some(data.into());
        self
    }

    /// Per-field errors for the client.
    pub fn with_errors(mut self, errors: impl Into<Value>) -> Self {
        self.0.errors = Some(errors.into());
        self
    }

    /// The underlying cause, for logs only.
    pub fn with_source(mut self, source: impl Into<Source>) -> Self {
        self.0.source = Some(source.into());
        self
    }

    pub fn status(&self) -> StatusCode {
        self.0.status
    }

    pub fn name(&self) -> &str {
        &self.0.name
    }

    pub fn message(&self) -> &str {
        &self.0.message
    }

    pub fn data(&self) -> Option<&Value> {
        self.0.data.as_ref()
    }

    pub fn errors(&self) -> Option<&Value> {
        self.0.errors.as_ref()
    }

    /// True for 5xx errors.
    pub fn is_server_error(&self) -> bool {
        self.0.status.is_server_error()
    }

    /// The body SteelHook's default format sends:
    /// `{ "name", "message", "status", "data"?, "errors"? }`.
    pub fn to_json(&self) -> Value {
        let mut body = Map::new();
        body.insert("name".into(), json!(self.0.name));
        body.insert("message".into(), json!(self.0.message));
        body.insert("status".into(), json!(self.0.status.as_u16()));
        if let Some(data) = &self.0.data {
            body.insert("data".into(), data.clone());
        }
        if let Some(errors) = &self.0.errors {
            body.insert("errors".into(), errors.clone());
        }
        Value::Object(body)
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Error")
            .field("status", &self.0.status.as_u16())
            .field("name", &self.0.name)
            .field("message", &self.0.message)
            .field("data", &self.0.data)
            .field("errors", &self.0.errors)
            .field("source", &self.0.source)
            .finish()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.0.name, self.0.message)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source.as_deref().map(|s| s as &(dyn std::error::Error + 'static))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_errors_hide_their_source() {
        let err = Error::internal(std::io::Error::other("disk on fire"));
        assert_eq!(err.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(err.message(), "Internal server error");
        assert!(!err.to_json().to_string().contains("disk on fire"));
        assert!(std::error::Error::source(&err).is_some());
    }

    #[test]
    fn json_body_has_optional_details() {
        let err = Error::bad_request("Invalid data").with_errors(json!({ "title": "required" }));
        assert_eq!(
            err.to_json(),
            json!({ "name": "BadRequest", "message": "Invalid data", "status": 400, "errors": { "title": "required" } })
        );
    }
}
