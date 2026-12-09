use std::future::Future;

use http::HeaderName;
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use steelhook::{Error, Params, Result};
use subtle::{Choice, ConditionallySelectable, ConstantTimeEq};

use crate::authentication::{AuthContext, AuthRequest, AuthResult, Strategy};
use crate::jwt::Claims;

/// Loads the entity (usually the user) a token's `sub` names.
pub trait EntityLoader: Send + Sync + 'static {
    type Entity: Serialize + Clone + Send + Sync + 'static;

    /// The entity with this id, given the token's verified claims (for
    /// example to refuse tokens issued before a password change). A `401` or
    /// `404` when it no longer exists.
    fn load(&self, id: &str, claims: &Claims, params: &Params) -> impl Future<Output = Result<Self::Entity>> + Send;
}

/// For tokens that aren't tied to a stored entity.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoEntity;

impl EntityLoader for NoEntity {
    type Entity = ();

    async fn load(&self, _id: &str, _claims: &Claims, _params: &Params) -> Result<()> {
        Ok(())
    }
}

/// A token issued by the app's [`Jwt`](crate::Jwt): from the `Authorization`
/// header (read by the [`AuthFormat`](crate::AuthFormat)), or
/// `{"strategy": "jwt", "accessToken": ...}`. Verified with the
/// [`Authentication`](crate::Authentication)'s own token settings and
/// checked against its [`Revocation`](crate::Revocation).
#[derive(Clone, Debug)]
pub struct JwtStrategy<L = NoEntity> {
    loader: Option<L>,
}

impl JwtStrategy<NoEntity> {
    /// Verifies tokens without loading an entity.
    pub fn new() -> Self {
        Self { loader: None }
    }
}

impl Default for JwtStrategy<NoEntity> {
    fn default() -> Self {
        Self::new()
    }
}

impl<L: EntityLoader> JwtStrategy<L> {
    /// Verifies tokens and loads the entity named by `sub` into the params.
    pub fn with_entity(loader: L) -> Self {
        Self { loader: Some(loader) }
    }
}

impl<L: EntityLoader> Strategy for JwtStrategy<L> {
    fn name(&self) -> &str {
        "jwt"
    }

    fn parse(&self, cx: &AuthContext<'_>) -> Option<AuthRequest> {
        let token = cx.auth().bearer_token(cx.params())?;
        Some(Map::from_iter([("strategy".into(), Value::from("jwt")), ("accessToken".into(), Value::from(token))]))
    }

    async fn authenticate(&self, request: &AuthRequest, cx: &AuthContext<'_>) -> Result<AuthResult> {
        let token = request
            .get("accessToken")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::not_authenticated("No access token"))?;
        let claims = cx.auth().verify_token(token).await?;
        let entity_id = claims.get("sub").and_then(Value::as_str).map(str::to_owned);
        let mut result = AuthResult::new();
        result.access_token = Some(token.to_owned());
        result.entity_id = entity_id.clone();
        if let Some(loader) = &self.loader {
            let id = entity_id.ok_or_else(|| Error::not_authenticated("The token names no subject"))?;
            let entity = loader.load(&id, &claims, cx.params()).await?;
            result.entity = Some(serde_json::to_value(&entity).map_err(Error::internal)?);
            result.extensions.insert(entity);
        }
        result.payload = Some(claims);
        Ok(result)
    }
}

/// Stored in `params` when a call is authenticated with an API key: which
/// key it was, for hooks and logs.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ApiKey {
    pub name: String,
}

/// A key in a header (default `x-api-key`), checked against named keys. Keys
/// are kept only as SHA-256 hashes, compared in constant time against all of
/// them, and never shown by `Debug`.
///
/// ```
/// use steelhook_auth::ApiKeyStrategy;
///
/// let keys = ApiKeyStrategy::new().key("billing", "a-long-random-key").key("reports", "another-long-key");
/// let from_env = ApiKeyStrategy::from_list("billing=a-long-random-key, reports=another-long-key").unwrap();
/// # let _ = (keys, from_env);
/// ```
#[derive(Clone)]
pub struct ApiKeyStrategy {
    header: HeaderName,
    keys: Vec<(String, [u8; 32])>,
}

impl std::fmt::Debug for ApiKeyStrategy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.keys.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("ApiKeyStrategy").field("header", &self.header).field("keys", &names).finish()
    }
}

