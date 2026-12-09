use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode};
use serde_json::{Map, Value};
use steelhook::{Error, Result};

/// The claims of a verified token.
pub type Claims = Map<String, Value>;

/// How tokens are issued and checked: an HMAC algorithm (HS256, HS384 or
/// HS512) with its secret, the claims and header to set and require, and the
/// lifetime.
///
/// ```
/// use std::time::Duration;
/// use steelhook_auth::{Jwt, JwtConfig};
///
/// let jwt = Jwt::new(
///     JwtConfig::hs256("a-secret-of-at-least-thirty-two-bytes")
///         .audience("https://api.example.com")
///         .issuer("my-app")
///         .expires_in(Duration::from_secs(3600)),
/// )
/// .unwrap();
/// let token = jwt.issue(Some("user-1"), Default::default()).unwrap();
/// assert_eq!(jwt.verify(&token).unwrap()["sub"], "user-1");
/// ```
#[derive(Clone)]
pub struct JwtConfig {
    secret: Vec<u8>,
    previous: Vec<Vec<u8>>,
    algorithm: Algorithm,
    audience: Option<String>,
    issuer: Option<String>,
    typ: Option<String>,
    expires_in: Duration,
    leeway: u64,
    allow_short_secret: bool,
}

impl fmt::Debug for JwtConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JwtConfig")
            .field("secret", &"<redacted>")
            .field("also_accepted", &self.previous.len())
            .field("algorithm", &self.algorithm)
            .field("audience", &self.audience)
            .field("issuer", &self.issuer)
            .field("typ", &self.typ)
            .field("expires_in", &self.expires_in)
            .field("leeway", &self.leeway)
            .finish()
    }
}

impl JwtConfig {
    /// HMAC with SHA-256; the secret must be at least 32 bytes.
    pub fn hs256(secret: impl Into<Vec<u8>>) -> Self {
        Self::with(Algorithm::HS256, secret.into())
    }

    /// HMAC with SHA-384; the secret must be at least 48 bytes.
    pub fn hs384(secret: impl Into<Vec<u8>>) -> Self {
        Self::with(Algorithm::HS384, secret.into())
    }

    /// HMAC with SHA-512; the secret must be at least 64 bytes.
    pub fn hs512(secret: impl Into<Vec<u8>>) -> Self {
        Self::with(Algorithm::HS512, secret.into())
    }

    /// A `typ` of `access`, a one-day lifetime and no leeway.
    fn with(algorithm: Algorithm, secret: Vec<u8>) -> Self {
        Self {
            secret,
            previous: Vec::new(),
            algorithm,
            audience: None,
            issuer: None,
            typ: Some("access".into()),
            expires_in: Duration::from_secs(24 * 60 * 60),
            leeway: 0,
            allow_short_secret: false,
        }
    }

    /// `aud`: set on issued tokens and required on verified ones, where a
    /// missing `aud` is [`TokenError::InvalidAudience`]. A token whose `aud`
    /// is a list passes when the list contains this audience.
    pub fn audience(mut self, audience: impl Into<String>) -> Self {
        self.audience = Some(audience.into());
        self
    }

    /// `iss`: set on issued tokens and required on verified ones, where a
    /// missing `iss` is [`TokenError::InvalidIssuer`].
    pub fn issuer(mut self, issuer: impl Into<String>) -> Self {
        self.issuer = Some(issuer.into());
        self
    }

    /// The `typ` header (default `access`): set on issued tokens and required,
    /// ASCII case-insensitively, on verified ones, so a token signed with the
    /// same secret for another purpose is refused. `None` neither sets nor
    /// checks it. A token without a `typ` header never matches a configured
    /// one, even an empty one.
    pub fn typ(mut self, typ: Option<String>) -> Self {
        self.typ = typ;
        self
    }

    /// Lifetime of issued tokens (default one day).
    pub fn expires_in(mut self, lifetime: Duration) -> Self {
        self.expires_in = lifetime;
        self
    }

    /// Clock skew allowed when checking `exp` and `nbf`, in seconds.
    pub fn leeway(mut self, seconds: u64) -> Self {
        self.leeway = seconds;
        self
    }

    /// Another secret that verifies tokens but never signs them, for key
    /// rotation: sign with the new secret, keep accepting tokens signed with
    /// the old one until they expire. Held to the same length rule.
    pub fn also_accept(mut self, secret: impl Into<Vec<u8>>) -> Self {
        self.previous.push(secret.into());
        self
    }

