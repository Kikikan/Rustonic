//! A fake OpenID Connect provider with its own signing keys. It checks what the server sends as
//! strictly as a real one, and can be told to answer wrongly.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD};
use openidconnect::core::{
    CoreHmacKey, CoreJwsSigningAlgorithm as Algorithm, CoreRsaPrivateSigningKey,
};
use openidconnect::{JsonWebKeyId, PrivateSigningKey};
use reqwest::Url;
use rsa::pkcs1::{EncodeRsaPrivateKey, LineEnding};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;

use crate::harness::{CLIENT_SECRET, PUBLIC_URL};

pub const CLIENT_ID: &str = "rustonic";

/// Where a provider puts the username and groups.
#[derive(Clone, Copy, Debug)]
pub enum Flavor {
    /// In the ID token and in userinfo, like Pocket ID.
    Both,
    /// Only in userinfo, like Authelia.
    UserinfoOnly,
    /// Under other names, with the groups as a single string, and without a userinfo endpoint.
    Custom,
}

#[derive(Clone)]
pub struct Options {
    pub flavor: Flavor,
    /// The part of the issuer after the host.
    pub path: &'static str,
    pub auth_method: &'static str,
    /// Replaces the userinfo endpoint in the discovery document.
    pub userinfo_endpoint: Option<&'static str>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            flavor: Flavor::Both,
            path: "",
            auth_method: "client_secret_basic",
            userinfo_endpoint: None,
        }
    }
}

/// How the ID token is signed.
#[derive(Clone, Copy, Debug)]
pub enum Signature {
    Valid,
    /// Claims the right key, but was made with another one.
    WrongKey,
    /// Made with the client secret, which the server must not accept.
    SharedSecret,
    /// `alg: none`
    Missing,
}

/// What the provider will answer for one sign-in.
#[derive(Clone)]
pub struct Answer {
    pub id_token: Value,
    pub userinfo: Value,
    pub signature: Signature,
}

/// The query of the authorization request the server sent the browser to.
pub struct AuthorizationRequest(pub HashMap<String, String>);

impl AuthorizationRequest {
    pub fn parse(url: &str) -> Self {
        Self(
            Url::parse(url)
                .unwrap()
                .query_pairs()
                .into_owned()
                .collect(),
        )
    }

    pub fn state(&self) -> &str {
        &self.0["state"]
    }
}

struct Grant {
    code_challenge: String,
    redirect_uri: String,
    answer: Answer,
}

struct Shared {
    issuer: String,
    options: Options,
    key: &'static CoreRsaPrivateSigningKey,
    grants: HashMap<String, Grant>,
    access_tokens: HashMap<String, Value>,
    counter: u32,
}

pub struct Provider(Arc<Mutex<Shared>>);

type SharedState = State<Arc<Mutex<Shared>>>;

fn new_key(id: &str) -> CoreRsaPrivateSigningKey {
    let key = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap();
    let pem = key.to_pkcs1_pem(LineEnding::LF).unwrap();
    CoreRsaPrivateSigningKey::from_pem(&pem, Some(JsonWebKeyId::new(id.to_owned()))).unwrap()
}

static KEY: LazyLock<CoreRsaPrivateSigningKey> = LazyLock::new(|| new_key("key-1"));
static NEW_KEY: LazyLock<CoreRsaPrivateSigningKey> = LazyLock::new(|| new_key("key-2"));

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

impl Provider {
    pub async fn start(options: Options) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        Self::start_on(listener, options)
    }

    pub fn start_on(listener: TcpListener, options: Options) -> Self {
        let issuer = format!("http://{}{}", listener.local_addr().unwrap(), options.path);
        let base = options.path.trim_end_matches('/').to_owned();
        let shared = Arc::new(Mutex::new(Shared {
            issuer,
            options,
            key: &KEY,
            grants: HashMap::new(),
            access_tokens: HashMap::new(),
            counter: 0,
        }));
        let router = Router::new()
            .route(
                &format!("{base}/.well-known/openid-configuration"),
                get(discovery),
            )
            .route("/jwks", get(jwks))
            .route("/token", post(token))
            .route("/userinfo", get(userinfo))
            .with_state(Arc::clone(&shared));
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self(shared)
    }

    pub fn issuer(&self) -> String {
        self.0.lock().unwrap().issuer.clone()
    }

    /// Replaces the signing key, as providers do from time to time.
    pub fn rotate_key(&self) {
        self.0.lock().unwrap().key = &NEW_KEY;
    }

    /// A correct answer for a person, laid out as this provider does it.
    pub fn answer(
        &self,
        request: &AuthorizationRequest,
        subject: &str,
        name: &str,
        groups: &[&str],
    ) -> Answer {
        let shared = self.0.lock().unwrap();
        let mut id_token = json!({
            "iss": shared.issuer,
            "aud": CLIENT_ID,
            "sub": subject,
            "nonce": request.0["nonce"],
            "iat": now(),
            "exp": now() + 300,
        });
        let mut userinfo = json!({ "sub": subject });
        let add = |target: &mut Value, username: &str, groups_claim: &str, groups: Value| {
            target[username] = name.into();
            target[groups_claim] = groups;
        };
        match shared.options.flavor {
            Flavor::Both => {
                add(&mut id_token, "preferred_username", "groups", json!(groups));
                add(&mut userinfo, "preferred_username", "groups", json!(groups));
            }
            Flavor::UserinfoOnly => {
                add(&mut userinfo, "preferred_username", "groups", json!(groups));
            }
            Flavor::Custom => add(&mut id_token, "login", "role", json!(groups.join(""))),
        }
        Answer {
            id_token,
            userinfo,
            signature: Signature::Valid,
        }
    }

    /// Accepts the authorization request and returns the code for the callback.
    pub fn approve(&self, request: &AuthorizationRequest, answer: Answer) -> String {
        let query = &request.0;
        assert_eq!(query["response_type"], "code");
        assert_eq!(query["client_id"], CLIENT_ID);
        assert_eq!(query["redirect_uri"], format!("{PUBLIC_URL}/auth/callback"));
        assert_eq!(query["code_challenge_method"], "S256");
        let mut scopes: Vec<_> = query["scope"].split(' ').collect();
        scopes.sort_unstable();
        assert_eq!(scopes, ["email", "groups", "openid", "profile"]);

        let mut shared = self.0.lock().unwrap();
        shared.counter += 1;
        let code = format!("authorization-code-{}", shared.counter);
        shared.grants.insert(
            code.clone(),
            Grant {
                code_challenge: query["code_challenge"].clone(),
                redirect_uri: query["redirect_uri"].clone(),
                answer,
            },
        );
        code
    }
}