fn hash(key: &str) -> [u8; 32] {
    Sha256::digest(key.as_bytes()).into()
}

impl Default for ApiKeyStrategy {
    fn default() -> Self {
        Self::new()
    }
}

impl ApiKeyStrategy {
    /// No keys yet; add them with [`ApiKeyStrategy::key`].
    pub fn new() -> Self {
        Self { header: HeaderName::from_static("x-api-key"), keys: Vec::new() }
    }

    /// Allows `key` under `name`. Panics on an empty name or key, a name used
    /// twice or a key added twice: those are configuration bugs.
    pub fn key(mut self, name: impl Into<String>, key: impl AsRef<str>) -> Self {
        let name = name.into();
        if let Err(problem) = self.add(name.clone(), key.as_ref()) {
            panic!("API key `{name}`: {problem}");
        }
        self
    }

    /// Reads `name=key` entries separated by commas, such as an environment
    /// variable. Entries are trimmed and empty ones skipped; the first `=`
    /// separates name and key. A malformed entry is an error that names its
    /// position (counting from 1), never the key.
    pub fn from_list(list: &str) -> Result<Self> {
        let mut strategy = Self::new();
        for (index, entry) in list.split(',').enumerate() {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let position = index + 1;
            let Some((name, key)) = entry.split_once('=') else {
                return Err(Error::general(format!("API key entry {position} is not `name=key`")));
            };
            strategy
                .add(name.trim().to_owned(), key.trim())
                .map_err(|problem| Error::general(format!("API key entry {position}: {problem}")))?;
        }
        Ok(strategy)
    }

    /// The header to read (default `x-api-key`).
    pub fn header(mut self, header: HeaderName) -> Self {
        self.header = header;
        self
    }

    fn add(&mut self, name: String, key: &str) -> std::result::Result<(), &'static str> {
        if name.is_empty() {
            return Err("the name is empty");
        }
        if key.is_empty() {
            return Err("the key is empty");
        }
        if self.keys.iter().any(|(n, _)| *n == name) {
            return Err("the name is used twice");
        }
        let hashed = hash(key);
        if self.keys.iter().any(|(_, h)| *h == hashed) {
            return Err("the same key is added twice");
        }
        self.keys.push((name, hashed));
        Ok(())
    }

    /// The name of the matching key. Looks at every key whatever matches, so
    /// the time taken doesn't tell which one did.
    fn find(&self, key: &str) -> Option<&str> {
        let candidate = hash(key);
        let mut found = Choice::from(0);
        let mut index = 0_u64;
        for (i, (_, allowed)) in self.keys.iter().enumerate() {
            let same = allowed.ct_eq(&candidate);
            index.conditional_assign(&(i as u64), same);
            found |= same;
        }
        bool::from(found).then(|| self.keys[index as usize].0.as_str())
    }
}

impl Strategy for ApiKeyStrategy {
    fn name(&self) -> &str {
        "apiKey"
    }

    fn parse(&self, cx: &AuthContext<'_>) -> Option<AuthRequest> {
        let key = cx.params().headers.get(&self.header)?.to_str().ok()?;
        (!key.is_empty())
            .then(|| Map::from_iter([("strategy".into(), Value::from("apiKey")), ("token".into(), Value::from(key))]))
    }

    async fn authenticate(&self, request: &AuthRequest, _cx: &AuthContext<'_>) -> Result<AuthResult> {
        let key = request.get("token").and_then(Value::as_str).unwrap_or_default();
        let name = (!key.is_empty()).then(|| self.find(key)).flatten();
        let name = name.ok_or_else(|| Error::not_authenticated("Invalid API key"))?;
        Ok(AuthResult::new().extension(ApiKey { name: name.to_owned() }))
    }
}

/// What a provider says about an access token: the client id it was issued
/// to and the user's profile.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct TokenInfo {
    /// The client id the token was issued to (for example `aud` or `azp` in
    /// the provider's token info).
    pub audience: String,
    pub profile: Value,
}

impl TokenInfo {
    pub fn new(audience: impl Into<String>, profile: Value) -> Self {
        Self { audience: audience.into(), profile }
    }
}

