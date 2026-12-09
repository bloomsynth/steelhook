//! Authentication for SteelHook apps.
//!
//! - [`Jwt`] issues and verifies HS256 (or other) JWTs with configurable
//!   audience, issuer, `typ` header and lifetime.
//! - Strategies turn a request into an authenticated caller: [`JwtStrategy`]
//!   (a bearer token, with the entity loaded by an [`EntityLoader`]),
//!   [`ApiKeyStrategy`] (a header checked against a key list) and
//!   [`OAuthStrategy`] (an access token from a provider you implement with
//!   [`OAuthProvider`]).
//! - [`Authentication`] holds them, and gives an [`AuthenticateHook`] for
//!   services and an [`AuthenticationService`] to mount at `authentication`
//!   for logging in.

mod authentication;
mod jwt;
mod strategies;

pub use authentication::{
    AuthRequest, AuthResult, Authenticate, AuthenticateHook, Authenticated, Authentication, AuthenticationService,
    Strategy,
};
pub use jsonwebtoken::Algorithm;
pub use jwt::{Claims, Jwt, JwtConfig};
pub use strategies::{ApiKey, ApiKeyStrategy, EntityLoader, JwtStrategy, NoEntity, OAuthProvider, OAuthStrategy};
