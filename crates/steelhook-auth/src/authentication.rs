use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use futures::future::BoxFuture;
use http::Extensions;
use serde_json::{Map, Value, json};
use steelhook::{Error, Hook, HookContext, Params, Result, Service};

use crate::jwt::{Claims, Jwt, TokenError};

/// What a client sends to authenticate: `{"strategy": "...", ...}`.
pub type AuthRequest = Map<String, Value>;

/// The outcome of a strategy. Start from [`AuthResult::new`] and set what the
/// strategy knows.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct AuthResult {
    /// The strategy's name; set by [`Authentication::authenticate`].
    pub strategy: String,
    /// The token the caller sent, for the JWT strategy. A login answers with
    /// it instead of issuing a new one.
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

impl AuthResult {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the entity's id.
    pub fn entity_id(mut self, id: impl Into<String>) -> Self {
        self.entity_id = Some(id.into());
        self
    }

    /// Sets the entity returned when logging in.
    pub fn entity(mut self, entity: Value) -> Self {
        self.entity = Some(entity);
        self
    }

    /// Adds a typed value for `params`.
    pub fn extension<T: Clone + Send + Sync + 'static>(mut self, value: T) -> Self {
        self.extensions.insert(value);
        self
    }
}

/// What a strategy can see: the [`Authentication`] it runs in (its token
/// settings, format and revocation) and the call's params (headers included).
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct AuthContext<'a> {
    auth: &'a Authentication,
    params: &'a Params,
}

impl<'a> AuthContext<'a> {
    pub fn auth(&self) -> &'a Authentication {
        self.auth
    }

    pub fn params(&self) -> &'a Params {
        self.params
    }
}

/// Turns a request into an [`AuthResult`].
pub trait Strategy: Send + Sync + 'static {
    fn name(&self) -> &str;

    /// Reads an [`AuthRequest`] from the call (usually its headers), for
    /// strategies used by [`AuthenticateHook`]. `None` when there is nothing
    /// for it.
    fn parse(&self, cx: &AuthContext<'_>) -> Option<AuthRequest> {
        let _ = cx;
        None
    }

    fn authenticate(
        &self,
        request: &AuthRequest,
        cx: &AuthContext<'_>,
    ) -> impl Future<Output = Result<AuthResult>> + Send;
}

trait DynStrategy: Send + Sync {
    fn parse(&self, cx: &AuthContext<'_>) -> Option<AuthRequest>;
    fn authenticate<'a>(
        &'a self,
        request: &'a AuthRequest,
        cx: &'a AuthContext<'_>,
    ) -> BoxFuture<'a, Result<AuthResult>>;
}

impl<S: Strategy> DynStrategy for S {
    fn parse(&self, cx: &AuthContext<'_>) -> Option<AuthRequest> {
        Strategy::parse(self, cx)
    }
    fn authenticate<'a>(
        &'a self,
        request: &'a AuthRequest,
        cx: &'a AuthContext<'_>,
    ) -> BoxFuture<'a, Result<AuthResult>> {
        Box::pin(Strategy::authenticate(self, request, cx))
    }
}

/// The body of a login or logout response, for [`AuthFormat::response`].
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Login<'a> {
    pub strategy: &'a str,
    pub access_token: &'a str,
    pub payload: Option<&'a Claims>,
    /// Where the entity goes in the default body (default `user`).
    pub entity_key: &'a str,
    pub entity: Option<&'a Value>,
}

