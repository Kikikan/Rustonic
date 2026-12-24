//! The OpenID Connect client: authorization code flow with PKCE, state and nonce.

use std::error::Error;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use openidconnect::core::{
    CoreAuthenticationFlow, CoreClient, CoreClientAuthMethod, CoreIdToken, CoreIdTokenVerifier,
    CoreProviderMetadata,
};
use openidconnect::{
    AuthType, AuthorizationCode, ClaimsVerificationError, ClientId, ClientSecret, CsrfToken,
    IssuerUrl, Nonce, OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope,
    TokenResponse,
};
use serde_json::{Map, Value};

use crate::config::{self, Config, check_secure_url};
use crate::db::sessions::PendingLogin;

const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_USERNAME_LENGTH: usize = 100;

type Claims = Map<String, Value>;

/// Why the provider could not confirm who the user is. The texts are for the log and contain no
/// tokens.
#[derive(Debug)]
pub enum OidcError {
    /// The provider could not be reached or did not answer as expected.
    Provider(String),
    /// A token or claim failed a check.
    Untrusted(String),
}

/// What to remember until the browser comes back, and where to send it.
pub struct Start {
    pub url: String,
    pub state: String,
    pub login: PendingLogin,
}

/// A person the provider has confirmed.
#[derive(Debug, PartialEq)]
pub struct Identity {
    pub subject: String,
    pub username: Option<String>,
    /// `None` if the provider did not send the claim.
    pub groups: Option<Vec<String>>,
}

/// Why a confirmed person may not use this server.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    GroupsMissing,
    NotInGroup,
}

pub struct Oidc {
    config: Arc<Config>,
    issuer: IssuerUrl,
    callback: RedirectUrl,
    http: reqwest::Client,
    /// Loaded on first use, so that the server starts while the provider is down.
    provider: Mutex<Option<Arc<CoreProviderMetadata>>>,
}

