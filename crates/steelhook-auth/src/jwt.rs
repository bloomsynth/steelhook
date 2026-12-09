use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde_json::{Map, Value};
use steelhook::{Error, Result};

/// The claims of a verified token.
pub type Claims = Map<String, Value>;

/// How tokens are issued and checked.
#[derive(Clone)]
pub struct JwtConfig {
    secret: Vec<u8>,
    pub algorithm: Algorithm,
    /// `aud`: set on issued tokens and required on verified ones.
    pub audience: Option<String>,
    /// `iss`: set on issued tokens and required on verified ones.
    pub issuer: Option<String>,
    /// The `typ` header of issued tokens (not checked when verifying).
    pub typ: Option<String>,
    /// Lifetime of issued tokens.
    pub expires_in: Duration,
    /// Clock skew allowed when checking `exp` and `nbf`, in seconds.
    pub leeway: u64,
}

impl std::fmt::Debug for JwtConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwtConfig")
            .field("secret", &"<redacted>")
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
    /// HS256 with `secret`, a `typ` of `access` and a one-day lifetime.
    pub fn hs256(secret: impl Into<Vec<u8>>) -> Self {
        Self {
            secret: secret.into(),
            algorithm: Algorithm::HS256,
            audience: None,
            issuer: None,
            typ: Some("access".into()),
            expires_in: Duration::from_secs(24 * 60 * 60),
            leeway: 0,
        }
    }

    pub fn audience(mut self, audience: impl Into<String>) -> Self {
        self.audience = Some(audience.into());
        self
    }

    pub fn issuer(mut self, issuer: impl Into<String>) -> Self {
        self.issuer = Some(issuer.into());
        self
    }

    pub fn typ(mut self, typ: Option<String>) -> Self {
        self.typ = typ;
        self
    }

    pub fn expires_in(mut self, lifetime: Duration) -> Self {
        self.expires_in = lifetime;
        self
    }

    pub fn leeway(mut self, seconds: u64) -> Self {
        self.leeway = seconds;
        self
    }
}

/// Issues and verifies tokens.
#[derive(Clone)]
pub struct Jwt {
    config: JwtConfig,
    encoding: EncodingKey,
    decoding: DecodingKey,
    validation: Validation,
}

impl std::fmt::Debug for Jwt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jwt").field("config", &self.config).finish()
    }
}

impl Jwt {
    /// For HMAC algorithms; the secret is used as is. Fails on an empty secret.
    pub fn new(config: JwtConfig) -> Result<Self> {
        if config.secret.is_empty() {
            return Err(Error::general("The JWT secret is empty"));
        }
        let mut validation = Validation::new(config.algorithm);
        validation.leeway = config.leeway;
        validation.validate_nbf = true;
        validation.set_required_spec_claims(&["exp"]);
        match &config.audience {
            Some(aud) => validation.set_audience(&[aud]),
            None => validation.validate_aud = false,
        }
        if let Some(iss) = &config.issuer {
            validation.set_issuer(&[iss]);
        }
        Ok(Self {
            encoding: EncodingKey::from_secret(&config.secret).map_err(Error::internal)?,
            decoding: DecodingKey::from_secret(&config.secret).map_err(Error::internal)?,
            validation,
            config,
        })
    }

    pub fn config(&self) -> &JwtConfig {
        &self.config
    }

    /// A new token for `subject`, with `iat`, `exp`, `jti` and the configured
    /// `aud` and `iss`, plus any `extra` claims.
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
        encode(&header, &claims, &self.encoding).map_err(Error::internal)
    }

    /// The claims of a valid token; `401 Not Authenticated` otherwise.
    pub fn verify(&self, token: &str) -> Result<Claims> {
        decode::<Claims>(token, &self.decoding, &self.validation).map(|data| data.claims).map_err(|e| {
            let message = match e.kind() {
                ErrorKind::ExpiredSignature => "jwt expired",
                ErrorKind::ImmatureSignature => "jwt not active",
                ErrorKind::InvalidSignature => "invalid signature",
                ErrorKind::InvalidAudience => "jwt audience invalid",
                ErrorKind::InvalidIssuer => "jwt issuer invalid",
                ErrorKind::InvalidAlgorithm => "invalid algorithm",
                _ => "jwt malformed",
            };
            Error::not_authenticated(message).with_source(e)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn jwt() -> Jwt {
        Jwt::new(JwtConfig::hs256("secret").audience("https://example.com").issuer("tests")).unwrap()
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
    }

    #[test]
    fn rejects_bad_tokens() {
        let token = jwt().issue(Some("u1"), Map::new()).unwrap();
        let other_secret = Jwt::new(JwtConfig::hs256("other").audience("https://example.com").issuer("tests")).unwrap();
        let other_audience =
            Jwt::new(JwtConfig::hs256("secret").audience("https://elsewhere.com").issuer("tests")).unwrap();
        let other_issuer = Jwt::new(JwtConfig::hs256("secret").audience("https://example.com").issuer("else")).unwrap();
        let expired = Jwt::new(
            JwtConfig::hs256("secret").audience("https://example.com").issuer("tests").expires_in(Duration::ZERO),
        )
        .unwrap()
        .issue(Some("u1"), Map::new())
        .unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        for (verifier, token, message) in [
            (&other_secret, token.as_str(), "invalid signature"),
            (&other_audience, &token, "jwt audience invalid"),
            (&other_issuer, &token, "jwt issuer invalid"),
            (&jwt(), &expired, "jwt expired"),
            (&jwt(), "not.a.token", "jwt malformed"),
        ] {
            let err = verifier.verify(token).unwrap_err();
            assert_eq!((err.status().as_u16(), err.message()), (401, message));
        }
    }

    #[test]
    fn refuses_an_empty_secret() {
        assert!(Jwt::new(JwtConfig::hs256("")).is_err());
    }

    #[test]
    fn refuses_unsigned_tokens() {
        // {"alg":"none"} with the same claims
        let token = jwt().issue(Some("u1"), Map::new()).unwrap();
        let payload = token.split('.').nth(1).unwrap();
        let unsigned = format!("eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.{payload}.");
        assert_eq!(jwt().verify(&unsigned).unwrap_err().status(), 401);
    }
}