/// The wire format of authentication: how the `Authorization` header is read,
/// what login and logout answer, and how token failures are reported.
/// Implement it for another format and set it with
/// [`AuthenticationBuilder::format`]; each method has a default, so override
/// only what differs.
pub trait AuthFormat: Send + Sync + 'static {
    /// The token in an `Authorization` header value. By default only
    /// `Bearer <token>` (the scheme in any case), with a token that has no
    /// whitespace.
    fn bearer_token<'a>(&self, authorization: &'a str) -> Option<&'a str> {
        let (scheme, rest) = authorization.split_once(' ')?;
        let token = rest.trim_start_matches(' ');
        (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() && !token.contains(char::is_whitespace))
            .then_some(token)
    }

    /// The body of login and logout responses. By default
    /// `{"accessToken", "authentication": {"strategy", "accessToken", "payload"}, "<entity key>": entity}`.
    fn response(&self, login: &Login<'_>) -> Value {
        let mut body = json!({
            "accessToken": login.access_token,
            "authentication": { "strategy": login.strategy, "accessToken": login.access_token, "payload": login.payload },
        });
        if let Some(entity) = login.entity {
            body[login.entity_key] = entity.clone();
        }
        body
    }

    /// The error for a refused token. By default a `401` with the error's
    /// message.
    fn token_error(&self, error: TokenError) -> Error {
        error.into()
    }
}

/// The default [`AuthFormat`].
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultAuthFormat;

impl AuthFormat for DefaultAuthFormat {}

/// Remembers revoked tokens, so logging out ends a token before it expires.
///
/// Issued tokens carry `jti` (a unique id) and `exp`, so a store keeps each
/// revoked `jti` until its `exp` and can forget it then. Without a
/// `Revocation`, logging out only confirms the token, and the client drops
/// it.
pub trait Revocation: Send + Sync + 'static {
    fn is_revoked(&self, claims: &Claims) -> impl Future<Output = Result<bool>> + Send;
    fn revoke(&self, claims: &Claims) -> impl Future<Output = Result<()>> + Send;
}

trait DynRevocation: Send + Sync {
    fn is_revoked<'a>(&'a self, claims: &'a Claims) -> BoxFuture<'a, Result<bool>>;
    fn revoke<'a>(&'a self, claims: &'a Claims) -> BoxFuture<'a, Result<()>>;
}

impl<R: Revocation> DynRevocation for R {
    fn is_revoked<'a>(&'a self, claims: &'a Claims) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Revocation::is_revoked(self, claims))
    }
    fn revoke<'a>(&'a self, claims: &'a Claims) -> BoxFuture<'a, Result<()>> {
        Box::pin(Revocation::revoke(self, claims))
    }
}

/// Stored in `params` once a call is authenticated.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Authenticated {
    pub strategy: String,
    pub payload: Option<Claims>,
    pub entity_id: Option<String>,
}

impl Authenticated {
    pub fn new(strategy: impl Into<String>) -> Self {
        Self { strategy: strategy.into(), payload: None, entity_id: None }
    }
}

/// An explicit [`AuthRequest`] for an internal call, which is otherwise not
/// authenticated: `params.insert(Authenticate(request))`.
#[derive(Clone, Debug)]
pub struct Authenticate(pub AuthRequest);

struct Inner {
    jwt: Jwt,
    strategies: HashMap<String, Arc<dyn DynStrategy>>,
    entity_key: String,
    format: Arc<dyn AuthFormat>,
    revocation: Option<Arc<dyn DynRevocation>>,
}

/// The token settings, strategies, format and revocation of an app. Built
/// with [`Authentication::builder`]; immutable and cheap to clone.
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
            .field("revocation", &self.inner.revocation.is_some())
            .finish()
    }
}

/// Builds an [`Authentication`].
pub struct AuthenticationBuilder {
    inner: Inner,
}

