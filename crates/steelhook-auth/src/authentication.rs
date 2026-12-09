use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use futures::future::BoxFuture;
use http::{Extensions, HeaderMap};
use serde_json::{Map, Value, json};
use steelhook::{Error, Hook, HookContext, Params, Result, Service};

use crate::jwt::{Claims, Jwt};

/// What a client sends to authenticate: `{"strategy": "...", ...}`.
pub type AuthRequest = Map<String, Value>;

/// The outcome of a strategy.
#[derive(Debug, Default)]
pub struct AuthResult {
    pub strategy: String,
    /// The token the caller sent, for the JWT strategy.
    pub access_token: Option<String>,
    /// The verified claims, for the JWT strategy.
    pub payload: Option<Claims>,
    /// The id of the authenticated entity; issued tokens use it as `sub`.
    pub entity_id: Option<String>,
    /// The entity as JSON, returned when logging in.
    pub entity: Option<Value>,
    /// Typed values for `params` (for example the user record).
    pub extensions: Extensions,
}

/// Turns a request into an [`AuthResult`].
pub trait Strategy: Send + Sync + 'static {
    fn name(&self) -> &str;

    /// Reads an [`AuthRequest`] from request headers, for strategies used by
    /// [`AuthenticateHook`]. `None` when the headers have nothing for it.
    fn parse(&self, headers: &HeaderMap) -> Option<AuthRequest> {
        let _ = headers;
        None
    }

    fn authenticate(&self, request: &AuthRequest, params: &Params) -> impl Future<Output = Result<AuthResult>> + Send;
}

trait DynStrategy: Send + Sync {
    fn parse(&self, headers: &HeaderMap) -> Option<AuthRequest>;
    fn authenticate<'a>(&'a self, request: &'a AuthRequest, params: &'a Params) -> BoxFuture<'a, Result<AuthResult>>;
}

impl<S: Strategy> DynStrategy for S {
    fn parse(&self, headers: &HeaderMap) -> Option<AuthRequest> {
        Strategy::parse(self, headers)
    }
    fn authenticate<'a>(&'a self, request: &'a AuthRequest, params: &'a Params) -> BoxFuture<'a, Result<AuthResult>> {
        Box::pin(Strategy::authenticate(self, request, params))
    }
}

/// Stored in `params` once a call is authenticated.
#[derive(Clone, Debug)]
pub struct Authenticated {
    pub strategy: String,
    pub payload: Option<Claims>,
    pub entity_id: Option<String>,
}

/// An explicit [`AuthRequest`] for an internal call, which is otherwise not
/// authenticated: `params.insert(Authenticate(request))`.
#[derive(Clone, Debug)]
pub struct Authenticate(pub AuthRequest);

struct Inner {
    jwt: Jwt,
    strategies: HashMap<String, Arc<dyn DynStrategy>>,
    entity_key: String,
}

/// The token settings and strategies of an app. Cheap to clone.
#[derive(Clone)]
pub struct Authentication {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Authentication {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Authentication")
            .field("jwt", &self.inner.jwt)
            .field("strategies", &self.inner.strategies.keys().collect::<Vec<_>>())
            .field("entity_key", &self.inner.entity_key)
            .finish()
    }
}

impl Authentication {
    pub fn new(jwt: Jwt) -> Self {
        Self { inner: Arc::new(Inner { jwt, strategies: HashMap::new(), entity_key: "user".into() }) }
    }

    /// Adds a strategy under its name.
    pub fn strategy(self, strategy: impl Strategy) -> Self {
        self.edit(|inner| {
            inner.strategies.insert(Strategy::name(&strategy).to_owned(), Arc::new(strategy));
        })
    }

    /// The key of the entity in login responses (default `user`).
    pub fn entity_key(self, key: impl Into<String>) -> Self {
        self.edit(|inner| inner.entity_key = key.into())
    }

    fn edit(self, f: impl FnOnce(&mut Inner)) -> Self {
        let mut inner =
            Arc::try_unwrap(self.inner).unwrap_or_else(|_| panic!("configure Authentication before cloning it"));
        f(&mut inner);
        Self { inner: Arc::new(inner) }
    }

    pub fn jwt(&self) -> &Jwt {
        &self.inner.jwt
    }

    /// Runs the strategy the request names, if it is one of `allowed`.
    pub async fn authenticate(&self, request: &AuthRequest, params: &Params, allowed: &[&str]) -> Result<AuthResult> {
        let name = request.get("strategy").and_then(Value::as_str).unwrap_or_default();
        if !allowed.contains(&name) {
            return Err(Error::not_authenticated(if name.is_empty() {
                "No authentication strategy given".to_owned()
            } else {
                format!("Authentication strategy `{name}` is not allowed")
            }));
        }
        let strategy =
            self.inner.strategies.get(name).ok_or_else(|| {
                Error::not_authenticated(format!("Authentication strategy `{name}` is not registered"))
            })?;
        let mut result = strategy.authenticate(request, params).await?;
        result.strategy = name.to_owned();
        Ok(result)
    }

