//! Single sign-on (#32). An `IdentityProvider` port sits behind the #18 seam: it
//! turns an externally-asserted identity (a SAML assertion from Microsoft Entra /
//! Okta, or a signed OIDC-style token) into a trusted `Identity`, and users are
//! provisioned just-in-time with the role mapping from #19.
//!
//! Local password login keeps working alongside — SSO is additive. Provider
//! secrets (keys/certs, metadata) live in the vault (#77) or env, never in the
//! repo or API responses. Signature verification is real HMAC-SHA256; `SamlIdp`
//! checks the assertion digest the way a deployment would check the XML signature
//! against the pinned certificate, with the full XML-DSig stack deliberately not
//! vendored.
//!
//! ## Trust model (#508)
//!
//! A verified assertion must be *for us*, *from the configured issuer*, *inside
//! its validity window* and *not seen before*:
//!
//! - **Signature** — HMAC-SHA256 with a key that only this deployment and the
//!   IdP share. The key is `sso.signing_key` (`TATU_SSO_SIGNING_KEY`); the OAuth
//!   *client secret* is a shared credential for every component that performs
//!   the code exchange, so it may only be used as a signing key in test mode and
//!   is refused outright when `TATU_ENV=production` (boot fails with a message
//!   naming the remedy).
//! - **Issuer** (`iss`) and **audience** (`aud`) — a token minted for another
//!   service, or by another issuer, is rejected even with a valid signature.
//! - **Window** (`exp`, `nbf`) — checked with a 60 s clock skew, so a
//!   clock-drifted issuer still works and an expired token never does.
//! - **Replay** — a bounded cache of seen token ids (or `sub`+exp when an IdP
//!   omits `jti`) rejects a re-delivered token for its whole lifetime. SAML
//!   assertions are keyed by their assertion id the same way.
//!
//! The SAML adapter is a statement-level stub: it models the checks an XML-DSig
//! verifier would perform (audience, window, assertion-id replay) without
//! vendoring the XML stack.

use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use thiserror::Error;

use crate::time::*;

#[derive(Debug, Error)]
pub enum SsoError {
    #[error("assertion signature is invalid")]
    BadSignature,
    #[error("assertion payload is invalid")]
    BadAssertion,
    #[error("assertion has expired")]
    Expired,
    #[error("email is missing from the assertion")]
    NoEmail,
    #[error("account is inactive")]
    Inactive,
    #[error("email domain is not allowed for this organisation")]
    DomainNotAllowed,
    #[error("assertion issuer is not trusted")]
    BadIssuer,
    #[error("assertion audience does not name this deployment")]
    BadAudience,
    #[error("assertion is not valid yet")]
    NotYetValid,
    #[error("assertion has already been presented")]
    Replayed,
}

/// A configuration that must not boot (#508).
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SsoConfigError {
    #[error(
        "SSO is configured with the OAuth client secret as its signing key, which is \
test-mode only and refused when TATU_ENV=production. Set a dedicated \
sso.signing_key / TATU_SSO_SIGNING_KEY (shared with the IdP, never with the \
code-exchange components), or remove the SSO configuration."
    )]
    SharedSecretInProduction,
}

/// Clock skew tolerated on `exp`/`nbf`/`NotOnOrAfter` (#508).
pub const CLOCK_SKEW_SECS: i64 = 60;
/// Upper bound on cached token ids. Tokens expire within minutes, so the live
/// set is small; the cap keeps a hostile token stream from growing memory.
const REPLAY_LIMIT: usize = 4096;

/// Bounded, time-pruned set of already-accepted assertion ids (#508).
#[derive(Default)]
struct ReplayCache {
    seen: std::sync::Mutex<std::collections::HashMap<String, i64>>,
}

impl ReplayCache {
    /// Records `key` as used until `expires_at`; false when it was already there.
    fn accept(&self, key: &str, expires_at: i64, now: i64) -> bool {
        let mut seen = match self.seen.lock() {
            Ok(seen) => seen,
            Err(poisoned) => poisoned.into_inner(),
        };
        seen.retain(|_, expires| *expires > now);
        if seen.contains_key(key) {
            return false;
        }
        if seen.len() >= REPLAY_LIMIT
            && let Some(oldest) = seen
                .iter()
                .min_by_key(|(_, expires)| **expires)
                .map(|(k, _)| k.clone())
        {
            seen.remove(&oldest);
        }
        seen.insert(key.to_owned(), expires_at);
        true
    }
}

/// A verified external identity, ready for just-in-time provisioning (#19).
#[derive(Debug, Clone, PartialEq)]
pub struct Identity {
    pub email: String,
    pub name: String,
    /// Provider groups/roles, mapped to our Role by the handler.
    pub groups: Vec<String>,
    pub issuer: String,
}