impl std::fmt::Debug for AuthenticationBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthenticationBuilder")
            .field("strategies", &self.inner.strategies.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl AuthenticationBuilder {
    /// Adds a strategy under its name. Panics if the name is taken.
    pub fn strategy(mut self, strategy: impl Strategy) -> Self {
        let name = Strategy::name(&strategy).to_owned();
        assert!(!self.inner.strategies.contains_key(&name), "authentication strategy `{name}` is added twice");
        self.inner.strategies.insert(name, Arc::new(strategy));
        self
    }

    /// The key of the entity in login responses (default `user`).
    pub fn entity_key(mut self, key: impl Into<String>) -> Self {
        self.inner.entity_key = key.into();
        self
    }

    /// The wire format (default [`DefaultAuthFormat`]).
    pub fn format(mut self, format: impl AuthFormat) -> Self {
        self.inner.format = Arc::new(format);
        self
    }

    /// Where revoked tokens are kept. Without one, logout doesn't end tokens.
    pub fn revocation(mut self, revocation: impl Revocation) -> Self {
        self.inner.revocation = Some(Arc::new(revocation));
        self
    }

    pub fn build(self) -> Authentication {
        Authentication { inner: Arc::new(self.inner) }
    }
}

impl Authentication {
    /// Starts with `jwt` for issuing and verifying tokens, no strategies, the
    /// default format and no revocation.
    pub fn builder(jwt: Jwt) -> AuthenticationBuilder {
        AuthenticationBuilder {
            inner: Inner {
                jwt,
                strategies: HashMap::new(),
                entity_key: "user".into(),
                format: Arc::new(DefaultAuthFormat),
                revocation: None,
            },
        }
    }

    pub fn jwt(&self) -> &Jwt {
        &self.inner.jwt
    }

    pub fn format(&self) -> &dyn AuthFormat {
        &*self.inner.format
    }

    pub fn entity_key(&self) -> &str {
        &self.inner.entity_key
    }

    /// The token in the `Authorization` header of `params`, read through the
    /// format.
    pub fn bearer_token<'a>(&self, params: &'a Params) -> Option<&'a str> {
        self.format().bearer_token(params.header("authorization")?)
    }

    /// Verifies a token and checks it isn't revoked; failures go through
    /// [`AuthFormat::token_error`].
    pub async fn verify_token(&self, token: &str) -> Result<Claims> {
        let claims = self.jwt().verify(token).map_err(|e| self.format().token_error(e))?;
        if let Some(revocation) = &self.inner.revocation
            && revocation.is_revoked(&claims).await?
        {
            return Err(self.format().token_error(TokenError::Revoked));
        }
        Ok(claims)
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
        let cx = AuthContext { auth: self, params };
        let mut result = strategy.authenticate(request, &cx).await?;
        result.strategy = name.to_owned();
        Ok(result)
    }

    /// A before hook that requires one of `strategies`. Panics on an empty
    /// list and on a strategy that isn't registered.
    ///
    /// When a call carries credentials for several of them, the first
    /// strategy in `strategies` that finds credentials decides, and its
    /// failure is final: a bad API key is a 401 even next to a valid token.
    pub fn hook(&self, strategies: &[&str]) -> AuthenticateHook {
        assert!(!strategies.is_empty(), "a hook needs at least one strategy");
        AuthenticateHook { auth: self.clone(), strategies: self.known(strategies) }
    }

    /// The login service, to mount at `authentication`. Panics on a strategy
    /// that isn't registered.
    ///
    /// List only strategies that identify an entity: one that names none
    /// (such as API keys) would be given a token without a `sub`. An empty
    /// list is allowed and gives a service that only logs out, for apps that
    /// issue tokens elsewhere.
    pub fn service(&self, strategies: &[&str]) -> AuthenticationService {
        AuthenticationService { auth: self.clone(), strategies: self.known(strategies) }
    }

    fn known(&self, strategies: &[&str]) -> Vec<String> {
        for name in strategies {
            assert!(self.inner.strategies.contains_key(*name), "authentication strategy `{name}` is not registered");
        }
        strategies.iter().map(|s| s.to_string()).collect()
    }

    fn parse(&self, params: &Params, allowed: &[String]) -> Option<AuthRequest> {
        let cx = AuthContext { auth: self, params };
        allowed.iter().filter_map(|name| self.inner.strategies.get(name)).find_map(|s| s.parse(&cx))
    }

    async fn revoke(&self, claims: &Claims) -> Result<()> {
        match &self.inner.revocation {
            Some(revocation) => revocation.revoke(claims).await,
            None => Ok(()),
        }
    }
}