    /// INSECURE: allows secrets shorter than the hash output. Only for
    /// verifying legacy tokens in tests; a short HMAC secret can be guessed.
    pub fn allow_short_secret_insecure(mut self) -> Self {
        self.allow_short_secret = true;
        self
    }

    fn min_secret_len(&self) -> usize {
        match self.algorithm {
            Algorithm::HS384 => 48,
            Algorithm::HS512 => 64,
            _ => 32,
        }
    }

    fn algorithm_name(&self) -> &'static str {
        match self.algorithm {
            Algorithm::HS384 => "HS384",
            Algorithm::HS512 => "HS512",
            _ => "HS256",
        }
    }
}

/// Why a token was refused. Each kind turns into a `401 Not Authenticated`
/// with a plain message (see the `From` impl and
/// [`AuthFormat::token_error`](crate::AuthFormat::token_error)).
#[derive(Debug)]
#[non_exhaustive]
pub enum TokenError {
    /// `exp` has passed.
    Expired,
    /// `nbf` is still ahead.
    NotYetValid,
    /// The signature doesn't match any accepted secret, or the token isn't
    /// signed with the configured algorithm.
    InvalidSignature,
    /// `aud` isn't the configured audience.
    InvalidAudience,
    /// `iss` isn't the configured issuer.
    InvalidIssuer,
    /// The `typ` header isn't the configured one.
    WrongType,
    /// Not a well-formed token, or a required claim is missing.
    Malformed(MalformedToken),
    /// The token was revoked (see [`Revocation`](crate::Revocation)).
    Revoked,
}

/// The details of a [`TokenError::Malformed`], kept for logs.
#[derive(Debug)]
pub struct MalformedToken(jsonwebtoken::errors::Error);

impl fmt::Display for MalformedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for MalformedToken {}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            TokenError::Expired => "Token expired",
            TokenError::NotYetValid => "Token not yet valid",
            TokenError::InvalidSignature => "Invalid token signature",
            TokenError::InvalidAudience => "Token issued for another audience",
            TokenError::InvalidIssuer => "Token issued by another issuer",
            TokenError::WrongType => "Wrong token type",
            TokenError::Malformed(_) => "Malformed token",
            TokenError::Revoked => "Token revoked",
        })
    }
}

impl std::error::Error for TokenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TokenError::Malformed(details) => Some(details),
            _ => None,
        }
    }
}

impl From<TokenError> for Error {
    /// `401 Not Authenticated` with the error's message; the details of a
    /// malformed token are kept as the source.
    fn from(error: TokenError) -> Self {
        let err = Error::not_authenticated(error.to_string());
        match error {
            TokenError::Malformed(details) => err.with_source(details),
            _ => err,
        }
    }
}

impl From<jsonwebtoken::errors::Error> for TokenError {
    fn from(e: jsonwebtoken::errors::Error) -> Self {
        match e.kind() {
            ErrorKind::ExpiredSignature => TokenError::Expired,
            ErrorKind::ImmatureSignature => TokenError::NotYetValid,
            ErrorKind::InvalidSignature | ErrorKind::InvalidAlgorithm => TokenError::InvalidSignature,
            ErrorKind::InvalidAudience => TokenError::InvalidAudience,
            ErrorKind::InvalidIssuer => TokenError::InvalidIssuer,
            ErrorKind::MissingRequiredClaim(claim) if claim == "aud" => TokenError::InvalidAudience,
            ErrorKind::MissingRequiredClaim(claim) if claim == "iss" => TokenError::InvalidIssuer,
            _ => TokenError::Malformed(MalformedToken(e)),
        }
    }
}

/// Issues and verifies tokens. Cheap to clone.
#[derive(Clone)]
pub struct Jwt {
    config: JwtConfig,
    encoding: EncodingKey,
    /// The primary secret first, then the ones from `also_accept`.
    decoding: Vec<DecodingKey>,
    validation: Validation,
}

impl fmt::Debug for Jwt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Jwt").field("config", &self.config).finish()
    }
}