/// Verifies an externally-signed assertion and extracts the identity.
pub trait IdentityProvider: Send + Sync {
    fn name(&self) -> &str;
    /// `payload` is the raw assertion body (base64url JWT or the SAML
    /// assertion's encoded statement); `signature` is the detached signature
    /// over it.
    fn verify(&self, payload: &str, signature: &str) -> Result<Identity, SsoError>;
}

/// Allowed-email domains (case-insensitive). An empty allow-list **denies
/// every domain** — fail-closed (#260, review A2 residual). An SSO deployment
/// that forgot to set `allowed_domains` must never JIT-provision an arbitrary
/// email domain; `registry_from_vault` refuses to register a provider in that
/// state and warns loudly at boot, and this guard keeps the guarantee even for
/// a directly-constructed adapter. Configured domains behave exactly as before.
fn domain_ok(allow: &[String], email: &str) -> bool {
    !allow.is_empty()
        && email
            .split('@')
            .nth(1)
            .is_some_and(|d| allow.iter().any(|a| a.eq_ignore_ascii_case(d)))
}

// ------------------------------------------------------- signed-token IdP --

/// OIDC-style adapter: `header.payload.signature` compact form, HMAC-SHA256.
/// This models Okta/Microsoft OIDC bearer assertions closely enough to be
/// genuinely verifiable without vendoring a JWKS client (a production adapter
/// would swap the HMAC for RS256 + JWKS behind this same port).
pub struct SignedTokenIdp {
    issuer: String,
    /// Who the token must be addressed to (#508). Defaults to the issuer name;
    /// an OIDC deployment sets `oidc.audience` / `TATU_OIDC_AUDIENCE`.
    audience: String,
    secret: String,
    allowed_domains: Vec<String>,
    replay: ReplayCache,
    now_fn: Box<dyn Fn() -> Timestamp + Send + Sync>,
}

impl SignedTokenIdp {
    #[must_use]
    pub fn new(
        issuer: impl Into<String>,
        secret: impl Into<String>,
        allowed_domains: Vec<String>,
    ) -> Self {
        let issuer = issuer.into();
        Self {
            audience: issuer.clone(),
            issuer,
            secret: secret.into(),
            allowed_domains,
            replay: ReplayCache::default(),
            now_fn: Box::new(Timestamp::now),
        }
    }

    /// The audience this deployment answers to (#508).
    #[must_use]
    pub fn with_audience(mut self, audience: impl Into<String>) -> Self {
        self.audience = audience.into();
        self
    }

    /// Test hook: deterministic clock for expiry behaviour.
    #[must_use]
    pub fn with_clock(mut self, now_fn: impl Fn() -> Timestamp + Send + Sync + 'static) -> Self {
        self.now_fn = Box::new(now_fn);
        self
    }

