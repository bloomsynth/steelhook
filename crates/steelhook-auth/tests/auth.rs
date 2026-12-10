use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use steelhook::testing::TestClient;
use steelhook::{App, Error, Hooks, Page, Params, QuerySpec, Result, Service};
use steelhook_auth::{
    ApiKey, ApiKeyStrategy, AuthFormat, Authenticate, Authenticated, Authentication, AuthenticationBuilder, Claims,
    EntityLoader, Jwt, JwtConfig, JwtStrategy, Login, OAuthProvider, OAuthStrategy, Revocation, TokenError, TokenInfo,
};

const SECRET: &str = "interop-test-secret-at-least-32-bytes-long";
const AUDIENCE: &str = "https://api.example.test";
const ISSUER: &str = "steelhook-tests";

/// HS256 with `SECRET`, a `typ` of `access`, `sub` `user-1`, `AUDIENCE`,
/// `ISSUER` and an `exp` in 2100. Signed with OpenSSL (`openssl dgst -sha256
/// -hmac`), not by this crate.
const EXTERNAL_TOKEN: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6ImFjY2VzcyJ9.eyJzdWIiOiJ1c2VyLTEiLCJhdWQiOiJodHRwczovL2FwaS5leGFtcGxlLnRlc3QiLCJpc3MiOiJzdGVlbGhvb2stdGVzdHMiLCJpYXQiOjE3OTY4MTcwOTcsImV4cCI6NDEwMjQ0NDgwMCwianRpIjoiNWIwZTJhNGMtOGQxZi00ZjNhLTljNmUtMmI3ZDFhMGY5ZTMxIn0.Kw6sIgoFlEIUwRU7NkNeKoIEZG2NhM8w1DVn-iQE5uk";
const USER: &str = "user-1";

