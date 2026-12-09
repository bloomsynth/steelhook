use std::collections::HashMap;
use std::time::Duration;

use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use steelhook::testing::TestClient;
use steelhook::{App, Error, Hooks, Params, Result, Service};
use steelhook_auth::{
    ApiKey, ApiKeyStrategy, Authenticate, Authenticated, Authentication, EntityLoader, Jwt, JwtConfig, JwtStrategy,
    OAuthProvider, OAuthStrategy,
};

const SECRET: &str = "test-secret-not-production";

/// Signed by Node's `jsonwebtoken` 9 with the options Feathers 5 uses for an
/// access token (`typ: access`, issuer `feathers`, a uuid `jti`), audience
/// `https://example.com` and a 100-year lifetime.
const NODE_TOKEN: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6ImFjY2VzcyJ9.eyJpYXQiOjE3OTY4MTk4MTEsImV4cCI6NDk1MjU3OTgxMSwiYXVkIjoiaHR0cHM6Ly9leGFtcGxlLmNvbSIsImlzcyI6ImZlYXRoZXJzIiwic3ViIjoiNjRiN2YwYzJhMWIyYzNkNGU1ZjYwNzE4IiwianRpIjoiMzdjZWFjMGYtMjhjNS00ZGU0LWIzNGUtMDY3NGZhZWQ2OGRhIn0.MggQZ5-1Wx0xWTeh2XbETMLVlzKMZiSKImKKXobOwCw";
const NODE_USER: &str = "64b7f0c2a1b2c3d4e5f60718";