impl Oidc {
    pub fn new(config: Arc<Config>) -> Result<Self, Box<dyn Error>> {
        let issuer = IssuerUrl::new(config.oidc.issuer.clone())?;
        let callback = RedirectUrl::new(format!("{}/auth/callback", config.public_url))?;
        let http = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            // Following redirects could send the client secret to another server.
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            config,
            issuer,
            callback,
            http,
            provider: Mutex::new(None),
        })
    }

    fn settings(&self) -> &config::Oidc {
        &self.config.oidc
    }

    fn client_id(&self) -> ClientId {
        ClientId::new(self.settings().client_id.clone())
    }

    async fn provider(&self) -> Result<Arc<CoreProviderMetadata>, OidcError> {
        let known = self
            .provider
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        match known {
            Some(provider) => Ok(provider),
            None => self.load_provider().await,
        }
    }

    /// Reads the discovery document and the signing keys, and remembers them.
    async fn load_provider(&self) -> Result<Arc<CoreProviderMetadata>, OidcError> {
        let provider = CoreProviderMetadata::discover_async(self.issuer.clone(), &self.http)
            .await
            .map_err(|error| OidcError::Provider(describe("discovery failed", &error)))?;
        let endpoints = [
            Some(provider.authorization_endpoint().as_str()),
            provider.token_endpoint().map(|url| url.as_str()),
            provider.userinfo_endpoint().map(|url| url.as_str()),
        ];
        for endpoint in endpoints.into_iter().flatten() {
            check_secure_url(endpoint).map_err(|problem| {
                OidcError::Provider(format!("provider endpoint {endpoint}: {problem}"))
            })?;
        }
        let provider = Arc::new(provider);
        *self.provider.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&provider));
        Ok(provider)
    }

    pub async fn start(&self) -> Result<Start, OidcError> {
        let provider = self.provider().await?;
        let client =
            CoreClient::from_provider_metadata((*provider).clone(), self.client_id(), None)
                .set_redirect_uri(self.callback.clone());
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let scopes = self.settings().scopes.iter();
        let (url, state, nonce) = client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                || CsrfToken::new_random_len(32),
                || Nonce::new_random_len(32),
            )
            // The library adds `openid` itself.
            .add_scopes(
                scopes
                    .filter(|scope| *scope != "openid")
                    .map(|scope| Scope::new(scope.clone())),
            )
            .set_pkce_challenge(challenge)
            .url();
        Ok(Start {
            url: url.into(),
            state: state.into_secret(),
            login: PendingLogin {
                nonce: nonce.secret().clone(),
                pkce_verifier: verifier.into_secret(),
            },
        })
    }

    /// Exchanges the code from the callback and checks everything the provider says.
    pub async fn finish(&self, code: String, login: PendingLogin) -> Result<Identity, OidcError> {
        let provider = self.provider().await?;
        let secret = ClientSecret::new(self.settings().client_secret.expose().to_owned());
        let client =
            CoreClient::from_provider_metadata((*provider).clone(), self.client_id(), Some(secret))
                .set_redirect_uri(self.callback.clone())
                .set_auth_type(auth_type(
                    provider
                        .token_endpoint_auth_methods_supported()
                        .map(Vec::as_slice),
                )?);
        let tokens = client
            .exchange_code(AuthorizationCode::new(code))
            .map_err(|error| OidcError::Provider(describe("no token endpoint", &error)))?
            .set_pkce_verifier(PkceCodeVerifier::new(login.pkce_verifier))
            .request_async(&self.http)
            .await
            .map_err(|error| OidcError::Provider(describe("token request failed", &error)))?;
        let id_token = tokens
            .id_token()
            .ok_or_else(|| OidcError::Untrusted("the provider sent no ID token".to_owned()))?;

        let nonce = Nonce::new(login.nonce);
        let mut checked = self.check_id_token(&provider, id_token, &nonce);
        if let Err(ClaimsVerificationError::SignatureVerification(_)) = checked {
            // The provider may have changed its signing keys since they were loaded.
            let provider = self.load_provider().await?;
            checked = self.check_id_token(&provider, id_token, &nonce);
        }
        let subject =
            checked.map_err(|error| OidcError::Untrusted(describe("ID token refused", &error)))?;

        let mut claims = id_token_claims(&id_token.to_string())?;
        if let Some(endpoint) = provider.userinfo_endpoint() {
            let access_token = tokens.access_token().secret();
            let userinfo = self.userinfo(endpoint.as_str(), access_token).await?;
            add_userinfo(&mut claims, userinfo, &subject)?;
        }
        Ok(identity(subject, &claims, self.settings()))
    }

    /// Checks signature, issuer, audience, expiry and nonce, and returns the subject.
    fn check_id_token(
        &self,
        provider: &CoreProviderMetadata,
        id_token: &CoreIdToken,
        nonce: &Nonce,
    ) -> Result<String, ClaimsVerificationError> {
        // "Public client" means that the verifier does not know the client secret. It then refuses
        // every signature made with a shared secret and accepts only asymmetric ones.
        let verifier = CoreIdTokenVerifier::new_public_client(
            self.client_id(),
            self.issuer.clone(),
            provider.jwks().clone(),
        )
        .set_allowed_algs(provider.id_token_signing_alg_values_supported().clone());
        let claims = id_token.claims(&verifier, nonce)?;
        Ok(claims.subject().to_string())
    }

    async fn userinfo(&self, endpoint: &str, access_token: &str) -> Result<Claims, OidcError> {
        let failed = |error| OidcError::Provider(describe("userinfo request failed", &error));
        self.http
            .get(endpoint)
            .bearer_auth(access_token)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(failed)?
            .json()
            .await
            .map_err(failed)
    }
}

/// `client_secret_basic` is also the default when the provider does not say.
fn auth_type(methods: Option<&[CoreClientAuthMethod]>) -> Result<AuthType, OidcError> {
    let Some(methods) = methods else {
        return Ok(AuthType::BasicAuth);
    };
    if methods.contains(&CoreClientAuthMethod::ClientSecretBasic) {
        Ok(AuthType::BasicAuth)
    } else if methods.contains(&CoreClientAuthMethod::ClientSecretPost) {
        Ok(AuthType::RequestBody)
    } else {
        Err(OidcError::Provider(
            "the provider supports neither client_secret_basic nor client_secret_post".to_owned(),
        ))
    }
}