fn jwt() -> Jwt {
    Jwt::new(JwtConfig::hs256(SECRET).audience(AUDIENCE).issuer(ISSUER).expires_in(Duration::from_secs(3600))).unwrap()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct User {
    id: String,
    name: String,
}

/// Loads users and remembers the `jti` of each token it saw.
#[derive(Clone, Default)]
struct Users {
    seen: Arc<Mutex<Vec<String>>>,
}

impl EntityLoader for Users {
    type Entity = User;

    async fn load(&self, id: &str, claims: &Claims, _params: &Params) -> Result<User> {
        self.seen.lock().unwrap().push(claims["jti"].as_str().unwrap_or_default().to_owned());
        match id {
            USER => Ok(User { id: USER.into(), name: "Alice".into() }),
            _ => Err(Error::not_authenticated("User not found")),
        }
    }
}

struct Provider {
    client_ids: Vec<String>,
    entity_calls: Arc<AtomicUsize>,
}

impl OAuthProvider for Provider {
    type Entity = User;

    fn name(&self) -> &str {
        "provider"
    }

    fn client_ids(&self) -> &[String] {
        &self.client_ids
    }

    async fn token_info(&self, access_token: &str) -> Result<TokenInfo> {
        match access_token {
            "token-for-this-app" => Ok(TokenInfo::new("this-app", json!({ "sub": "p-1", "name": "Alice" }))),
            "token-for-another-app" => Ok(TokenInfo::new("another-app", json!({ "sub": "p-1", "name": "Alice" }))),
            _ => Err(Error::not_authenticated("Could not retrieve the token info")),
        }
    }

    async fn entity(&self, profile: Value, _params: &Params) -> Result<(String, User)> {
        self.entity_calls.fetch_add(1, Ordering::SeqCst);
        let user = User { id: USER.into(), name: profile["name"].as_str().unwrap().into() };
        Ok((user.id.clone(), user))
    }
}

/// Revoked `jti`s in memory.
#[derive(Clone, Default)]
struct Revoked(Arc<Mutex<HashSet<String>>>);

impl Revocation for Revoked {
    async fn is_revoked(&self, claims: &Claims) -> Result<bool> {
        Ok(claims.get("jti").and_then(Value::as_str).is_some_and(|jti| self.0.lock().unwrap().contains(jti)))
    }

    async fn revoke(&self, claims: &Claims) -> Result<()> {
        let jti = claims.get("jti").and_then(Value::as_str).ok_or_else(|| Error::bad_request("No jti"))?;
        self.0.lock().unwrap().insert(jti.to_owned());
        Ok(())
    }
}

/// Says who the caller is.
struct Whoami;

impl Service for Whoami {
    type Id = String;
    type Item = Value;
    type Create = Value;
    type Patch = Value;

    async fn find(&self, params: &Params) -> Result<Page<Value>> {
        let me = json!({
            "strategy": params.get::<Authenticated>().map(|a| a.strategy.clone()),
            "user": params.get::<User>().map(|u| u.name.clone()),
            "apiKey": params.get::<ApiKey>().map(|k| k.name.clone()),
        });
        let query = params.list_query(&QuerySpec::new())?;
        Ok(Page::new(&query, vec![me], Some(1)))
    }
}

fn builder(entity_calls: &Arc<AtomicUsize>) -> AuthenticationBuilder {
    Authentication::builder(jwt())
        .strategy(JwtStrategy::with_entity(Users::default()))
        .strategy(ApiKeyStrategy::from_list("one=key-one, two=key-two,").unwrap())
        .strategy(OAuthStrategy::new(Provider {
            client_ids: vec!["this-app".into()],
            entity_calls: entity_calls.clone(),
        }))
}

fn app(auth: &Authentication) -> App {
    App::builder()
        .service("authentication", auth.service(&["jwt", "provider"]))
        .service_with("whoami", Whoami, |s| s.hooks(Hooks::new().before(auth.hook(&["jwt", "apiKey"]))))
        .build()
}

fn setup() -> (TestClient, Authentication) {
    let auth = builder(&Arc::default()).build();
    (TestClient::new(app(&auth).router()), auth)
}

async fn whoami(client: &TestClient, headers: &[(&str, &str)]) -> (StatusCode, Value) {
    let mut req = client.get("/whoami");
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let res = req.send().await;
    (res.status, if res.status.is_success() { res.body["data"][0].clone() } else { res.body })
}

#[test]
fn verifies_tokens_signed_elsewhere() {
    let claims = jwt().verify(EXTERNAL_TOKEN).unwrap();
    assert_eq!((claims["sub"].clone(), claims["aud"].clone()), (json!(USER), json!(AUDIENCE)));
}

#[tokio::test]
async fn authenticate_hook() {
    let (client, _) = setup();
    for scheme in ["Bearer", "bearer", "BEARER"] {
        let header = format!("{scheme} {EXTERNAL_TOKEN}");
        let (status, me) = whoami(&client, &[("authorization", &header)]).await;
        assert_eq!(status, StatusCode::OK, "{scheme}");
        assert_eq!(me, json!({ "strategy": "jwt", "user": "Alice", "apiKey": null }));
    }

    let (status, me) = whoami(&client, &[("x-api-key", "key-two")]).await;
    assert_eq!((status, me), (StatusCode::OK, json!({ "strategy": "apiKey", "user": null, "apiKey": "two" })));

    let unknown_user = format!("Bearer {}", jwt().issue(Some("someone-else"), Map::new()).unwrap());
    let tampered = format!("Bearer {}", EXTERNAL_TOKEN.replace(".Kw6s", ".Kw6t"));
    let jwt_scheme = format!("JWT {EXTERNAL_TOKEN}");
    let two_spaces_inside = format!("Bearer {EXTERNAL_TOKEN} extra");
    for (header, message) in [
        (None, "Not authenticated"),
        (Some(("authorization", "Basic dXNlcjpwYXNz")), "Not authenticated"),
        (Some(("authorization", jwt_scheme.as_str())), "Not authenticated"),
        (Some(("authorization", EXTERNAL_TOKEN)), "Not authenticated"),
        (Some(("authorization", two_spaces_inside.as_str())), "Not authenticated"),
        (Some(("authorization", tampered.as_str())), "Invalid token signature"),
        (Some(("authorization", unknown_user.as_str())), "User not found"),
        (Some(("x-api-key", "key-three")), "Invalid API key"),
        (Some(("x-api-key", "")), "Not authenticated"),
    ] {
        let (status, body) = whoami(&client, header.as_slice()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{header:?}");
        assert_eq!(body["message"], message, "{header:?}");
    }
}

#[tokio::test]
async fn hooks_require_their_own_strategies() {
    let auth = builder(&Arc::default()).build();
    let app = App::builder()
        .service_with("whoami", Whoami, |s| s.hooks(Hooks::new().before(auth.hook(&["jwt"]))))
        .service_with("forward", Whoami, |s| {
            s.method("ask", |_: Arc<Whoami>, _: Value, params: Params| async move {
                params.app().unwrap().service("whoami").find(params.clone()).await
            })
        })
        .hooks(Hooks::new().before(auth.hook(&["apiKey", "jwt"])))
        .build();
    let client = TestClient::new(app.router());
    let bearer = format!("Bearer {EXTERNAL_TOKEN}");

    let (status, body) = whoami(&client, &[("x-api-key", "key-one")]).await;
    assert_eq!((status, body["message"].clone()), (StatusCode::UNAUTHORIZED, json!("Not authenticated")));
    let (status, me) = whoami(&client, &[("authorization", &bearer)]).await;
    assert_eq!((status, me["strategy"].clone()), (StatusCode::OK, json!("jwt")));
    let (status, me) = whoami(&client, &[("x-api-key", "key-one"), ("authorization", &bearer)]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me, json!({ "strategy": "jwt", "user": "Alice", "apiKey": "one" }), "the service hook re-authenticated");

    // A nested call with the caller's params passes when the strategy matches.
    let res = client.post("/forward/ask").header("authorization", &bearer).send().await;
    assert_eq!((res.status, res.body["data"][0]["strategy"].clone()), (StatusCode::OK, json!("jwt")));
    let res = client.post("/forward/ask").header("x-api-key", "key-one").send().await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED, "an API-key call can't reach the JWT-only service");
}

#[tokio::test]
async fn internal_calls() {
    let auth = builder(&Arc::default()).build();
    let app = app(&auth);
    let me = app.service("whoami").find(Params::internal()).await.unwrap();
    assert_eq!(me["data"][0]["strategy"], Value::Null, "internal calls skip authentication");

    let mut params = Params::internal();
    params
        .insert(Authenticate(Map::from_iter([("strategy".into(), json!("apiKey")), ("token".into(), json!("nope"))])));
    assert_eq!(app.service("whoami").find(params).await.unwrap_err().status(), StatusCode::UNAUTHORIZED);

    let mut params = Params::internal();
    params.insert(Authenticated::new("apiKey"));
    let me = app.service("whoami").find(params).await.unwrap();
    assert_eq!(me["data"][0]["strategy"], "apiKey", "an internal call with another strategy still passes");
}

#[tokio::test]
async fn login_and_logout() {
    let entity_calls = Arc::new(AtomicUsize::new(0));
    let auth = builder(&entity_calls).build();
    let client = TestClient::new(app(&auth).router());

    let res = client
        .post("/authentication")
        .json(&json!({ "strategy": "provider", "accessToken": "token-for-this-app" }))
        .send()
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{:?}", res.body);
    let token = res.body["accessToken"].as_str().unwrap().to_owned();
    assert_eq!(res.body["user"], json!({ "id": USER, "name": "Alice" }));
    assert_eq!(res.body["authentication"]["strategy"], "provider");
    assert_eq!(res.body["authentication"]["payload"]["sub"], USER);
    assert_eq!(auth.jwt().verify(&token).unwrap()["iss"], ISSUER);

    let (status, me) = whoami(&client, &[("authorization", &format!("Bearer {token}"))]).await;
    assert_eq!((status, me["user"].clone()), (StatusCode::OK, json!("Alice")));

    let res =
        client.post("/authentication").json(&json!({ "strategy": "jwt", "accessToken": EXTERNAL_TOKEN })).send().await;
    assert_eq!(res.body["accessToken"], EXTERNAL_TOKEN, "a JWT login keeps its token");
    assert_eq!(res.body["user"]["name"], "Alice");

    let calls = entity_calls.load(Ordering::SeqCst);
    for (body, message) in [
        (
            json!({ "strategy": "provider", "accessToken": "token-for-another-app" }),
            "The token was issued to another application",
        ),
        (json!({ "strategy": "provider", "accessToken": "bad" }), "Could not retrieve the token info"),
        (json!({ "strategy": "provider", "access_token": "token-for-this-app" }), "No access token provided"),
        (json!({ "strategy": "apiKey", "token": "key-one" }), "Authentication strategy `apiKey` is not allowed"),
        (json!({ "accessToken": EXTERNAL_TOKEN }), "No authentication strategy given"),
    ] {
        let res = client.post("/authentication").json(&body).send().await;
        assert_eq!((res.status, res.body["message"].clone()), (StatusCode::UNAUTHORIZED, json!(message)), "{body}");
    }
    assert_eq!(entity_calls.load(Ordering::SeqCst), calls, "no entity for a refused token");

    for uri in ["/authentication", "/authentication/ignored"] {
        let res = client.delete(uri).header("authorization", format!("bearer {token}")).send().await;
        assert_eq!((res.status, res.body["accessToken"].clone()), (StatusCode::OK, json!(token)), "{uri}");
        assert_eq!(res.body["authentication"]["payload"]["sub"], USER);
    }

    for res in [
        client.delete("/authentication").send().await,
        client.delete("/authentication/null").send().await,
        client.delete(&format!("/authentication/{token}")).send().await,
        client.delete("/authentication/x").header("authorization", format!("JWT {token}")).send().await,
        client.delete("/authentication/x").header("authorization", token.clone()).send().await,
    ] {
        assert_eq!(res.status, StatusCode::UNAUTHORIZED, "the token only comes from a Bearer header");
    }
}

#[tokio::test]
async fn entity_loaders_see_the_claims() {
    let users = Users::default();
    let auth = Authentication::builder(jwt()).strategy(JwtStrategy::with_entity(users.clone())).build();
    let app = App::builder().service("authentication", auth.service(&["jwt"])).build();
    app.service("authentication")
        .create(json!({ "strategy": "jwt", "accessToken": EXTERNAL_TOKEN }), Params::internal())
        .await
        .unwrap();
    assert_eq!(*users.seen.lock().unwrap(), ["5b0e2a4c-8d1f-4f3a-9c6e-2b7d1a0f9e31"]);
}

#[tokio::test]
async fn logout_revokes_tokens() {
    let auth = builder(&Arc::default()).revocation(Revoked::default()).build();
    let client = TestClient::new(app(&auth).router());
    let login = |client: TestClient| async move {
        let body = json!({ "strategy": "provider", "accessToken": "token-for-this-app" });
        client.post("/authentication").json(&body).send().await.body["accessToken"].as_str().unwrap().to_owned()
    };
    let (first, second) = (login(client.clone()).await, login(client.clone()).await);
    let bearer = |token: &str| format!("Bearer {token}");

    assert_eq!(whoami(&client, &[("authorization", &bearer(&first))]).await.0, StatusCode::OK);
    let res = client.delete("/authentication").header("authorization", bearer(&first)).send().await;
    assert_eq!(res.status, StatusCode::OK);

    let (status, body) = whoami(&client, &[("authorization", &bearer(&first))]).await;
    assert_eq!((status, body["message"].clone()), (StatusCode::UNAUTHORIZED, json!("Token revoked")));
    let res = client.delete("/authentication/x").header("authorization", bearer(&first)).send().await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED, "a revoked token can't log out again");
    let res = client.post("/authentication").json(&json!({ "strategy": "jwt", "accessToken": first })).send().await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED, "nor log in");
    assert_eq!(whoami(&client, &[("authorization", &bearer(&second))]).await.0, StatusCode::OK, "other tokens work");

    // Internal logout with an explicit request.
    let mut params = Params::internal();
    params.insert(Authenticate(Map::from_iter([("accessToken".into(), json!(second.clone()))])));
    let app = app(&auth);
    app.service("authentication").remove_without_id(params).await.unwrap();
    assert_eq!(whoami(&client, &[("authorization", &bearer(&second))]).await.0, StatusCode::UNAUTHORIZED);

    // A server-made request wins over the header on external params too, as in the hook.
    let third = login(client.clone()).await;
    let mut params = Params::new(steelhook::Provider::Rest);
    params.headers.insert("authorization", bearer(&second).parse().unwrap());
    params.insert(Authenticate(Map::from_iter([("accessToken".into(), json!(third.clone()))])));
    let res = app.service("authentication").remove("x", params).await.unwrap();
    assert_eq!(res["accessToken"], third);
    assert_eq!(whoami(&client, &[("authorization", &bearer(&third))]).await.0, StatusCode::UNAUTHORIZED);
}