fn jwt() -> Jwt {
    Jwt::new(
        JwtConfig::hs256(SECRET)
            .audience("https://example.com")
            .issuer("feathers")
            .expires_in(Duration::from_secs(365 * 24 * 60 * 60)),
    )
    .unwrap()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct User {
    id: String,
    name: String,
}

struct Users(HashMap<String, User>);

impl EntityLoader for Users {
    type Entity = User;

    async fn load(&self, id: &str, _params: &Params) -> Result<User> {
        self.0.get(id).cloned().ok_or_else(|| Error::not_authenticated("User not found"))
    }
}

struct FakeGoogle;

impl OAuthProvider for FakeGoogle {
    type Entity = User;

    fn name(&self) -> &str {
        "google"
    }

    async fn profile(&self, access_token: &str) -> Result<Value> {
        match access_token {
            "good-google-token" => Ok(json!({ "sub": "g-1", "name": "Alice" })),
            _ => Err(Error::not_authenticated("Could not retrieve profile")),
        }
    }

    async fn entity(&self, profile: Value, _params: &Params) -> Result<(String, User)> {
        let user = User { id: NODE_USER.into(), name: profile["name"].as_str().unwrap().into() };
        Ok((user.id.clone(), user))
    }
}

struct Whoami;

impl Service for Whoami {
    type Id = String;
    type Item = Value;
    type Create = Value;
    type Patch = Value;

    async fn find(&self, params: &Params) -> Result<steelhook::Page<Value>> {
        let auth = params.get::<Authenticated>();
        let me = json!({
            "strategy": auth.map(|a| a.strategy.clone()),
            "user": params.get::<User>().map(|u| u.name.clone()),
            "apiKey": params.get::<ApiKey>().is_some(),
        });
        let query = params.list_query(&steelhook::QuerySpec::new())?;
        Ok(steelhook::Page::new(&query, vec![me], Some(1)))
    }
}

fn setup() -> (App, Authentication) {
    let users = Users(HashMap::from([(NODE_USER.to_owned(), User { id: NODE_USER.into(), name: "Alice".into() })]));
    let auth = Authentication::new(jwt())
        .strategy(JwtStrategy::with_entity(jwt(), users))
        .strategy(ApiKeyStrategy::from_list("key-one, key-two,"))
        .strategy(OAuthStrategy(FakeGoogle));
    let app = App::builder()
        .service("authentication", auth.service(&["jwt", "google"]))
        .service_with("whoami", Whoami, |s| s.hooks(Hooks::new().before(auth.hook(&["jwt", "apiKey"]))))
        .build();
    (app, auth)
}

async fn whoami(client: &TestClient, header: Option<(&str, &str)>) -> (StatusCode, Value) {
    let mut req = client.get("/whoami");
    if let Some((name, value)) = header {
        req = req.header(name, value);
    }
    let res = req.send().await;
    (res.status, if res.status.is_success() { res.body["data"][0].clone() } else { res.body })
}

#[test]
fn verifies_tokens_issued_by_node() {
    let claims = jwt().verify(NODE_TOKEN).unwrap();
    assert_eq!(claims["sub"], NODE_USER);
    assert_eq!(claims["aud"], "https://example.com");
}

#[tokio::test]
async fn authenticate_hook() {
    let (app, _) = setup();
    let client = TestClient::new(app.router());
    let bearer = format!("Bearer {NODE_TOKEN}");
    let jwt_scheme = format!("JWT {NODE_TOKEN}");

    for header in [
        Some(("authorization", bearer.as_str())),
        Some(("authorization", jwt_scheme.as_str())),
        Some(("authorization", NODE_TOKEN)),
    ] {
        let (status, me) = whoami(&client, header).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(me, json!({ "strategy": "jwt", "user": "Alice", "apiKey": false }));
    }

    let (status, me) = whoami(&client, Some(("x-api-key", "key-two"))).await;
    assert_eq!((status, me), (StatusCode::OK, json!({ "strategy": "apiKey", "user": null, "apiKey": true })));

    let unknown_user = jwt().issue(Some("someone-else"), Map::new()).unwrap();
    let unknown_user = format!("Bearer {unknown_user}");
    let tampered = format!("Bearer {}", NODE_TOKEN.replace("MggQZ5", "MggQZ6"));
    for (header, message) in [
        (None, "Not authenticated"),
        (Some(("authorization", "Basic dXNlcjpwYXNz")), "Not authenticated"),
        (Some(("authorization", tampered.as_str())), "invalid signature"),
        (Some(("authorization", unknown_user.as_str())), "User not found"),
        (Some(("x-api-key", "key-three")), "Invalid API key"),
        (Some(("x-api-key", "")), "Not authenticated"),
    ] {
        let (status, body) = whoami(&client, header).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{header:?}");
        assert_eq!(body["message"], message, "{header:?}");
    }
}

#[tokio::test]
async fn internal_calls() {
    let (app, _) = setup();
    let me = app.service("whoami").find(Params::internal()).await.unwrap();
    assert_eq!(me["data"][0]["strategy"], Value::Null, "internal calls skip authentication");

    let mut params = Params::internal();
    params
        .insert(Authenticate(Map::from_iter([("strategy".into(), json!("apiKey")), ("token".into(), json!("nope"))])));
    let err = app.service("whoami").find(params).await.unwrap_err();
    assert_eq!(err.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn login_and_logout() {
    let (app, auth) = setup();
    let client = TestClient::new(app.router());

    let res = client
        .post("/authentication")
        .json(&json!({ "strategy": "google", "accessToken": "good-google-token" }))
        .send()
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{:?}", res.body);
    let token = res.body["accessToken"].as_str().unwrap().to_owned();
    assert_eq!(res.body["user"], json!({ "id": NODE_USER, "name": "Alice" }));
    assert_eq!(res.body["authentication"]["strategy"], "google");
    assert_eq!(res.body["authentication"]["payload"]["sub"], NODE_USER);
    assert_eq!(auth.jwt().verify(&token).unwrap()["iss"], "feathers");

    let (status, me) = whoami(&client, Some(("authorization", &format!("Bearer {token}")))).await;
    assert_eq!((status, me["user"].clone()), (StatusCode::OK, json!("Alice")));

    let res =
        client.post("/authentication").json(&json!({ "strategy": "jwt", "accessToken": NODE_TOKEN })).send().await;
    assert_eq!(res.body["accessToken"], NODE_TOKEN, "a JWT login keeps its token");
    assert_eq!(res.body["user"]["name"], "Alice");

    for (body, message) in [
        (json!({ "strategy": "google", "accessToken": "bad" }), "Could not retrieve profile"),
        (json!({ "strategy": "apiKey", "token": "key-one" }), "Authentication strategy `apiKey` is not allowed"),
        (json!({ "accessToken": NODE_TOKEN }), "No authentication strategy given"),
    ] {
        let res = client.post("/authentication").json(&body).send().await;
        assert_eq!((res.status, res.body["message"].clone()), (StatusCode::UNAUTHORIZED, json!(message)));
    }

    let res = client.delete("/authentication/null").bearer(&token).send().await;
    assert_eq!((res.status, res.body["accessToken"].clone()), (StatusCode::OK, json!(token)));
    assert_eq!(client.delete("/authentication/null").send().await.status, StatusCode::UNAUTHORIZED);
}
