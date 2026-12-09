use http::{Extensions, HeaderMap};
use serde_json::{Map, Value};

use crate::app::App;
use crate::error::Result;
use crate::query::{Filter, ListQuery, QuerySpec};

/// Where a call came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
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
/// The scope is a list of server-made filters that restrict what the call
/// may touch, such as "only the caller's own records": see
/// [`Params::restrict`].
///
/// There is no `Default`: trusted params are spelled out with
/// [`Params::internal`].
///
/// ```compile_fail
/// let params = steelhook::Params::default();
/// ```
///
/// More fields may be added, so params are built with [`Params::new`],
/// [`Params::internal`] or [`Params::with_query`], not a struct literal:
///
/// ```compile_fail
/// use steelhook::{Params, Provider};
///
/// let params = Params {
///     provider: Provider::Rest,
///     query: serde_json::Value::Null,
///     headers: Default::default(),
///     extensions: Default::default(),
/// };
/// ```
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Params {
    pub provider: Provider,
    /// The raw query: for REST the parsed URL query string, a JSON object whose
    /// leaves are strings. Read it through [`Params::list_query`].
    pub query: Value,
    pub headers: HeaderMap,
    pub extensions: Extensions,
    scope: Vec<Filter>,
}

impl Params {
    /// Params for a call from `provider`, with an empty query, no headers and
    /// no extensions. Transports fill in the rest.
    pub fn new(provider: Provider) -> Self {
        Self {
            provider,
            query: Value::Object(Map::new()),
            headers: HeaderMap::new(),
            extensions: Extensions::new(),
            scope: Vec::new(),
        }
    }

    /// Params for a call made by server code, which hooks such as
    /// authentication may trust.
    pub fn internal() -> Self {
        Self::new(Provider::Internal)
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

    /// Restricts the call to what `filter` matches, on top of any earlier
    /// restriction. A hook uses it to scope a call, for example to the
    /// caller's own records:
    ///
    /// ```
    /// use steelhook::{Filter, Op, Params, QueryValue};
    ///
    /// let mut params = Params::internal();
    /// params.restrict(Filter::Condition { field: "ownerId".into(), op: Op::Eq, value: QueryValue::Id("u1".into()) });
    /// assert_eq!(params.scope().len(), 1);
    /// ```
    ///
    /// The scope is ANDed with the client's query in [`Params::list_query`]
    /// and isn't checked against the [`QuerySpec`]: the server wrote it, and
    /// nothing in the client query can remove or widen it. Database helpers
    /// such as `steelhook_mongodb::filter_document` apply it.
    ///
    /// Only `find` reads a [`ListQuery`]. A service that supports scoping
    /// must apply [`Params::scope`] to the lookups of `get`, `patch` and
    /// `remove` (and its custom methods) itself.
    ///
    /// The scope is part of the params: cloning them, or passing them on to
    /// another service, passes the restriction on too. That is on purpose: a
    /// dropped restriction would fail open, while an over-restricted nested
    /// call fails visibly. Use [`Params::without_scope`] for a nested call
    /// that must not be restricted.
    pub fn restrict(&mut self, filter: Filter) {
        self.scope.push(filter);
    }

    /// The restrictions added with [`Params::restrict`], all of which apply.
    pub fn scope(&self) -> &[Filter] {
        &self.scope
    }

    /// A copy of these params without the scope, for a nested call that is
    /// meant to see more than the caller.
    pub fn without_scope(&self) -> Self {
        Self { scope: Vec::new(), ..self.clone() }
    }

    /// Parses the query as a list query limited to what `spec` allows. The
    /// result carries the scope in [`ListQuery::scope`].
    pub fn list_query(&self, spec: &QuerySpec) -> Result<ListQuery> {
        let mut query = ListQuery::parse(&self.query, spec)?;
        query.scope = self.scope.clone();
        Ok(query)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::{FieldType, Op, QueryValue};
    use serde_json::json;

    fn owner(id: &str) -> Filter {
        Filter::Condition { field: "ownerId".into(), op: Op::Eq, value: QueryValue::Id(id.into()) }
    }

    #[test]
    fn scope_travels_with_the_params() {
        let mut params = Params::with_query(json!({ "status": "open", "ownerId": "someone-else" }));
        params.restrict(owner("me"));
        params.restrict(owner("also-me"));
        let spec = QuerySpec::new().field("status", FieldType::String).field("ownerId", FieldType::Id);
        let query = params.list_query(&spec).unwrap();
        assert_eq!(query.scope, [owner("me"), owner("also-me")]);
        assert_eq!(
            query.scoped_filter(),
            Filter::And(vec![owner("me"), owner("also-me"), query.filter.clone()]),
            "the client's own conditions are only ANDed on"
        );
        assert_eq!(params.clone().scope().len(), 2, "clones keep the scope");
        assert!(params.without_scope().scope().is_empty());
        assert_eq!(params.without_scope().query, params.query);
        assert!(ListQuery::parse(&params.query, &spec).unwrap().scope.is_empty());
    }

    #[test]
    fn the_scope_is_not_held_to_the_spec() {
        let mut params = Params::internal();
        params.restrict(owner("me"));
        let query = params.list_query(&QuerySpec::new()).unwrap();
        assert_eq!(query.scope, [owner("me")]);
    }
}