/// Another wire format: a `Token` scheme and bare tokens, its own message for
/// expired tokens and its own response body.
struct OtherFormat;

impl AuthFormat for OtherFormat {
    fn bearer_token<'a>(&self, authorization: &'a str) -> Option<&'a str> {
        match authorization.split_once(' ') {
            Some((scheme, token)) if scheme == "Token" || scheme.eq_ignore_ascii_case("bearer") => Some(token.trim()),
            Some(_) => None,
            None => Some(authorization),
        }
    }

    fn response(&self, login: &Login<'_>) -> Value {
        json!({ "token": login.access_token, "subject": login.payload.and_then(|p| p.get("sub")) })
    }

    fn token_error(&self, error: TokenError) -> Error {
        match error {
            TokenError::InvalidSignature => Error::not_authenticated("Signature mismatch"),
            other => other.into(),
        }
    }
}

#[tokio::test]
async fn every_part_of_the_format_is_replaceable() {
    let auth = builder(&Arc::default()).format(OtherFormat).build();
    let client = TestClient::new(app(&auth).router());
    for header in [format!("Token {EXTERNAL_TOKEN}"), EXTERNAL_TOKEN.to_owned(), format!("Bearer {EXTERNAL_TOKEN}")] {
        assert_eq!(whoami(&client, &[("authorization", &header)]).await.0, StatusCode::OK, "{header}");
    }
    let tampered = EXTERNAL_TOKEN.replace(".Kw6s", ".Kw6t");
    let (status, body) = whoami(&client, &[("authorization", &tampered)]).await;
    assert_eq!((status, body["message"].clone()), (StatusCode::UNAUTHORIZED, json!("Signature mismatch")));

    let res =
        client.post("/authentication").json(&json!({ "strategy": "jwt", "accessToken": EXTERNAL_TOKEN })).send().await;
    assert_eq!(res.body, json!({ "token": EXTERNAL_TOKEN, "subject": USER }));
    let res = client.delete("/authentication/x").header("authorization", EXTERNAL_TOKEN).send().await;
    assert_eq!((res.status, res.body), (StatusCode::OK, json!({ "token": EXTERNAL_TOKEN, "subject": USER })));
}