impl Jwt {
    /// Fails when a secret is shorter than the hash output (32 bytes for
    /// HS256, 48 for HS384, 64 for HS512; RFC 7518, section 3.2), unless
    /// [`JwtConfig::allow_short_secret_insecure`] is set. An empty secret is
    /// always refused.
    pub fn new(config: JwtConfig) -> Result<Self> {
        let min = config.min_secret_len();
        for secret in std::iter::once(&config.secret).chain(&config.previous) {
            if secret.is_empty() || (secret.len() < min && !config.allow_short_secret) {
                return Err(Error::general(format!(
                    "A JWT secret for {} must be at least {min} bytes",
                    config.algorithm_name()
                )));
            }
        }
        let mut validation = Validation::new(config.algorithm);
        validation.leeway = config.leeway;
        validation.validate_nbf = true;
        // jsonwebtoken only compares `aud` and `iss` when they are present,
        // so configured ones are also required.
        let mut required = vec!["exp"];
        match &config.audience {
            Some(aud) => {
                validation.set_audience(&[aud]);
                required.push("aud");
            }
            None => validation.validate_aud = false,
        }
        if let Some(iss) = &config.issuer {
            validation.set_issuer(&[iss]);
            required.push("iss");
        }
        validation.set_required_spec_claims(&required);
        let decoding = std::iter::once(&config.secret)
            .chain(&config.previous)
            .map(|s| DecodingKey::from_secret(s).map_err(Error::internal))
            .collect::<Result<_>>()?;
        Ok(Self {
            encoding: EncodingKey::from_secret(&config.secret).map_err(Error::internal)?,
            decoding,
            validation,
            config,
        })
    }