async fn discovery(State(shared): SharedState) -> Json<Value> {
    let shared = shared.lock().unwrap();
    let origin = Url::parse(&shared.issuer)
        .unwrap()
        .origin()
        .ascii_serialization();
    let mut document = json!({
        "issuer": shared.issuer,
        "authorization_endpoint": format!("{origin}/authorize"),
        "token_endpoint": format!("{origin}/token"),
        "jwks_uri": format!("{origin}/jwks"),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        // Offers the weak algorithms as well; the server must not be talked into using them.
        "id_token_signing_alg_values_supported": ["RS256", "HS256"],
        "token_endpoint_auth_methods_supported": [shared.options.auth_method],
    });
    if !matches!(shared.options.flavor, Flavor::Custom) {
        let own = format!("{origin}/userinfo");
        let endpoint = shared.options.userinfo_endpoint.unwrap_or(&own);
        document["userinfo_endpoint"] = endpoint.into();
    }
    Json(document)
}

async fn jwks(State(shared): SharedState) -> Json<Value> {
    let key = shared.lock().unwrap().key.as_verification_key();
    Json(json!({ "keys": [key] }))
}

async fn token(
    State(shared): SharedState,
    headers: HeaderMap,
    body: String,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let refuse = |error: &str| (StatusCode::BAD_REQUEST, Json(json!({ "error": error })));
    let form: HashMap<String, String> = Url::parse(&format!("http://form/?{body}"))
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
    let mut shared = shared.lock().unwrap();

    let basic = headers.get(AUTHORIZATION).map(|value| {
        let value = value.to_str().unwrap().strip_prefix("Basic ").unwrap();
        let pair = String::from_utf8(BASE64_STANDARD.decode(value).unwrap()).unwrap();
        let (id, secret) = pair.split_once(':').unwrap();
        // Both parts are form-encoded before they are joined.
        let url = Url::parse(&format!("http://form/?id={id}&secret={secret}")).unwrap();
        let decoded: HashMap<_, _> = url.query_pairs().into_owned().collect();
        (decoded["id"].clone(), decoded["secret"].clone())
    });
    let posted = form
        .get("client_secret")
        .map(|secret| (form["client_id"].clone(), secret.clone()));
    let (used, unused) = match shared.options.auth_method {
        "client_secret_basic" => (basic, posted),
        _ => (posted, basic),
    };
    let expected = (CLIENT_ID.to_owned(), CLIENT_SECRET.to_owned());
    if used != Some(expected) || unused.is_some() {
        return Err(refuse("invalid_client"));
    }

    let grant = shared
        .grants
        .remove(&form["code"])
        .ok_or_else(|| refuse("invalid_grant"))?;
    let verifier = form.get("code_verifier").cloned().unwrap_or_default();
    let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(verifier));
    if challenge != grant.code_challenge || form["redirect_uri"] != grant.redirect_uri {
        return Err(refuse("invalid_grant"));
    }

    let access_token = format!("access-token-{}", form["code"]);
    let id_token = sign(&grant.answer, shared.key);
    shared
        .access_tokens
        .insert(access_token.clone(), grant.answer.userinfo);
    Ok(Json(json!({
        "access_token": access_token,
        "token_type": "Bearer",
        "id_token": id_token,
    })))
}

async fn userinfo(
    State(shared): SharedState,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    let shared = shared.lock().unwrap();
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "))
        .and_then(|token| shared.access_tokens.get(token))
        .map(|userinfo| Json(userinfo.clone()))
        .ok_or(StatusCode::UNAUTHORIZED)
}

fn sign(answer: &Answer, key: &CoreRsaPrivateSigningKey) -> String {
    let algorithm = match answer.signature {
        Signature::Valid | Signature::WrongKey => "RS256",
        Signature::SharedSecret => "HS256",
        Signature::Missing => "none",
    };
    let key_id = key.as_verification_key();
    let key_id = serde_json::to_value(&key_id).unwrap()["kid"].clone();
    let header = json!({ "alg": algorithm, "kid": key_id });
    let encode = |value: &Value| BASE64_URL_SAFE_NO_PAD.encode(value.to_string());
    let message = format!("{}.{}", encode(&header), encode(&answer.id_token));
    let bytes = message.as_bytes();
    let signature = match answer.signature {
        Signature::Valid => key.sign(&Algorithm::RsaSsaPkcs1V15Sha256, bytes).unwrap(),
        Signature::WrongKey => NEW_KEY
            .sign(&Algorithm::RsaSsaPkcs1V15Sha256, bytes)
            .unwrap(),
        Signature::SharedSecret => CoreHmacKey::new(CLIENT_SECRET)
            .sign(&Algorithm::HmacSha256, bytes)
            .unwrap(),
        Signature::Missing => Vec::new(),
    };
    format!("{message}.{}", BASE64_URL_SAFE_NO_PAD.encode(signature))
}