/// All claims of a token that has already been checked. The library only keeps the standard ones,
/// but the names of the username and groups claims are configurable.
fn id_token_claims(id_token: &str) -> Result<Claims, OidcError> {
    id_token
        .split('.')
        .nth(1)
        .and_then(|payload| BASE64_URL_SAFE_NO_PAD.decode(payload).ok())
        .and_then(|payload| serde_json::from_slice(&payload).ok())
        .ok_or_else(|| OidcError::Untrusted("the ID token cannot be read".to_owned()))
}

/// Lets the userinfo values win, after checking that they are about the same person.
fn add_userinfo(claims: &mut Claims, userinfo: Claims, subject: &str) -> Result<(), OidcError> {
    if userinfo.get("sub").and_then(Value::as_str) != Some(subject) {
        return Err(OidcError::Untrusted(
            "the userinfo response is about another subject".to_owned(),
        ));
    }
    claims.extend(userinfo.into_iter().filter(|(_, value)| !value.is_null()));
    Ok(())
}

fn identity(subject: String, claims: &Claims, settings: &config::Oidc) -> Identity {
    let username = claims
        .get(&settings.username_claim)
        .and_then(Value::as_str)
        .map(clean_username)
        .filter(|name| !name.is_empty());
    let groups = match claims.get(&settings.groups_claim) {
        Some(Value::String(group)) => Some(vec![group.clone()]),
        Some(Value::Array(groups)) => Some(
            groups
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        ),
        _ => None,
    };
    Identity {
        subject,
        username,
        groups,
    }
}

fn clean_username(name: &str) -> String {
    let name: String = name
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_USERNAME_LENGTH)
        .collect();
    name.trim().to_owned()
}

impl Identity {
    /// Decides whether this person may sign in, and if so, whether as an administrator.
    pub fn authorize(&self, settings: &config::Oidc) -> Result<bool, Refusal> {
        if let Some(allowed) = &settings.allowed_group {
            if self.groups.is_none() {
                return Err(Refusal::GroupsMissing);
            }
            if !self.is_in(allowed) {
                return Err(Refusal::NotInGroup);
            }
        }
        Ok(settings
            .admin_group
            .as_ref()
            .is_some_and(|group| self.is_in(group)))
    }

    /// Without a groups claim, the person is in no group.
    pub fn is_in(&self, group: &String) -> bool {
        self.groups
            .as_ref()
            .is_some_and(|groups| groups.contains(group))
    }
}

/// Joins an error with its causes, because the libraries often put the useful part there.
fn describe(what: &str, error: &dyn Error) -> String {
    let mut text = format!("{what}: {error}");
    let mut cause = error.source();
    while let Some(error) = cause {
        text.push_str(&format!(": {error}"));
        cause = error.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_authentication_follows_the_provider() {
        use CoreClientAuthMethod::{ClientSecretBasic, ClientSecretPost, PrivateKeyJwt};

        let chosen = |methods: Option<&[CoreClientAuthMethod]>| auth_type(methods).ok();
        let is_basic = |auth| matches!(auth, Some(AuthType::BasicAuth));
        assert!(is_basic(chosen(None)));
        assert!(is_basic(chosen(Some(&[
            ClientSecretPost,
            ClientSecretBasic
        ]))));
        assert!(matches!(
            chosen(Some(&[PrivateKeyJwt, ClientSecretPost])),
            Some(AuthType::RequestBody)
        ));
        assert!(chosen(Some(&[PrivateKeyJwt])).is_none());
    }

    #[test]
    fn usernames_are_cleaned() {
        assert_eq!(clean_username(" a\u{0}nn\n "), "ann");
        assert_eq!(clean_username("\t"), "");
        assert_eq!(clean_username(&"x".repeat(200)).len(), MAX_USERNAME_LENGTH);
    }
}
