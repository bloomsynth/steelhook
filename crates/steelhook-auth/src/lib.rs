//! Authentication for SteelHook apps.
//!
//! - [`Jwt`] issues and verifies HMAC-signed tokens (HS256, HS384 or HS512)
//!   with a configurable audience, issuer, `typ` header and lifetime. Secrets
//!   must be at least as long as the hash output, `typ` is checked, and
//!   older secrets can be kept for verification while keys rotate. Failures
//!   are [`TokenError`]s.
//! - Strategies turn a request into an authenticated caller: [`JwtStrategy`]
//!   (a token issued by this app, with the entity loaded by an
//!   [`EntityLoader`]), [`ApiKeyStrategy`] (named keys in a header) and
//!   [`OAuthStrategy`] (exchanges a provider's access token, checking it was
//!   issued to this app, through an [`OAuthProvider`] you implement).
//! - [`Authentication`], built with [`Authentication::builder`], holds the
//!   token settings, the strategies, an [`AuthFormat`] (how the
//!   `Authorization` header is read and what login answers) and an optional
//!   [`Revocation`] store. It gives an [`AuthenticateHook`] for services and
//!   an [`AuthenticationService`] to mount at `authentication` for logging in
//!   and out.
//!
//! ```
//! use serde_json::{Value, json};
//! use steelhook::{App, Hooks, Params, Result, Service};
//! use steelhook_auth::{ApiKeyStrategy, Authenticate, Authenticated, Authentication, Jwt, JwtConfig, JwtStrategy};
//!
//! struct Notes;
//!
//! impl Service for Notes {
//!     type Id = String;
//!     type Item = Value;
//!     type Create = Value;
//!     type Patch = Value;
//!
//!     async fn create(&self, data: Value, params: &Params) -> Result<Value> {
//!         let by = params.get::<Authenticated>().map(|a| a.strategy.clone());
//!         Ok(json!({ "note": data, "by": by }))
//!     }
//! }
//!
//! # tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
//! let jwt = Jwt::new(JwtConfig::hs256("a-secret-of-at-least-thirty-two-bytes")).unwrap();
//! let auth = Authentication::builder(jwt)
//!     .strategy(JwtStrategy::new())
//!     .strategy(ApiKeyStrategy::new().key("ci", "a-long-random-api-key"))
//!     .build();
//!
//! let app = App::builder()
//!     .service("authentication", auth.service(&["jwt"]))
//!     .service_with("notes", Notes, |s| s.hooks(Hooks::new().before(auth.hook(&["jwt", "apiKey"]))))
//!     .build();
//!
//! // Over REST: `POST /notes` with `Authorization: Bearer <token>` or `x-api-key`.
//! let token = auth.jwt().issue(Some("user-1"), Default::default()).unwrap();
//! let login = json!({ "strategy": "jwt", "accessToken": token });
//! let login = app.service("authentication").create(login, Params::internal()).await.unwrap();
//! assert_eq!(login["authentication"]["payload"]["sub"], "user-1");
//!
//! // Internal calls pass without credentials, or carry them in `Authenticate`.
//! let mut params = Params::internal();
//! let request = json!({ "strategy": "apiKey", "token": "a-long-random-api-key" });
//! params.insert(Authenticate(serde_json::from_value(request).unwrap()));
//! let note = app.service("notes").create(json!("hello"), params).await.unwrap();
//! assert_eq!(note["by"], "apiKey");
//! # });
//! ```

mod authentication;
mod jwt;
mod strategies;

pub use authentication::{
    AuthContext, AuthFormat, AuthRequest, AuthResult, Authenticate, AuthenticateHook, Authenticated, Authentication,
    AuthenticationBuilder, AuthenticationService, DefaultAuthFormat, Login, Revocation, Strategy,
};
pub use jwt::{Claims, Jwt, JwtConfig, MalformedToken, TokenError};
pub use strategies::{
    ApiKey, ApiKeyStrategy, EntityLoader, JwtStrategy, NoEntity, OAuthProvider, OAuthStrategy, TokenInfo,
};

/// The authentication guide, so that its code samples are compiled and run
/// as doctests.
#[cfg(doctest)]
#[doc = include_str!("../../../docs/authentication.md")]
mod guide {}