/// Requires a caller authenticated by one of its strategies.
///
/// A call already authenticated by one of them (by an earlier hook, or with
/// params passed on from such a call) passes. A call whose params carry an
/// [`Authenticate`] request (only server code inserts one) is authenticated
/// with it. Otherwise external calls must carry credentials for one of them,
/// and the hook authenticates with them even if another strategy
/// authenticated the call before, while internal calls pass. On success the
/// params
/// hold [`Authenticated`] and whatever the strategy added (such as the user
/// record).
#[derive(Clone, Debug)]
pub struct AuthenticateHook {
    auth: Authentication,
    strategies: Vec<String>,
}

impl Hook for AuthenticateHook {
    async fn run(&self, ctx: &mut HookContext) -> Result<()> {
        if ctx.params.get::<Authenticated>().is_some_and(|a| self.strategies.contains(&a.strategy)) {
            return Ok(());
        }
        let request = match ctx.params.get::<Authenticate>() {
            Some(Authenticate(request)) => request.clone(),
            None if !ctx.params.is_external() => return Ok(()),
            None => self
                .auth
                .parse(&ctx.params, &self.strategies)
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
/// `create` with `{"strategy": ..., ...}` logs in: a JWT login answers with
/// the same token, other strategies get a new one for their entity. `remove`
/// logs out (`DELETE /<path>`, or `DELETE /<path>/<id>` with the id ignored)
/// the `accessToken` of an [`Authenticate`] request when the params carry one
/// (only server code inserts it), and otherwise the token in the
/// `Authorization` header. It refuses a revoked token and revokes the token
/// when the [`Authentication`] has a [`Revocation`]. Both answer through
/// [`AuthFormat::response`].
///
/// Mount it with only strategies that identify an entity; see
/// [`Authentication::service`].
#[derive(Clone, Debug)]
pub struct AuthenticationService {
    auth: Authentication,
    strategies: Vec<String>,
}

impl AuthenticationService {
    fn response(&self, strategy: &str, token: &str, payload: Option<&Claims>, entity: Option<&Value>) -> Value {
        self.auth.format().response(&Login {
            strategy,
            access_token: token,
            payload,
            entity_key: self.auth.entity_key(),
            entity,
        })
    }
}

impl Service for AuthenticationService {
    type Id = String;
    type Item = Value;
    type Create = AuthRequest;
    type Patch = Value;

    async fn create(&self, data: AuthRequest, params: &Params) -> Result<Value> {
        let allowed: Vec<&str> = self.strategies.iter().map(String::as_str).collect();
        let result = self.auth.authenticate(&data, params, &allowed).await?;
        let (token, payload) = match result.access_token {
            Some(token) => (token, result.payload),
            None => {
                let token = self.auth.jwt().issue(result.entity_id.as_deref(), Map::new())?;
                let payload = self.auth.verify_token(&token).await?;
                (token, Some(payload))
            }
        };
        Ok(self.response(&result.strategy, &token, payload.as_ref(), result.entity.as_ref()))
    }

    async fn remove(&self, _id: String, params: &Params) -> Result<Value> {
        self.remove_without_id(params).await
    }

    async fn remove_without_id(&self, params: &Params) -> Result<Value> {
        let token = match params.get::<Authenticate>() {
            Some(Authenticate(request)) => request.get("accessToken").and_then(Value::as_str),
            None => self.auth.bearer_token(params),
        }
        .ok_or_else(|| Error::not_authenticated("Not authenticated"))?;
        let claims = self.auth.verify_token(token).await?;
        self.auth.revoke(&claims).await?;
        Ok(self.response("jwt", token, Some(&claims), None))
    }
}