    /// Builds a signed assertion (used by the stub Idp in tests + demo tool).
    /// `iss`, `aud` and (when unset) `iat`/`jti` are filled from the adapter, so
    /// an issued token always satisfies the checks `verify` enforces.
    #[must_use]
    pub fn issue(&self, claims: &TokenClaims) -> String {
        let mut claims = claims.clone();
        claims.iss = self.issuer.clone();
        claims.aud = self.audience.clone();
        if claims.iat == 0 {
            claims.iat = (self.now_fn)().as_second();
        }
        if claims.jti.is_empty() {
            claims.jti = uuid::Uuid::new_v4().to_string();
        }
        let header = b64(&serde_json::to_vec(
            &serde_json::json!({"alg": "HS256", "iss": self.issuer}),
        )
        .unwrap_or_default());
        let payload = b64(&serde_json::to_vec(&claims).unwrap_or_default());
        let sig = sign(&self.secret, &format!("{header}.{payload}"));
        format!("{header}.{payload}.{sig}")
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenClaims {
    pub sub: String,
    pub email: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub groups: Vec<String>,
    /// Expiry as a unix timestamp (seconds).
    pub exp: i64,
    /// Audience (#508): the deployment this token was minted for.
    #[serde(default)]
    pub aud: String,
    /// Issuer (#508).
    #[serde(default)]
    pub iss: String,
    /// Issued-at, unix seconds (the replay fallback key when `jti` is absent).
    #[serde(default)]
    pub iat: i64,
    /// Not-before, unix seconds; 0 means "no lower bound".
    #[serde(default)]
    pub nbf: i64,
    /// Unique token id: the replay-cache key.
    #[serde(default)]
    pub jti: String,
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn unb64(s: &str) -> Result<Vec<u8>, SsoError> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s)
        .map_err(|_| SsoError::BadAssertion)
}

pub(crate) fn sign(secret: &str, msg: &str) -> String {
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac any key");
    m.update(msg.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(m.finalize().into_bytes())
}

impl IdentityProvider for SignedTokenIdp {
    fn name(&self) -> &str {
        &self.issuer
    }
    fn verify(&self, payload: &str, signature: &str) -> Result<Identity, SsoError> {
        // payload = "header.payload", signature = raw sig (compact split done
        // by callers) OR full compact jwt passed as payload with empty sig.
        let (joined, sig) = if signature.is_empty() {
            let mut parts = payload.rsplitn(2, '.');
            let sig = parts.next().unwrap_or_default().to_string();
            let rest = parts.next().unwrap_or_default();
            (rest.to_string(), sig)
        } else {
            (payload.to_string(), signature.to_string())
        };
        // Constant-time verification via the hmac crate (review A7): compare
        // the decoded tag, never re-encoded strings.
        let tag = unb64(&sig).map_err(|_| SsoError::BadSignature)?;
        let mut m = Hmac::<Sha256>::new_from_slice(self.secret.as_bytes()).expect("hmac any key");
        m.update(joined.as_bytes());
        if m.verify_slice(&tag).is_err() {
            return Err(SsoError::BadSignature);
        }
        let parts: Vec<&str> = joined.split('.').collect();
        if parts.len() != 2 {
            return Err(SsoError::BadAssertion);
        }
        let claims: TokenClaims =
            serde_json::from_slice(&unb64(parts[1])?).map_err(|_| SsoError::BadAssertion)?;
        // A valid signature proves *who* signed, not *what for* (#508): the
        // issuer and audience bind the token to this deployment, the window
        // bounds its life, and the replay cache makes it single-use.
        if claims.iss != self.issuer {
            return Err(SsoError::BadIssuer);
        }
        if claims.aud != self.audience {
            return Err(SsoError::BadAudience);
        }
        let now = (self.now_fn)().as_second();
        if claims.nbf != 0 && claims.nbf > now + CLOCK_SKEW_SECS {
            return Err(SsoError::NotYetValid);
        }
        if claims.exp + CLOCK_SKEW_SECS < now {
            return Err(SsoError::Expired);
        }
        let email = crate::auth::normalise_email(&claims.email).ok_or(SsoError::NoEmail)?;
        if !domain_ok(&self.allowed_domains, &email) {
            return Err(SsoError::DomainNotAllowed);
        }
        let replay_key = if claims.jti.is_empty() {
            // An IdP without `jti` still gets replay protection: the same
            // subject/expiry pair can only be presented once.
            format!("{}:{}", claims.sub, claims.exp)
        } else {
            claims.jti.clone()
        };
        if !self
            .replay
            .accept(&replay_key, claims.exp + CLOCK_SKEW_SECS, now)
        {
            return Err(SsoError::Replayed);
        }
        Ok(Identity {
            email,
            name: claims.name,
            groups: claims.groups,
            issuer: self.issuer.clone(),
        })
    }
}

// ---------------------------------------------------------------- SAML IdP --

/// SAML-2.0-shaped SP adapter (statement-level; stub IdP for tests).
///
/// Review A2: verifying with a key derived from the certificate *fingerprint*
/// is no protection — a fingerprint is public metadata, so anyone holding the
/// IdP certificate could sign arbitrary assertions. The adapter therefore
/// **requires a deployment-shared HMAC secret** (`saml.signing_secret` /
/// `TATU_SAML_SIGNING_SECRET`, vault or env), and the registry refuses to
/// enable SAML without it. When a real XML-DSig verifier attaches to this
/// port the fingerprint becomes the pin input; the port, JIT provisioning and
/// endpoints do not change.
pub struct SamlIdp {
    issuer: String,
    /// The SP entity id the assertion's audience restriction must name (#508).
    audience: String,
    signing_secret: String,
    allowed_domains: Vec<String>,
    replay: ReplayCache,
    now_fn: Box<dyn Fn() -> Timestamp + Send + Sync>,
}

impl SamlIdp {
    #[must_use]
    pub fn new(
        issuer: impl Into<String>,
        signing_secret: impl Into<String>,
        allowed_domains: Vec<String>,
    ) -> Self {
        let issuer = issuer.into();
        Self {
            audience: issuer.clone(),
            issuer,
            signing_secret: signing_secret.into(),
            allowed_domains,
            replay: ReplayCache::default(),
            now_fn: Box::new(Timestamp::now),
        }
    }

    /// The SP entity id this adapter answers to (#508).
    #[must_use]
    pub fn with_audience(mut self, audience: impl Into<String>) -> Self {
        self.audience = audience.into();
        self
    }

    /// Test hook: deterministic clock for the validity window.
    #[must_use]
    pub fn with_clock(mut self, now_fn: impl Fn() -> Timestamp + Send + Sync + 'static) -> Self {
        self.now_fn = Box::new(now_fn);
        self
    }

    /// Digests the assertion statement the way the stub Idp signs it.
    #[must_use]
    pub fn sign_statement(&self, statement: &str) -> String {
        sign(&self.signing_secret, statement)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SamlStatement {
    #[serde(rename = "NameID")]
    name_id: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    groups: Vec<String>,
    #[serde(rename = "NotOnOrAfter")]
    not_on_or_after: i64,
    /// Assertion id (`ID="..."` on the real `<Assertion>`): the replay key.
    #[serde(rename = "AssertionID", default)]
    assertion_id: String,
    /// `<AudienceRestriction>` value (#508).
    #[serde(default)]
    audience: String,
    /// `NotBefore`, unix seconds; 0 means "no lower bound".
    #[serde(rename = "NotBefore", default)]
    not_before: i64,
}

impl IdentityProvider for SamlIdp {
    fn name(&self) -> &str {
        &self.issuer
    }
    fn verify(&self, payload: &str, signature: &str) -> Result<Identity, SsoError> {
        // payload: base64(statement json) — the SAMLResponse body after XML
        // unwrap; signature: HMAC over the decoded statement with the pinned
        // cert fingerprint.
        let statement = String::from_utf8(unb64(payload)?).map_err(|_| SsoError::BadAssertion)?;
        let tag = unb64(signature).map_err(|_| SsoError::BadSignature)?;
        let mut m =
            Hmac::<Sha256>::new_from_slice(self.signing_secret.as_bytes()).expect("hmac any key");
        m.update(statement.as_bytes());
        if m.verify_slice(&tag).is_err() {
            return Err(SsoError::BadSignature);
        }
        let s: SamlStatement =
            serde_json::from_str(&statement).map_err(|_| SsoError::BadAssertion)?;
        // Same four checks as the token adapter (#508): audience, window,
        // replay. The signature alone never decides.
        if s.audience != self.audience {
            return Err(SsoError::BadAudience);
        }
        let now = (self.now_fn)().as_second();
        if s.not_before != 0 && s.not_before > now + CLOCK_SKEW_SECS {
            return Err(SsoError::NotYetValid);
        }
        if s.not_on_or_after + CLOCK_SKEW_SECS < now {
            return Err(SsoError::Expired);
        }
        let email = crate::auth::normalise_email(&s.name_id).ok_or(SsoError::NoEmail)?;
        if !domain_ok(&self.allowed_domains, &email) {
            return Err(SsoError::DomainNotAllowed);
        }
        let replay_key = if s.assertion_id.is_empty() {
            // No assertion id: the identity plus its window still identifies a
            // single-use assertion.
            format!("{}:{}", s.name_id, s.not_on_or_after)
        } else {
            s.assertion_id.clone()
        };
        if !self
            .replay
            .accept(&replay_key, s.not_on_or_after + CLOCK_SKEW_SECS, now)
        {
            return Err(SsoError::Replayed);
        }
        Ok(Identity {
            email,
            name: s.display_name,
            groups: s.groups,
            issuer: self.issuer.clone(),
        })
    }
}

// ---------------------------------------------------------------- registry --

/// Registry of enabled identity providers (#101: shared generic `Registry`;
/// lookup stays case-insensitive, as SSO names always were).
pub type SsoRegistry = crate::providers::Registry<dyn IdentityProvider>;

impl crate::providers::NamedProvider for dyn IdentityProvider {
    fn name(&self) -> &str {
        IdentityProvider::name(self)
    }
}

/// Builds the registry from vault/env, refusing the configurations that must
/// not run in production (#508). `production` is `TATU_ENV=production`.
///
/// Kept separate from [`registry_from_vault`] so the refusal is testable
/// without mutating the process environment.
pub fn build_registry(
    vault: Option<&crate::vault::SecretVault>,
    cfg: &crate::appconfig::AppConfig,
    production: bool,
) -> Result<SsoRegistry, SsoConfigError> {
    let get = |key: &str, env: &str| -> Option<String> {
        crate::providers::resolve_secret(vault, key, env)
    };
    let domains_from = |s: Option<String>| -> Vec<String> {
        s.map(|d| {
            d.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
    };
    // #94: allowed domains resolve env > config.json > vault > none.
    let domains = || {
        let c = cfg.get_csv("sso_allowed_domains", &crate::appconfig::process_env);
        if c.is_empty() {
            domains_from(get("sso.allowed_domains", "TATU_SSO_ALLOWED_DOMAINS"))
        } else {
            c
        }
    };
    let mut providers: Vec<std::sync::Arc<dyn IdentityProvider>> = Vec::new();
    let allowed = domains();

    // #260 (review A2 residual): SSO must fail closed. An empty allow-list
    // means "trust no email domain", so **no** provider is registered and
    // nothing is ever JIT-provisioned — the omission is loud, not permissive.
    // Decision: deny-with-warning, not hard-fail startup. An unset vault key
    // (#77) disables the vault rather than refusing to boot, and SSO is
    // additive (local password login keeps working); aborting the whole server
    // for a partial SSO misconfiguration would take the timesheet offline.
    // Registering nothing also keeps `/auth/sso/providers` honest — the login
    // screen never advertises a provider that can only reject.
    let oidc_secret = get("oidc.client_secret", "TATU_OIDC_CLIENT_SECRET");
    let saml_fingerprint = get("saml.cert_fingerprint", "TATU_SAML_CERT_FINGERPRINT");
    let saml_secret = get("saml.signing_secret", "TATU_SAML_SIGNING_SECRET");
    if allowed.is_empty() {
        if oidc_secret.is_some() || saml_fingerprint.is_some() {
            tracing::error!(
                "SSO is configured (OIDC client secret and/or SAML fingerprint) but \
                 sso_allowed_domains is empty — ALL identity providers are DISABLED \
                 (fail-closed, #260): no email domain is trusted, so no account will be \
                 just-in-time provisioned. Set at least one allowed domain via \
                 TATU_SSO_ALLOWED_DOMAINS, config.json 'sso_allowed_domains', or the \
                 vault key 'sso.allowed_domains'."
            );
        }
        return Ok(SsoRegistry::new(providers));
    }

    // #508: the signing key must be dedicated. The OAuth client secret is
    // shared with every component that performs the code exchange, so it is a
    // test-mode shortcut only — and in production it is a boot failure, not a
    // warning, because a warning is exactly what a deployment never reads.
    let signing_key = get("sso.signing_key", "TATU_SSO_SIGNING_KEY");
    let oidc_secret = match (signing_key, oidc_secret) {
        (Some(key), _) => Some(key),
        (None, Some(secret)) => {
            if production {
                return Err(SsoConfigError::SharedSecretInProduction);
            }
            tracing::warn!(
                "SSO is signing tokens with the OAuth client secret (test mode). Set                  TATU_SSO_SIGNING_KEY (or the vault key sso.signing_key) to a dedicated                  key shared with the IdP before deploying this installation."
            );
            Some(secret)
        }
        (None, None) => None,
    };
    if let Some(secret) = oidc_secret {
        let issuer = get("oidc.issuer", "TATU_OIDC_ISSUER").unwrap_or_else(|| "oidc".to_string());
        let audience = get("oidc.audience", "TATU_OIDC_AUDIENCE").unwrap_or_else(|| issuer.clone());
        providers.push(std::sync::Arc::new(
            SignedTokenIdp::new(issuer, secret, allowed.clone()).with_audience(audience),
        ));
    }
    if saml_fingerprint.is_some() {
        // A2 fail-closed: a public fingerprint alone does NOT enable SAML.
        match saml_secret {
            Some(secret) => {
                let issuer =
                    get("saml.issuer", "TATU_SAML_ISSUER").unwrap_or_else(|| "saml".to_string());
                let audience =
                    get("saml.audience", "TATU_SAML_AUDIENCE").unwrap_or_else(|| issuer.clone());
                providers.push(std::sync::Arc::new(
                    SamlIdp::new(issuer, secret, allowed).with_audience(audience),
                ));
            }
            None => tracing::error!(
                "SAML fingerprint configured but no saml.signing_secret — SAML login \
                 disabled (fingerprint-derived keys are forgeable, review A2)"
            ),
        }
    }
    Ok(SsoRegistry::new(providers))
}

/// Builds the registry from vault/env. Entra/Okta share the OIDC-style secret
/// key; the SAML adapter needs a pinned certificate fingerprint. A production
/// deployment that has no dedicated SSO signing key refuses to boot (#508) —
/// the refusal is deliberate: silently disabling SSO would leave the login screen
/// advertising a provider that can only reject, and silently keeping the shared
/// secret is the vulnerability itself.
///
/// Returns `Err(SsoConfigError::SharedSecretInProduction)` on the refusal rather
/// than panicking: the caller surfaces it with a clear reason and a non-zero
/// exit, never an unstructured crash.
///
/// The lenient callers (the test/dev `AppState::with_session`) read `TATU_ENV`
/// here; the production boot path takes the flag from `main`, which already
/// decided it for the session policy — see [`build_registry`].
pub fn registry_from_vault(
    vault: Option<&crate::vault::SecretVault>,
    cfg: &crate::appconfig::AppConfig,
) -> Result<SsoRegistry, SsoConfigError> {
    let production = std::env::var("TATU_ENV").as_deref() == Ok("production");
    build_registry(vault, cfg, production)
}

/// #19 role mapping: SSO groups decide the role. Admin membership is
/// explicit — never implicit — and everyone else is a member.
pub fn map_role(groups: &[String], admin_group: &str) -> crate::auth::Role {
    if !admin_group.is_empty() && groups.iter().any(|g| g.eq_ignore_ascii_case(admin_group)) {
        crate::auth::Role::Admin
    } else {
        crate::auth::Role::Member
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_token_roundtrip_and_rejections() {
        let idp = SignedTokenIdp::new("okta", "test-secret", vec!["tatutime.test".into()])
            .with_clock(move || jiff::Timestamp::new(1_000_000, 0).unwrap());
        let claims = TokenClaims {
            sub: "u1".into(),
            email: "Alice@tatutime.test".into(),
            name: "Alice".into(),
            groups: vec!["timesheet-admins".into()],
            exp: 1_000_600,
            ..Default::default()
        };
        let token = idp.issue(&claims);
        let id = idp.verify(&token, "").unwrap();
        assert_eq!(id.email, "alice@tatutime.test");
        assert_eq!(id.groups, vec!["timesheet-admins".to_string()]);

        // Tampered payload fails the signature.
        let tampered = {
            let mut parts: Vec<String> = token.split('.').map(str::to_owned).collect();
            let mut body: serde_json::Value =
                serde_json::from_slice(&unb64(&parts[1]).unwrap()).unwrap();
            body["email"] = serde_json::json!("mallory@evil.test");
            parts[1] = b64(&serde_json::to_vec(&body).unwrap());
            parts.join(".")
        };
        assert!(matches!(
            idp.verify(&tampered, ""),
            Err(SsoError::BadSignature)
        ));

        // Expired assertion.
        let expired = TokenClaims {
            exp: 999_400,
            ..claims.clone()
        };
        assert!(matches!(
            idp.verify(&idp.issue(&expired), ""),
            Err(SsoError::Expired)
        ));

        // Disallowed domain.
        let outside = TokenClaims {
            email: "bob@other.test".into(),
            ..claims
        };
        assert!(matches!(
            idp.verify(&idp.issue(&outside), ""),
            Err(SsoError::DomainNotAllowed)
        ));
    }

    #[test]
    fn saml_assertion_is_audience_bound_windowed_and_single_use() {
        // #508: the stub verifier models what an XML-DSig deployment checks —
        // audience restriction, validity window and assertion-id replay — so a
        // captured assertion cannot be replayed hours later.
        let now = 1_000_000;
        let idp = SamlIdp::new(
            "entra",
            "shared-deployment-secret",
            vec!["contoso.test".into()],
        )
        .with_audience("tatutime-sp")
        .with_clock(move || jiff::Timestamp::new(now, 0).unwrap());
        let assertion = |id: &str, audience: &str, offsets: (i64, i64)| {
            serde_json::json!({
                "NameID": "dana@contoso.test",
                "display_name": "Dana",
                "groups": ["engineering"],
                "NotBefore": now + offsets.0,
                "NotOnOrAfter": now + offsets.1,
                "AssertionID": id,
                "audience": audience,
            })
            .to_string()
        };
        let sign_and_verify = |statement: &str| {
            idp.verify(&b64(statement.as_bytes()), &idp.sign_statement(statement))
        };

        let good = assertion("assertion-1", "tatutime-sp", (0, 300));
        let id = sign_and_verify(&good).unwrap();
        assert_eq!(id.email, "dana@contoso.test");
        assert_eq!(id.name, "Dana");

        // The same assertion again is a replay.
        assert!(matches!(sign_and_verify(&good), Err(SsoError::Replayed)));

        // Wrong signature.
        assert!(matches!(
            idp.verify(&b64(good.as_bytes()), "bogus"),
            Err(SsoError::BadSignature)
        ));
        // Minted for another service.
        assert!(matches!(
            sign_and_verify(&assertion("assertion-2", "other-sp", (0, 300))),
            Err(SsoError::BadAudience)
        ));
        // Expired and not-yet-valid.
        assert!(matches!(
            sign_and_verify(&assertion("assertion-3", "tatutime-sp", (-600, -120))),
            Err(SsoError::Expired)
        ));
        assert!(matches!(
            sign_and_verify(&assertion("assertion-4", "tatutime-sp", (600, 900))),
            Err(SsoError::NotYetValid)
        ));
        // Foreign domain rejected even with a valid signature.
        let bad = serde_json::json!({
            "NameID": "eve@phish.example",
            "NotOnOrAfter": now + 300,
            "AssertionID": "assertion-5",
            "audience": "tatutime-sp",
        })
        .to_string();
        assert!(matches!(
            sign_and_verify(&bad),
            Err(SsoError::DomainNotAllowed)
        ));
    }

    #[test]
    fn signed_tokens_are_audience_issuer_window_and_replay_bound() {
        // #508: the signature proves who signed; these bind the token to this
        // deployment, to a lifetime, and to a single use.
        let now = 1_000_000;
        let idp = SignedTokenIdp::new("okta", "test-secret", vec!["tatutime.test".into()])
            .with_audience("tatutime")
            .with_clock(move || jiff::Timestamp::new(now, 0).unwrap());
        let base = TokenClaims {
            sub: "u1".into(),
            email: "alice@tatutime.test".into(),
            exp: now + 300,
            ..Default::default()
        };

        let token = idp.issue(&base);
        assert!(idp.verify(&token, "").is_ok());
        // The same assertion again is a replay.
        assert!(matches!(idp.verify(&token, ""), Err(SsoError::Replayed)));

        // Minted for another service, with a valid signature.
        let other_audience =
            SignedTokenIdp::new("okta", "test-secret", vec!["tatutime.test".into()])
                .with_audience("another-sp")
                .with_clock(move || jiff::Timestamp::new(now, 0).unwrap());
        assert!(matches!(
            idp.verify(&other_audience.issue(&base), ""),
            Err(SsoError::BadAudience)
        ));

        // Minted by another issuer, for this audience.
        let other_issuer = SignedTokenIdp::new("evil", "test-secret", vec!["tatutime.test".into()])
            .with_audience("tatutime")
            .with_clock(move || jiff::Timestamp::new(now, 0).unwrap());
        assert!(matches!(
            idp.verify(&other_issuer.issue(&base), ""),
            Err(SsoError::BadIssuer)
        ));

        // Expired (past the clock skew) and not yet valid.
        let expired = TokenClaims {
            exp: now - CLOCK_SKEW_SECS - 1,
            ..base.clone()
        };
        assert!(matches!(
            idp.verify(&idp.issue(&expired), ""),
            Err(SsoError::Expired)
        ));
        let future = TokenClaims {
            nbf: now + CLOCK_SKEW_SECS + 1,
            ..base.clone()
        };
        assert!(matches!(
            idp.verify(&idp.issue(&future), ""),
            Err(SsoError::NotYetValid)
        ));
        // Inside the skew, both edges still pass.
        let within_skew = TokenClaims {
            exp: now - 1,
            nbf: now + 1,
            ..base
        };
        assert!(idp.verify(&idp.issue(&within_skew), "").is_ok());
    }

    /// The cap bounds memory against a hostile token stream, and eviction must
    /// never be a way to replay a token: the entry that leaves is the one with
    /// the smallest expiry (stale ids are pruned first), while every still-live
    /// id keeps its rejection, and the map never grows past the cap.
    #[test]
    fn the_replay_cache_prunes_the_stalest_id_at_the_limit() {
        let cache = ReplayCache::default();
        let now = Timestamp::now().as_second();
        let expiry = |i: usize| now + 600 + i as i64;
        for i in 0..REPLAY_LIMIT {
            assert!(
                cache.accept(&format!("id-{i}"), expiry(i), now),
                "id-{i} accepted"
            );
        }
        assert_eq!(
            cache.seen.lock().unwrap().len(),
            REPLAY_LIMIT,
            "filled to the cap"
        );

        assert!(
            !cache.accept("id-7", expiry(7), now),
            "a live id inside the cap is still refused"
        );
        // A fresh id is accepted, and the smallest-expiry entry is the one
        // that leaves.
        assert!(
            cache.accept("fresh", now + 3600, now),
            "a fresh id is accepted at the cap"
        );
        assert_eq!(
            cache.seen.lock().unwrap().len(),
            REPLAY_LIMIT,
            "the cap is never exceeded"
        );
        assert!(
            !cache.accept("id-1", expiry(1), now) && !cache.accept("id-4095", expiry(4095), now),
            "the other live ids stay refused"
        );
        assert!(
            cache.accept("id-0", expiry(0), now),
            "the evicted entry is the smallest-expiry one"
        );

        // A hostile stream of new ids cannot grow the map past the cap.
        for i in 0..100 {
            cache.accept(&format!("stream-{i}"), now + 3600, now);
        }
        assert_eq!(
            cache.seen.lock().unwrap().len(),
            REPLAY_LIMIT,
            "bounded under a token stream"
        );
    }

    #[test]
    fn a_dedicated_signing_key_is_required_in_production() {
        // #508: the OAuth client secret is shared with every code-exchange
        // component, so it is a test-mode key. Production refuses to boot on it.
        let dir = tempfile::tempdir().unwrap();
        let vault =
            crate::vault::SecretVault::open(dir.path(), Some("0123456789abcdef0123456789abcdef"))
                .unwrap()
                .unwrap();
        vault
            .put("oidc.client_secret", "shared-client-secret")
            .unwrap();
        vault.put("sso.allowed_domains", "tatutime.test").unwrap();
        let cfg = crate::appconfig::AppConfig::empty();

        assert!(
            build_registry(Some(&vault), &cfg, false).unwrap().enabled(),
            "outside production the shared secret is accepted (with a warning)"
        );
        let refused = match build_registry(Some(&vault), &cfg, true) {
            Ok(_) => panic!("a production boot on the shared secret must be refused"),
            Err(error) => error,
        };
        assert_eq!(refused, SsoConfigError::SharedSecretInProduction);

        // A dedicated key makes the same configuration production-ready, and a
        // token minted with the *client secret* no longer verifies.
        vault
            .put("sso.signing_key", "dedicated-signing-key")
            .unwrap();
        let registry = build_registry(Some(&vault), &cfg, true).unwrap();
        let provider = registry.get("oidc").expect("oidc provider");
        let forged =
            SignedTokenIdp::new("oidc", "shared-client-secret", vec!["tatutime.test".into()]);
        let claims = TokenClaims {
            sub: "attacker".into(),
            email: "attacker@tatutime.test".into(),
            groups: vec!["timesheet-admins".into()],
            exp: Timestamp::now().as_second() + 300,
            ..Default::default()
        };
        assert!(matches!(
            provider.verify(&forged.issue(&claims), ""),
            Err(SsoError::BadSignature)
        ));
    }

    #[test]
    fn admin_group_maps_role() {
        assert_eq!(
            map_role(&["timesheet-admins".into()], "timesheet-admins"),
            crate::auth::Role::Admin
        );
        assert_eq!(
            map_role(&["TIMEsheet-Admins".into()], "timesheet-admins"),
            crate::auth::Role::Admin
        );
        assert_eq!(
            map_role(&["dev".into()], "timesheet-admins"),
            crate::auth::Role::Member
        );
        assert_eq!(map_role(&[], ""), crate::auth::Role::Member); // no implicit admin
    }

    #[test]
    fn empty_allowed_domains_fail_closed_and_configured_domain_succeeds() {
        // #260: an empty allow-list denies every domain. `verify` rejects
        // before the handler can JIT-provision, so no account is ever created.
        let deny_all = SignedTokenIdp::new("okta", "test-secret", vec![]);
        let claims = TokenClaims {
            sub: "u1".into(),
            email: "alice@tatutime.test".into(),
            name: "Alice".into(),
            groups: vec![],
            exp: Timestamp::now().as_second() + 300,
            ..Default::default()
        };
        assert!(matches!(
            deny_all.verify(&deny_all.issue(&claims), ""),
            Err(SsoError::DomainNotAllowed)
        ));

        // A configured matching domain still succeeds (behaviour preserved).
        let allow = SignedTokenIdp::new("okta", "test-secret", vec!["tatutime.test".into()]);
        let id = allow.verify(&allow.issue(&claims), "").unwrap();
        assert_eq!(id.email, "alice@tatutime.test");
    }

    #[test]
    fn registry_refuses_providers_without_allowed_domains() {
        // #260 boot path: even with SSO credentials present, no provider is
        // registered while the allow-list is empty — the omission fails closed
        // instead of trusting every email domain.
        let dir = tempfile::tempdir().unwrap();
        let vault =
            crate::vault::SecretVault::open(dir.path(), Some("0123456789abcdef0123456789abcdef"))
                .unwrap()
                .unwrap();
        vault.put("oidc.client_secret", "stub-secret").unwrap();
        let cfg = crate::appconfig::AppConfig::empty();
        let registry = registry_from_vault(Some(&vault), &cfg).unwrap();
        assert!(
            !registry.enabled(),
            "no allowed domains configured => no SSO provider is registered"
        );

        // Once a domain is configured the provider is enabled as before.
        vault.put("sso.allowed_domains", "tatutime.test").unwrap();
        let registry = registry_from_vault(Some(&vault), &cfg).unwrap();
        assert!(registry.enabled());
        assert_eq!(registry.names(), vec!["oidc".to_string()]);
    }
}