    /// The algorithm's name, such as `HS256`.
    pub fn algorithm(&self) -> &'static str {
        self.config.algorithm_name()
    }

    pub fn audience(&self) -> Option<&str> {
        self.config.audience.as_deref()
    }

    pub fn issuer(&self) -> Option<&str> {
        self.config.issuer.as_deref()
    }

    pub fn typ(&self) -> Option<&str> {
        self.config.typ.as_deref()
    }

    pub fn expires_in(&self) -> Duration {
        self.config.expires_in
    }

    /// A new token for `subject`, signed with the primary secret, with `iat`,
    /// `exp`, `jti` and the configured `aud` and `iss`, plus any `extra`
    /// claims.
    pub fn issue(&self, subject: Option<&str>, extra: Claims) -> Result<String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(Error::internal)?.as_secs();
        let mut claims = extra;
        claims.insert("iat".into(), now.into());
        claims.insert("exp".into(), (now + self.config.expires_in.as_secs()).into());
        if let Some(aud) = &self.config.audience {
            claims.insert("aud".into(), aud.clone().into());
        }
        if let Some(iss) = &self.config.issuer {
            claims.insert("iss".into(), iss.clone().into());
        }
        if let Some(sub) = subject {
            claims.insert("sub".into(), sub.into());
        }
        claims.insert("jti".into(), uuid::Uuid::new_v4().to_string().into());
        let mut header = Header::new(self.config.algorithm);
        header.typ = self.config.typ.clone();
        jsonwebtoken::encode(&header, &claims, &self.encoding).map_err(Error::internal)
    }

    /// The claims of a valid token. Tries the primary secret, then the ones
    /// from [`JwtConfig::also_accept`], moving on only when the signature
    /// doesn't match. Revocation is checked by
    /// [`Authentication::verify_token`](crate::Authentication::verify_token),
    /// not here.
    pub fn verify(&self, token: &str) -> std::result::Result<Claims, TokenError> {
        let mut outcome = Err(TokenError::InvalidSignature);
        for key in &self.decoding {
            outcome = decode::<Claims>(token, key, &self.validation).map_err(TokenError::from);
            if !matches!(outcome, Err(TokenError::InvalidSignature)) {
                break;
            }
        }
        let data = outcome?;
        if let Some(expected) = &self.config.typ
            && !data.header.typ.as_deref().is_some_and(|typ| typ.eq_ignore_ascii_case(expected))
        {
            return Err(TokenError::WrongType);
        }
        Ok(data.claims)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SECRET: &str = "unit-test-secret-of-thirty-two-bytes!!";
    const OTHER: &str = "another-unit-test-secret-32-bytes-long";

    fn config(secret: &str) -> JwtConfig {
        JwtConfig::hs256(secret).audience("https://example.com").issuer("tests")
    }

    fn jwt() -> Jwt {
        Jwt::new(config(SECRET)).unwrap()
    }

    fn sleep_past_expiry() {
        std::thread::sleep(Duration::from_millis(1100));
    }

    #[test]
    fn issue_and_verify() {
        let token = jwt().issue(Some("u1"), Map::from_iter([("role".into(), json!("admin"))])).unwrap();
        let claims = jwt().verify(&token).unwrap();
        assert_eq!(claims["sub"], "u1");
        assert_eq!(claims["role"], "admin");
        assert_eq!(claims["aud"], "https://example.com");
        assert_eq!(claims["iss"], "tests");
        assert_eq!(claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(), 86_400);
        let header = jsonwebtoken::decode_header(&token).unwrap();
        assert_eq!(header.typ.as_deref(), Some("access"));
        assert_eq!((jwt().algorithm(), jwt().typ()), ("HS256", Some("access")));
    }

    #[test]
    fn rejects_bad_tokens() {
        let token = jwt().issue(Some("u1"), Map::new()).unwrap();
        let other_secret = Jwt::new(config(OTHER)).unwrap();
        let other_audience =
            Jwt::new(JwtConfig::hs256(SECRET).audience("https://elsewhere.com").issuer("tests")).unwrap();
        let other_issuer = Jwt::new(JwtConfig::hs256(SECRET).audience("https://example.com").issuer("else")).unwrap();
        let expired =
            Jwt::new(config(SECRET).expires_in(Duration::ZERO)).unwrap().issue(Some("u1"), Map::new()).unwrap();
        sleep_past_expiry();
        for (verifier, token, message) in [
            (&other_secret, token.as_str(), "Invalid token signature"),
            (&other_audience, &token, "Token issued for another audience"),
            (&other_issuer, &token, "Token issued by another issuer"),
            (&jwt(), &expired, "Token expired"),
            (&jwt(), "not.a.token", "Malformed token"),
        ] {
            let err = Error::from(verifier.verify(token).unwrap_err());
            assert_eq!((err.status().as_u16(), err.message()), (401, message));
        }
        let malformed = Error::from(jwt().verify("not.a.token").unwrap_err());
        assert!(std::error::Error::source(&malformed).is_some(), "details are kept for logs");
    }

    #[test]
    fn typ_is_checked() {
        let refresh = Jwt::new(config(SECRET).typ(Some("refresh".into()))).unwrap();
        let token = refresh.issue(Some("u1"), Map::new()).unwrap();
        assert!(matches!(jwt().verify(&token), Err(TokenError::WrongType)));
        let untyped = Jwt::new(config(SECRET).typ(None)).unwrap();
        let bare = untyped.issue(Some("u1"), Map::new()).unwrap();
        assert_eq!(jsonwebtoken::decode_header(&bare).unwrap().typ, None, "typ(None) writes none");
        assert!(matches!(jwt().verify(&bare), Err(TokenError::WrongType)));
        assert!(untyped.verify(&token).is_ok(), "typ(None) checks none");
        let empty = Jwt::new(config(SECRET).typ(Some(String::new()))).unwrap();
        assert!(matches!(empty.verify(&bare), Err(TokenError::WrongType)), "a missing header never matches");
        let upper = Jwt::new(config(SECRET).typ(Some("ACCESS".into()))).unwrap();
        assert!(upper.verify(&jwt().issue(None, Map::new()).unwrap()).is_ok(), "compared case-insensitively");
    }

    #[test]
    fn configured_audience_and_issuer_are_required() {
        let sign = |config: JwtConfig| Jwt::new(config).unwrap().issue(Some("u1"), Map::new()).unwrap();
        let no_aud = sign(JwtConfig::hs256(SECRET).issuer("tests"));
        let no_iss = sign(JwtConfig::hs256(SECRET).audience("https://example.com"));
        let neither = sign(JwtConfig::hs256(SECRET));
        let rotated = Jwt::new(config(OTHER).also_accept(SECRET)).unwrap();
        for verifier in [jwt(), rotated] {
            assert!(matches!(verifier.verify(&no_aud), Err(TokenError::InvalidAudience)));
            assert!(matches!(verifier.verify(&no_iss), Err(TokenError::InvalidIssuer)));
            assert!(matches!(verifier.verify(&neither), Err(TokenError::InvalidAudience | TokenError::InvalidIssuer)));
        }
        let only_aud = Jwt::new(JwtConfig::hs256(SECRET).audience("https://example.com")).unwrap();
        assert!(matches!(only_aud.verify(&neither), Err(TokenError::InvalidAudience)));
        let only_iss = Jwt::new(JwtConfig::hs256(SECRET).issuer("tests")).unwrap();
        assert!(matches!(only_iss.verify(&neither), Err(TokenError::InvalidIssuer)));
        assert!(
            Jwt::new(JwtConfig::hs256(SECRET)).unwrap().verify(&neither).is_ok(),
            "nothing configured, nothing required"
        );

        let list = Map::from_iter([("aud".into(), json!(["https://other.example", "https://example.com"]))]);
        let listed = Jwt::new(JwtConfig::hs256(SECRET).issuer("tests")).unwrap().issue(None, list).unwrap();
        assert!(jwt().verify(&listed).is_ok(), "an aud list containing ours passes");

        // A missing `exp` stays malformed.
        let header = jsonwebtoken::Header { typ: Some("access".into()), ..Default::default() };
        let claims = json!({ "aud": "https://example.com", "iss": "tests" });
        let key = jsonwebtoken::EncodingKey::from_secret(SECRET.as_bytes()).unwrap();
        let no_exp = jsonwebtoken::encode(&header, &claims, &key).unwrap();
        assert!(matches!(jwt().verify(&no_exp), Err(TokenError::Malformed(_))));
    }

    #[test]
    fn secrets_must_be_long_enough() {
        for (config, needed) in [
            (JwtConfig::hs256("x".repeat(31)), "at least 32 bytes"),
            (JwtConfig::hs384("x".repeat(47)), "at least 48 bytes"),
            (JwtConfig::hs512("x".repeat(63)), "at least 64 bytes"),
            (JwtConfig::hs256("x".repeat(32)).also_accept("short"), "at least 32 bytes"),
        ] {
            let err = Jwt::new(config).unwrap_err();
            assert!(err.message().contains(needed), "{}", err.message());
            assert!(!err.message().contains("xxx") && !err.message().contains("short"), "the secret isn't echoed");
        }
        assert!(Jwt::new(JwtConfig::hs384("x".repeat(48))).is_ok());
        let hs512 = Jwt::new(JwtConfig::hs512("x".repeat(64))).unwrap();
        assert_eq!(hs512.algorithm(), "HS512");
        assert!(hs512.verify(&hs512.issue(None, Map::new()).unwrap()).is_ok());
        assert!(Jwt::new(JwtConfig::hs256("short").allow_short_secret_insecure()).is_ok());
        assert!(Jwt::new(JwtConfig::hs256("").allow_short_secret_insecure()).is_err(), "never empty");
        assert!(!format!("{:?}", config(SECRET)).contains(SECRET), "Debug hides the secret");
    }

    #[test]
    fn rotation_accepts_old_secrets_for_verification_only() {
        let old = Jwt::new(config(OTHER)).unwrap();
        let rotated = Jwt::new(config(SECRET).also_accept(OTHER)).unwrap();
        let old_token = old.issue(Some("u1"), Map::new()).unwrap();
        assert_eq!(rotated.verify(&old_token).unwrap()["sub"], "u1");
        let new_token = rotated.issue(Some("u2"), Map::new()).unwrap();
        assert!(matches!(old.verify(&new_token), Err(TokenError::InvalidSignature)), "new tokens use the primary");
        let unknown = Jwt::new(config("an-unknown-secret-also-thirty-two-bytes")).unwrap();
        assert!(matches!(rotated.verify(&unknown.issue(None, Map::new()).unwrap()), Err(TokenError::InvalidSignature)));

        let expired = Jwt::new(config(OTHER).expires_in(Duration::ZERO)).unwrap().issue(None, Map::new()).unwrap();
        sleep_past_expiry();
        assert!(
            matches!(rotated.verify(&expired), Err(TokenError::Expired)),
            "reported as expired, not as a bad signature"
        );
    }

    #[test]
    fn refuses_unsigned_and_other_algorithms() {
        let token = jwt().issue(Some("u1"), Map::new()).unwrap();
        let payload = token.split('.').nth(1).unwrap();
        // {"alg":"none","typ":"JWT"}
        let unsigned = format!("eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.{payload}.");
        // `none` is not an algorithm jsonwebtoken knows, so the header doesn't parse.
        assert!(matches!(jwt().verify(&unsigned), Err(TokenError::Malformed(_))));
        let hs512 =
            Jwt::new(JwtConfig::hs512(SECRET.repeat(2)).audience("https://example.com").issuer("tests")).unwrap();
        assert!(matches!(jwt().verify(&hs512.issue(None, Map::new()).unwrap()), Err(TokenError::InvalidSignature)));
    }
}
