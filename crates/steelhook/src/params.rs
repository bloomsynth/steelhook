use http::{Extensions, HeaderMap};
use serde_json::{Map, Value};

use crate::app::App;
use crate::error::Result;
use crate::query::{ListQuery, QuerySpec};

/// Where a call came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    /// An HTTP request through the REST transport.
    Rest,
    /// A call made by server code through [`App::service`].
    Internal,
}

/// Everything about a call apart from its id and data.
///
/// `extensions` is a type map for anything hooks add (the authenticated user,
/// a database session) and that services read back with [`Params::get`].
///
/// There is no `Default`: trusted params are spelled out with
/// [`Params::internal`].
///
/// ```compile_fail
/// let params = steelhook::Params::default();
/// ```
#[derive(Clone, Debug)]
pub struct Params {
    pub provider: Provider,
    /// The raw query: for REST the parsed URL query string, a JSON object whose
    /// leaves are strings. Read it through [`Params::list_query`].
    pub query: Value,
    pub headers: HeaderMap,
    pub extensions: Extensions,
}

impl Params {
    /// Params for a call made by server code, which hooks such as
    /// authentication may trust.
    pub fn internal() -> Self {
        Self {
            provider: Provider::Internal,
            query: Value::Object(Map::new()),
            headers: HeaderMap::new(),
            extensions: Extensions::new(),
        }
    }

    /// Params for a call made by server code with a query.
    pub fn with_query(query: Value) -> Self {
        Self { query, ..Self::internal() }
    }

    /// Whether the call came from outside the server.
    pub fn is_external(&self) -> bool {
        self.provider != Provider::Internal
    }

    /// A value a hook stored in `extensions`.
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.extensions.get::<T>()
    }

    /// Stores a value for later hooks and the service.
    pub fn insert<T: Clone + Send + Sync + 'static>(&mut self, value: T) -> Option<T> {
        self.extensions.insert(value)
    }

    /// A request header as a string.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// The app that is running this call, to call other services.
    pub fn app(&self) -> Option<&App> {
        self.get::<App>()
    }

    /// Parses the query as a list query limited to what `spec` allows.
    pub fn list_query(&self, spec: &QuerySpec) -> Result<ListQuery> {
        ListQuery::parse(&self.query, spec)
    }
}
