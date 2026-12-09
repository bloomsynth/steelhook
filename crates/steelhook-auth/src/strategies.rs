use std::future::Future;

use http::{HeaderMap, HeaderName};
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use steelhook::{Error, Params, Result};
use subtle::ConstantTimeEq;

use crate::authentication::{AuthRequest, AuthResult, Strategy};

/// Loads the entity (usually the user) a token's `sub` names.
pub trait EntityLoader: Send + Sync + 'static {
    type Entity: Serialize + Clone + Send + Sync + 'static;

    /// `401 Not Authenticated` or `404` when it no longer exists.
    fn load(&self, id: &str, params: &Params) -> impl Future<Output = Result<Self::Entity>> + Send;
}

/// For tokens that aren't tied to a stored entity.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoEntity;

impl EntityLoader for NoEntity {
    type Entity = ();

    async fn load(&self, _id: &str, _params: &Params) -> Result<()> {
        Ok(())
    }
}

/// A bearer token in the `Authorization` header (`Bearer <token>`, `JWT
/// <token>` or the bare token), or `{"strategy": "jwt", "accessToken": ...}`.
#[derive(Clone, Debug)]
pub struct JwtStrategy<L = NoEntity> {
    jwt: crate::Jwt,
    loader: Option<L>,
}

impl JwtStrategy<NoEntity> {
    /// Verifies tokens without loading an entity.
    pub fn new(jwt: crate::Jwt) -> Self {
        Self { jwt, loader: None }
    }
}

impl<L: EntityLoader> JwtStrategy<L> {
    /// Verifies tokens and loads the entity named by `sub` into the params.
    pub fn with_entity(jwt: crate::Jwt, loader: L) -> Self {
        Self { jwt, loader: Some(loader) }
    }
}

impl<L: EntityLoader> Strategy for JwtStrategy<L> {
    fn name(&self) -> &str {
        "jwt"
    }

    fn parse(&self, headers: &HeaderMap) -> Option<AuthRequest> {
        let value = headers.get(http::header::AUTHORIZATION)?.to_str().ok()?.trim();
        let token = match value.split_once(char::is_whitespace) {
            Some((scheme, token)) if scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("jwt") => {
                token.trim()
            }
            Some(_) => return None,
            None => value,
        };
        (!token.is_empty()).then(|| {
            Map::from_iter([("strategy".into(), Value::from("jwt")), ("accessToken".into(), Value::from(token))])
        })
    }

    async fn authenticate(&self, request: &AuthRequest, params: &Params) -> Result<AuthResult> {
        let token = request
            .get("accessToken")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::not_authenticated("No access token"))?;
        let payload = self.jwt.verify(token)?;
        let entity_id = payload.get("sub").and_then(Value::as_str).map(str::to_owned);
        let mut result = AuthResult {
            access_token: Some(token.to_owned()),
            entity_id: entity_id.clone(),
            payload: Some(payload),
            ..Default::default()
        };
        if let Some(loader) = &self.loader {
            let id = entity_id.ok_or_else(|| Error::not_authenticated("The token names no subject"))?;
            let entity = loader.load(&id, params).await?;
            result.entity = Some(serde_json::to_value(&entity).map_err(Error::internal)?);
            result.extensions.insert(entity);
        }
        Ok(result)
    }
}

/// Stored in `params` when a call is authenticated with an API key.
#[derive(Clone, Copy, Debug)]
pub struct ApiKey;

/// A key in a header (default `x-api-key`), checked in constant time against a
/// list of allowed keys.
#[derive(Clone)]
pub struct ApiKeyStrategy {
    header: HeaderName,
    hashes: Vec<[u8; 32]>,
}

impl std::fmt::Debug for ApiKeyStrategy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiKeyStrategy").field("header", &self.header).field("keys", &self.hashes.len()).finish()
    }
}

fn hash(key: &str) -> [u8; 32] {
    Sha256::digest(key.as_bytes()).into()
}

impl ApiKeyStrategy {
    /// Allows these keys; empty ones are ignored.
    pub fn new<K: AsRef<str>>(keys: impl IntoIterator<Item = K>) -> Self {
        let hashes = keys
            .into_iter()
            .map(|k| k.as_ref().trim().to_owned())
            .filter(|k| !k.is_empty())
            .map(|k| hash(&k))
            .collect();
        Self { header: HeaderName::from_static("x-api-key"), hashes }
    }

    /// Reads keys from a comma-separated list, such as an environment variable.
    pub fn from_list(list: &str) -> Self {
        Self::new(list.split(','))
    }

    pub fn header(mut self, header: HeaderName) -> Self {
        self.header = header;
        self
    }

    fn allows(&self, key: &str) -> bool {
        let candidate = hash(key);
        self.hashes.iter().fold(false, |found, allowed| found | bool::from(allowed.ct_eq(&candidate)))
    }
}

impl Strategy for ApiKeyStrategy {
    fn name(&self) -> &str {
        "apiKey"
    }

    fn parse(&self, headers: &HeaderMap) -> Option<AuthRequest> {
        let key = headers.get(&self.header)?.to_str().ok()?;
        (!key.is_empty())
            .then(|| Map::from_iter([("strategy".into(), Value::from("apiKey")), ("token".into(), Value::from(key))]))
    }

    async fn authenticate(&self, request: &AuthRequest, _params: &Params) -> Result<AuthResult> {
        let key = request.get("token").and_then(Value::as_str).unwrap_or_default();
        if key.is_empty() || !self.allows(key) {
            return Err(Error::not_authenticated("Invalid API key"));
        }
        let mut result = AuthResult::default();
        result.extensions.insert(ApiKey);
        Ok(result)
    }
}

/// An OAuth provider: who an access token belongs to, and the local entity
/// for that profile.
pub trait OAuthProvider: Send + Sync + 'static {
    type Entity: Serialize + Clone + Send + Sync + 'static;

    /// The strategy name, such as `google`.
    fn name(&self) -> &str;

    /// Asks the provider whose access token this is. Never trust a profile sent
    /// by the client.
    fn profile(&self, access_token: &str) -> impl Future<Output = Result<Value>> + Send;

    /// Finds or creates the entity for a profile; returns its id and the entity.
    fn entity(&self, profile: Value, params: &Params) -> impl Future<Output = Result<(String, Self::Entity)>> + Send;
}

/// Logs in with a provider's access token: `{"strategy": "<name>",
/// "accessToken": "..."}` (also accepts `access_token`). The login service
/// then issues a token for the entity.
#[derive(Clone, Debug)]
pub struct OAuthStrategy<P>(pub P);

impl<P: OAuthProvider> Strategy for OAuthStrategy<P> {
    fn name(&self) -> &str {
        self.0.name()
    }

    async fn authenticate(&self, request: &AuthRequest, params: &Params) -> Result<AuthResult> {
        let token = request
            .get("accessToken")
            .or_else(|| request.get("access_token"))
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::not_authenticated("No access token provided"))?;
        let profile = self.0.profile(token).await?;
        let (id, entity) = self.0.entity(profile, params).await?;
        let mut result = AuthResult {
            entity_id: Some(id),
            entity: Some(serde_json::to_value(&entity).map_err(Error::internal)?),
            ..Default::default()
        };
        result.extensions.insert(entity);
        Ok(result)
    }
}