#[tokio::test]
async fn tokens_of_another_type_are_refused() {
    let refresh =
        Jwt::new(JwtConfig::hs256(SECRET).audience(AUDIENCE).issuer(ISSUER).typ(Some("refresh".into()))).unwrap();
    let (client, _) = setup();
    let header = format!("Bearer {}", refresh.issue(Some(USER), Map::new()).unwrap());
    let (status, body) = whoami(&client, &[("authorization", &header)]).await;
    assert_eq!((status, body["message"].clone()), (StatusCode::UNAUTHORIZED, json!("Wrong token type")));
}

#[test]
#[should_panic(expected = "authentication strategy `jwt` is added twice")]
fn duplicate_strategies_panic() {
    let _ = Authentication::builder(jwt()).strategy(JwtStrategy::new()).strategy(JwtStrategy::new());
}

#[test]
#[should_panic(expected = "a hook needs at least one strategy")]
fn hooks_need_a_strategy() {
    let _ = builder(&Arc::default()).build().hook(&[]);
}

#[tokio::test]
async fn a_logout_only_service_is_allowed() {
    let auth = builder(&Arc::default()).build();
    let app = App::builder().service("authentication", auth.service(&[])).build();
    let client = TestClient::new(app.router());
    let res =
        client.post("/authentication").json(&json!({ "strategy": "jwt", "accessToken": EXTERNAL_TOKEN })).send().await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    let res =
        client.delete("/authentication/x").header("authorization", format!("Bearer {EXTERNAL_TOKEN}")).send().await;
    assert_eq!(res.status, StatusCode::OK);
}

#[test]
#[should_panic(expected = "OAuth provider `provider` has no client ids")]
fn oauth_needs_client_ids() {
    let _ = OAuthStrategy::new(Provider { client_ids: Vec::new(), entity_calls: Arc::default() });
}