    /// A before hook that requires one of `strategies`.
    pub fn hook(&self, strategies: &[&str]) -> AuthenticateHook {
        for name in strategies {
            assert!(self.inner.strategies.contains_key(*name), "authentication strategy `{name}` is not registered");
        }
        AuthenticateHook { auth: self.clone(), strategies: strategies.iter().map(|s| s.to_string()).collect() }
    }

    /// The login service, to mount at `authentication`.
    pub fn service(&self, strategies: &[&str]) -> AuthenticationService {
        for name in strategies {
            assert!(self.inner.strategies.contains_key(*name), "authentication strategy `{name}` is not registered");
        }
        AuthenticationService { auth: self.clone(), strategies: strategies.iter().map(|s| s.to_string()).collect() }
    }

    fn parse(&self, headers: &HeaderMap, allowed: &[String]) -> Option<AuthRequest> {
        allowed.iter().filter_map(|name| self.inner.strategies.get(name)).find_map(|s| s.parse(headers))
    }
}

/// Requires an authenticated caller. External calls must carry credentials
/// for one of its strategies; internal calls pass unless they carry an
/// [`Authenticate`] request. On success the params hold [`Authenticated`] and
/// whatever the strategy added (such as the user record).
#[derive(Clone, Debug)]
pub struct AuthenticateHook {
    auth: Authentication,
    strategies: Vec<String>,
}

impl Hook for AuthenticateHook {
    async fn run(&self, ctx: &mut HookContext) -> Result<()> {
        if ctx.params.get::<Authenticated>().is_some() {
            return Ok(());
        }
        let request = match ctx.params.get::<Authenticate>() {
            Some(Authenticate(request)) => request.clone(),
            None if !ctx.params.is_external() => return Ok(()),
            None => self
                .auth
                .parse(&ctx.params.headers, &self.strategies)
                .ok_or_else(|| Error::not_authenticated("Not authenticated"))?,
        };
        let allowed: Vec<&str> = self.strategies.iter().map(String::as_str).collect();
        let result = self.auth.authenticate(&request, &ctx.params, &allowed).await?;
        ctx.params.extensions.extend(result.extensions);
        ctx.params.insert(Authenticated {
            strategy: result.strategy,
            payload: result.payload,
            entity_id: result.entity_id,
        });
        Ok(())
    }
}

/// Logging in and out.
///
/// `create` with `{"strategy": ..., ...}` answers
/// `{"accessToken", "authentication": {"strategy", "accessToken", "payload"}, "<entity key>": entity}`.
/// A JWT login returns the same token; other strategies get a new one.
/// `remove` checks the token (the id, or the `Authorization` header) and
/// answers the same shape; tokens are stateless, so the client drops it.
#[derive(Clone, Debug)]
pub struct AuthenticationService {
    auth: Authentication,
    strategies: Vec<String>,
}

impl AuthenticationService {
    fn response(&self, result: AuthResult) -> Result<Value> {
        let (token, payload) = match result.access_token {
            Some(token) => (token, result.payload),
            None => {
                let token = self.auth.jwt().issue(result.entity_id.as_deref(), Map::new())?;
                let payload = self.auth.jwt().verify(&token)?;
                (token, Some(payload))
            }
        };
        let mut body = json!({
            "accessToken": token,
            "authentication": { "strategy": result.strategy, "accessToken": token, "payload": payload },
        });
        if let Some(entity) = result.entity {
            body[self.auth.inner.entity_key.as_str()] = entity;
        }
        Ok(body)
    }
}

impl Service for AuthenticationService {
    type Id = String;
    type Item = Value;
    type List = Value;
    type Create = AuthRequest;
    type Patch = Value;

    async fn create(&self, data: AuthRequest, params: &Params) -> Result<Value> {
        let allowed: Vec<&str> = self.strategies.iter().map(String::as_str).collect();
        let result = self.auth.authenticate(&data, params, &allowed).await?;
        self.response(result)
    }

    async fn remove(&self, id: String, params: &Params) -> Result<Value> {
        let token = match id.as_str() {
            "" | "null" => params
                .header("authorization")
                .map(|h| h.strip_prefix("Bearer ").unwrap_or(h).trim().to_owned())
                .ok_or_else(|| Error::not_authenticated("Not authenticated"))?,
            _ => id,
        };
        let payload = self.auth.jwt().verify(&token)?;
        Ok(json!({
            "accessToken": token,
            "authentication": { "strategy": "jwt", "accessToken": token, "payload": payload },
        }))
    }
}