/// An OAuth provider, for [`OAuthStrategy`].
pub trait OAuthProvider: Send + Sync + 'static {
    type Entity: Serialize + Clone + Send + Sync + 'static;

    /// The strategy name, such as the provider's name.
    fn name(&self) -> &str;

    /// This app's client ids at the provider. Tokens issued to any other
    /// client are refused.
    fn client_ids(&self) -> &[String];

    /// Asks the provider about an access token: who it was issued to and
    /// whose profile it is. Never trust what the client says about either.
    fn token_info(&self, access_token: &str) -> impl Future<Output = Result<TokenInfo>> + Send;

    /// Finds or creates the entity for a profile; returns its id and the entity.
    fn entity(&self, profile: Value, params: &Params) -> impl Future<Output = Result<(String, Self::Entity)>> + Send;
}

/// Exchanges a provider's access token for a token of this app:
/// `{"strategy": "<name>", "accessToken": "..."}`. The login service then
/// issues a token for the entity.
///
/// This is for clients that already hold a provider token (a mobile app that
/// signed in with the provider's SDK, say). It is not the redirect
/// (authorization code) flow, which an app runs itself.
///
/// A provider access token proves only that someone signed in to *some*
/// application. So the strategy checks the token was issued to one of this
/// app's [`client_ids`](OAuthProvider::client_ids); otherwise any other
/// application that received the user's token could log in here as them.
#[derive(Clone, Debug)]
pub struct OAuthStrategy<P>(P);

impl<P: OAuthProvider> OAuthStrategy<P> {
    /// Panics when the provider has no client ids.
    pub fn new(provider: P) -> Self {
        assert!(!provider.client_ids().is_empty(), "OAuth provider `{}` has no client ids", provider.name());
        Self(provider)
    }

    pub fn provider(&self) -> &P {
        &self.0
    }
}

impl<P: OAuthProvider> Strategy for OAuthStrategy<P> {
    fn name(&self) -> &str {
        self.0.name()
    }

    async fn authenticate(&self, request: &AuthRequest, cx: &AuthContext<'_>) -> Result<AuthResult> {
        let token = request
            .get("accessToken")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::not_authenticated("No access token provided"))?;
        let info = self.0.token_info(token).await?;
        if !self.0.client_ids().contains(&info.audience) {
            return Err(Error::not_authenticated("The token was issued to another application"));
        }
        let (id, entity) = self.0.entity(info.profile, cx.params()).await?;
        let json = serde_json::to_value(&entity).map_err(Error::internal)?;
        Ok(AuthResult::new().entity_id(id).entity(json).extension(entity))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_keys_have_names() {
        let keys = ApiKeyStrategy::new().key("one", "key-one").key("two", "key-two");
        assert_eq!(keys.find("key-two"), Some("two"));
        assert_eq!(keys.find("key-one"), Some("one"));
        assert_eq!(keys.find("key-three"), None);
        assert_eq!(ApiKeyStrategy::new().find("anything"), None);
        let debug = format!("{keys:?}");
        assert!(debug.contains("one") && !debug.contains("key-one"), "{debug}");
    }

    #[test]
    fn keys_from_a_list() {
        let keys = ApiKeyStrategy::from_list(" one = key=with=equals , two=key-two,").unwrap();
        assert_eq!(keys.find("key=with=equals"), Some("one"), "the first `=` separates");
        assert_eq!(keys.find("key-two"), Some("two"));
        for (list, message) in [
            ("one=a,secret-without-name", "API key entry 2 is not `name=key`"),
            ("=secret-key", "API key entry 1: the name is empty"),
            ("one=", "API key entry 1: the key is empty"),
            ("one=a,one=b", "API key entry 2: the name is used twice"),
            ("one=same-key,two=same-key", "API key entry 2: the same key is added twice"),
        ] {
            let err = ApiKeyStrategy::from_list(list).unwrap_err();
            assert_eq!(err.message(), message, "{list}");
            assert!(!err.message().contains("secret") && !err.message().contains("same-key"));
        }
    }

    #[test]
    #[should_panic(expected = "API key `one`: the name is used twice")]
    fn duplicate_names_panic() {
        let _ = ApiKeyStrategy::new().key("one", "a").key("one", "b");
    }

    #[test]
    #[should_panic(expected = "the key is empty")]
    fn empty_keys_panic() {
        let _ = ApiKeyStrategy::new().key("one", "");
    }
}
