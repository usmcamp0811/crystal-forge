//! OIDC authentication endpoints.
//!
//! These endpoints handle the OAuth2 authorization code flow:
//! 1. /api/auth/oidc/login - Initiates OIDC flow, redirects to provider
//! 2. /api/auth/oidc/callback - Handles provider redirect, exchanges code for tokens

use axum::{
    extract::{ConnectInfo, Extension, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use openidconnect::{
    AuthorizationCode, ClientId, ClientSecret, CsrfToken, Nonce, PkceCodeChallenge, RedirectUrl,
    RequestTokenError, Scope, StandardErrorResponse, TokenResponse,
    core::{CoreAuthenticationFlow, CoreClient, CoreErrorResponseType},
    reqwest::async_http_client,
};
use serde::Deserialize;
use sqlx::PgPool;
use std::net::SocketAddr;
use std::sync::Arc;

use crate::auth::oidc::{
    ClaimExtractor, JwksCache, JwtValidator, OidcProviderMetadata, OidcSession, OidcSessionStore,
};
use crate::config::{OidcConfig, ServerConfig};
use crate::handlers::api::auth_session::{establish_user_session, resolve_client_ip};
use crate::queries::auth_identity::{
    AuthIdentityRepository, AuthRepositoryError, create_user_and_bind_external_identity,
    get_user_by_id,
};
use crate::queries::oidc_entitlements::{
    ReconciliationOutcome, reconcile, reserve_entitlement_generation,
};

/// Shared OIDC client state.
#[derive(Clone)]
pub struct OidcClientState {
    pub client: CoreClient,
    pub config: OidcConfig,
    pub claim_extractor: ClaimExtractor,
    pub jwt_validator: JwtValidator,
    pub jwks_cache: JwksCache,
    pub session_store: OidcSessionStore,
}

impl OidcClientState {
    /// Initialize OIDC client from configuration.
    pub async fn new(config: OidcConfig) -> anyhow::Result<Self> {
        // Discover provider metadata
        let provider_metadata = OidcProviderMetadata::discover(&config.issuer_url).await?;

        // Get JWKS URI before moving metadata
        let jwks_uri = provider_metadata.jwks_uri();

        // Create OIDC client
        let client = CoreClient::from_provider_metadata(
            provider_metadata.metadata,
            ClientId::new(config.client_id.clone()),
            Some(ClientSecret::new(config.client_secret.clone())),
        )
        .set_redirect_uri(RedirectUrl::new(config.redirect_uri.clone())?);

        let claim_extractor = ClaimExtractor::new(config.claims.clone());
        let jwt_validator = JwtValidator::new(config.issuer_url.clone(), config.client_id.clone());
        let jwks_cache = JwksCache::new(jwks_uri.clone(), None); // Use default 1-hour TTL
        let session_store = OidcSessionStore::new(None); // Use default 10-minute TTL

        Ok(Self {
            client,
            config,
            claim_extractor,
            jwt_validator,
            jwks_cache,
            session_store,
        })
    }
}

/// Initiate OIDC login flow.
///
/// This endpoint redirects the user to the OIDC provider's authorization endpoint.
/// Sets a secure cookie binding the OIDC state to this browser session.
/// Reserves an entitlement generation in the database before redirect and stores
/// it only in the server-side flow session.
///
/// # Errors
/// Returns a database error without redirecting if generation reservation fails.
pub async fn oidc_login(
    Extension(oidc_state): Extension<Arc<OidcClientState>>,
    State(pool): State<PgPool>,
) -> Result<impl IntoResponse, OidcError> {
    let entitlement_generation = reserve_entitlement_generation(&pool)
        .await
        .map_err(|_| OidcError::DatabaseError)?;
    // Generate PKCE challenge and verifier
    let (pkce_challenge, pkce_verifier) = PkceCodeChallenge::new_random_sha256();

    // Generate CSRF token and nonce
    let (auth_url, csrf_token, nonce) = oidc_state
        .client
        .authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .set_pkce_challenge(pkce_challenge)
        .add_scopes(
            oidc_state
                .config
                .scopes
                .iter()
                .map(|s| Scope::new(s.clone())),
        )
        .url();

    // Store CSRF token, nonce, and PKCE verifier in session for validation
    let mut session = OidcSession::new(csrf_token.clone(), nonce, pkce_verifier);
    session.entitlement_generation = Some(entitlement_generation);
    let state_value = csrf_token.secret().clone();
    oidc_state
        .session_store
        .store(state_value.clone(), session)
        .await;

    tracing::info!("Initiating OIDC login flow, redirecting to: {}", auth_url);

    // SECURITY: Bind state to browser session via secure cookie
    // This prevents login CSRF and account confusion attacks
    let is_secure = oidc_state.config.is_secure_context();
    let cookie = create_oidc_state_cookie(&state_value, is_secure);

    // Return redirect with Set-Cookie header.
    Ok((
        StatusCode::FOUND,
        [
            (header::LOCATION, auth_url.to_string()),
            (header::SET_COOKIE, cookie),
        ],
    ))
}

/// Query parameters for OIDC callback.
#[derive(Debug, Deserialize)]
pub struct OidcCallbackParams {
    /// Authorization code from provider
    code: String,

    /// CSRF state token (must match what we sent)
    state: String,

    /// Error code if authentication failed
    error: Option<String>,

    /// Error description
    error_description: Option<String>,
}

/// OIDC callback handler.
///
/// This endpoint receives the authorization code from the OIDC provider,
/// exchanges it for tokens, validates the ID token, and creates a user session.
///
/// **Security**: Validates that the state parameter matches the session cookie
/// to prevent login CSRF and account confusion attacks.
/// Reconciles grants for the provider/sub/issuer-bound identity before issuing
/// session cookies. Reconciliation errors deny login. Unresolved legacy ownership
/// preserves browser login and existing grants without advancing freshness.
/// Valid empty mappings produce OIDC-owned Viewer with no managed memberships.
/// A concurrent first creation serializes by stable identity key. An existing
/// binding found under that lock or an identity-key insertion conflict reloads
/// the winning binding and active user without changing claims or reserving a
/// replacement generation.
/// Other database failures, including username/email conflicts, remain errors.
///
/// **Email**: The ID token must contain an email claim. The `email_verified`
/// claim is tri-state: `true` and absent or `null` continue; only an explicit
/// `false` denies login before any user or identity is created. Microsoft
/// Entra ID never sends the claim. Accepting its absence is safe because the
/// email never selects or links an account; identity is provider/sub/issuer.
/// An `email_verified` value that is not a boolean fails while the
/// `openidconnect` client parses the token response (HTTP 500,
/// `TokenExchangeFailed`), before any user or identity is created.
///
/// # Errors
/// Returns an error when flow, token or nonce validation fails, when the email
/// claim is missing, when the provider sends `email_verified=false`, or when
/// identity binding, active-user reconciliation or session creation fails.
pub async fn oidc_callback(
    Extension(oidc_state): Extension<Arc<OidcClientState>>,
    State(pool): State<PgPool>,
    State(server_config): State<ServerConfig>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(params): Query<OidcCallbackParams>,
) -> Result<impl IntoResponse, OidcError> {
    // Check for errors from provider
    if let Some(error) = params.error {
        let description = params.error_description.unwrap_or_default();
        tracing::error!("OIDC provider error: {} - {}", error, description);
        return Err(OidcError::ProviderError { error, description });
    }

    // SECURITY: Validate state parameter matches session cookie (defense-in-depth)
    // This binds the OAuth2 flow to the browser session, preventing:
    // - Login CSRF attacks (attacker can't force victim to use attacker's account)
    // - Account confusion (multiple concurrent logins don't mix state)
    //
    // NOTE: In HTTP dev environments with SameSite=Lax, browsers may not send cookies
    // on cross-origin redirects (OAuth callback from Keycloak). In these cases, we rely
    // solely on the server-side session store validation (below) which is still secure.
    if let Some(cookie_state) = extract_oidc_state_cookie(&headers) {
        if cookie_state != params.state {
            // Don't log raw state tokens (sensitive values)
            tracing::error!(
                "State mismatch: cookie_len={} param_len={} match=false",
                cookie_state.len(),
                params.state.len()
            );
            return Err(OidcError::StateMismatch);
        }
        tracing::debug!("State cookie validated successfully");
    } else {
        tracing::warn!(
            "OIDC state cookie not present (likely cross-origin redirect in HTTP dev mode); \
             relying on server-side session store validation"
        );
    }

    // Validate CSRF state token and retrieve session
    let session = oidc_state
        .session_store
        .retrieve(&params.state)
        .await
        .ok_or_else(|| {
            // Don't log raw state token (sensitive value)
            tracing::error!(
                "Invalid or expired CSRF state token (len={})",
                params.state.len()
            );
            OidcError::InvalidCsrfToken
        })?;

    tracing::debug!("CSRF state token validated successfully");
    // SECURITY: Never allocate here. A delayed callback must retain its original
    // initiation order, even if its provider token was exchanged much later.
    let entitlement_generation = session
        .entitlement_generation
        .filter(|generation| *generation > 0)
        .ok_or(OidcError::EntitlementReconciliationFailed)?;

    // Exchange authorization code for tokens with PKCE verifier
    tracing::debug!("Exchanging authorization code for tokens");

    let token_response = oidc_state
        .client
        .exchange_code(AuthorizationCode::new(params.code))
        .set_pkce_verifier(session.pkce_verifier)
        .request_async(async_http_client)
        .await
        .map_err(|e| {
            tracing::error!(
                "Token exchange failed: {}",
                describe_token_exchange_error(&e)
            );
            OidcError::TokenExchangeFailed
        })?;

    // Get ID token
    let id_token = token_response.id_token().ok_or(OidcError::MissingIdToken)?;

    // Fetch JWKS for validation (uses cache with 1-hour TTL)
    let jwks = oidc_state.jwks_cache.fetch().await.map_err(|e| {
        tracing::error!("JWKS fetch failed: {}", e);
        OidcError::JwksFetchFailed
    })?;

    // Validate and decode ID token
    // If validation fails due to missing key (kid not found), retry with fresh JWKS
    // This handles provider key rotation scenarios
    let claims = match oidc_state
        .jwt_validator
        .validate_id_token(id_token.to_string().as_str(), &jwks)
    {
        Ok(claims) => claims,
        Err(e) if e.to_string().contains("No matching key found in JWKS") => {
            tracing::warn!(
                "Key not found in cached JWKS, force refreshing (possible key rotation)"
            );

            // Force refresh JWKS cache (bypass TTL) and retry once
            let fresh_jwks = oidc_state.jwks_cache.force_refresh().await.map_err(|e| {
                tracing::error!("JWKS force refresh failed: {}", e);
                OidcError::JwksFetchFailed
            })?;

            oidc_state
                .jwt_validator
                .validate_id_token(id_token.to_string().as_str(), &fresh_jwks)
                .map_err(|e| {
                    tracing::error!("ID token validation failed after JWKS refresh: {}", e);
                    OidcError::InvalidIdToken
                })?
        }
        Err(e) => {
            tracing::error!("ID token validation failed: {}", e);
            return Err(OidcError::InvalidIdToken);
        }
    };

    // Validate nonce (protects against token replay attacks)
    // The nonce claim might be in custom_claims
    let token_nonce = claims
        .custom_claims
        .get("nonce")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            tracing::error!("ID token missing nonce claim");
            OidcError::MissingNonce
        })?;

    if token_nonce != session.nonce.secret() {
        // Don't log raw nonce values (sensitive)
        tracing::error!(
            "Nonce mismatch: expected_len={} token_len={} match=false",
            session.nonce.secret().len(),
            token_nonce.len()
        );
        return Err(OidcError::InvalidNonce);
    }

    tracing::debug!("Nonce validated successfully");

    // Extract user info from claims
    // Pass typed fields first, then custom claims for fallback
    let user_info = oidc_state
        .claim_extractor
        .extract_user_info(
            claims.email.clone(),
            claims.email_verified,
            claims.name.clone(),
            claims.given_name.clone(),
            claims.family_name.clone(),
            claims.preferred_username.clone(),
            &claims.custom_claims,
            claims.sub.clone(),
        )
        .map_err(|e| {
            tracing::error!("Claim extraction failed: {}", e);
            OidcError::ClaimExtractionFailed
        })?;

    tracing::info!(
        "User authenticated via OIDC: {} ({})",
        user_info.email.as_deref().unwrap_or("no-email"),
        user_info.subject
    );

    let email = user_info.email.as_ref().ok_or(OidcError::MissingEmail)?;

    // SECURITY: Reject only an explicit `email_verified=false`. Accept an absent
    // claim because some providers (Microsoft Entra ID) never send it.
    // Accepting it is safe because the account is selected by (provider, sub,
    // issuer) below, never by email, and an email collision fails creation
    // rather than linking. Email is profile and notification data only.
    match user_info.email_verified {
        Some(false) => {
            tracing::error!(
                "Email not verified by provider (email_verified=false) - rejecting authentication"
            );
            return Err(OidcError::UnverifiedEmail);
        }
        Some(true) => tracing::debug!("Email verified by provider"),
        None => tracing::debug!("Provider sent no email_verified claim; email is unverified"),
    }

    // SECURITY: Bind account using stable OIDC identity (sub + iss), NOT email
    // This prevents account takeover when emails are reassigned at the provider level
    //
    // Attack scenarios prevented:
    // 1. User alice@example.com authenticates → Creates account A
    // 2. Alice leaves company, email reassigned to Bob at provider
    // 3. Bob authenticates with alice@example.com
    //    - Email-based: Bob gets account A (Alice's account) ❌
    //    - Subject-based: Bob gets new account B (correct) ✅
    //
    // Using (provider_key, subject, tenant_discriminator) as unique identity
    let auth_repo = AuthIdentityRepository::new(&pool);
    let provider_key = "oidc"; // Generic OIDC provider
    let subject = &user_info.subject;
    let tenant_discriminator = Some(claims.iss.as_str()); // Use issuer as tenant

    // Find existing identity binding
    let external_identity = auth_repo
        .find_external_identity(provider_key, subject, tenant_discriminator)
        .await
        .map_err(|e| {
            tracing::error!("Failed to find external identity: {}", e);
            OidcError::DatabaseError
        })?;

    let user = match external_identity {
        Some(identity) => {
            // Existing OIDC identity found - load the linked user
            tracing::debug!(
                "Existing OIDC identity found: provider={} subject={} user_id={}",
                provider_key,
                subject,
                identity.user_id
            );

            get_user_by_id(&pool, identity.user_id).await.map_err(|e| {
                tracing::error!("Failed to load user for identity: {}", e);
                OidcError::DatabaseError
            })?
        }
        None => {
            // New OIDC identity - create user and bind identity atomically
            tracing::info!("New OIDC identity, creating user: email={}", email);

            let claims_json = serde_json::to_value(&user_info.custom_claims)
                .unwrap_or_else(|_| serde_json::json!({}));
            let creation = create_user_and_bind_external_identity(
                &pool,
                email,
                user_info.display_name.as_deref(),
                provider_key,
                subject,
                tenant_discriminator,
                claims_json,
            )
            .await;
            match creation {
                Ok(created) => created,
                Err(error) if is_identity_creation_conflict(&error) => {
                    // CONCURRENCY: Only the stable identity key can select a
                    // winning account. Creation either found an existing binding
                    // before inserting a user or rolled back user/preferences.
                    // Its creation lock is released before reconciliation.
                    // Retain this flow's original generation;
                    // reconciliation still fences stale or invalid evidence.
                    let winner = auth_repo
                        .find_external_identity(provider_key, subject, tenant_discriminator)
                        .await
                        .map_err(|_| OidcError::DatabaseError)?
                        .ok_or(OidcError::DatabaseError)?;
                    get_user_by_id(&pool, winner.user_id)
                        .await
                        .map_err(|_| OidcError::DatabaseError)?
                }
                Err(error) => {
                    tracing::error!("Failed to create user/identity binding: {}", error);
                    return Err(OidcError::DatabaseError);
                }
            }
        }
    };

    if !user.is_active {
        return Err(OidcError::EntitlementReconciliationFailed);
    }

    // SECURITY: Reload the binding by provider/sub/issuer, including after atomic
    // creation. Never select an identity by email or assume a user's identity ID.
    let identity = auth_repo
        .find_external_identity(provider_key, subject, tenant_discriminator)
        .await
        .map_err(|_| OidcError::DatabaseError)?
        .filter(|identity| identity.user_id == user.id)
        .ok_or(OidcError::DatabaseError)?;

    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);

    let ip_address = resolve_client_ip(addr, &headers, &server_config.trusted_proxy_cidrs)
        .map(|ip| ip.to_string());

    let groups = oidc_state
        .claim_extractor
        .extract_authoritative_groups(&claims.custom_claims);
    if let Err(reason) = &groups {
        // DIAGNOSTICS: Name the configured claim, never its values. A missing
        // claim listed in `_claim_names` is a distributed claim (OIDC Core
        // 5.6.2), which the provider sends instead of large group lists.
        let roles_claim = oidc_state.config.claims.roles_claim.as_str();
        let distributed = claims
            .custom_claims
            .get("_claim_names")
            .and_then(|names| names.get(roles_claim))
            .is_some();
        tracing::warn!(
            user_id = %user.id,
            roles_claim,
            reason = %reason,
            distributed_claim = distributed,
            "OIDC group evidence is missing or invalid; managed login will be denied. \
             Check that the provider sends the configured roles claim in the ID token"
        );
    }
    let claims_json = serde_json::to_value(&claims.custom_claims)
        .map_err(|_| OidcError::ClaimExtractionFailed)?;
    // SECURITY: Pass invalid evidence through so the reconciler durably denies
    // freshness. Only it may write OIDC grants. Valid empty mappings replace the
    // managed source with OIDC-owned Viewer and no environment memberships.
    match reconcile(
        &pool,
        user.id,
        identity.id,
        entitlement_generation,
        groups,
        &claims_json,
    )
    .await
    .map_err(|error| {
        // Reconciler errors carry fixed reasons and database errors, not claim
        // values or credentials. `{:#}` keeps the whole context chain.
        tracing::warn!(
            user_id = %user.id,
            error = %format!("{error:#}"),
            "OIDC entitlement reconciliation failed"
        );
        OidcError::EntitlementReconciliationFailed
    })? {
        ReconciliationOutcome::Reconciled => {}
        ReconciliationOutcome::LegacyUnresolved => {
            // COMPATIBILITY: Preserve existing grants and browser login while
            // explicit ownership classification blocks fresh PAT eligibility.
            tracing::info!(user_id = %user.id, "OIDC grant ownership remains unresolved");
        }
    }

    let session_cookies = establish_user_session(&pool, user.id, user_agent, ip_address, "oidc")
        .await
        .map_err(|_| OidcError::SessionCreationFailed)?;

    tracing::info!(
        "User authenticated via OIDC: user_id={} email={}",
        user.id,
        user.email
    );

    // Redirect to dashboard with authenticated session cookies.
    let mut response = Response::builder()
        .status(StatusCode::FOUND)
        .header(header::LOCATION, "/")
        .body(axum::body::Body::empty())
        .unwrap();

    let is_secure = oidc_state.config.is_secure_context();
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_static(delete_oidc_state_cookie(is_secure)),
    );
    response
        .headers_mut()
        .append(header::SET_COOKIE, session_cookies.session_cookie);
    response
        .headers_mut()
        .append(header::SET_COOKIE, session_cookies.csrf_cookie);

    Ok(response)
}

/// Describes a failed authorization-code exchange for the server log.
///
/// The library's own message for a provider error is only "Server returned
/// error response". This adds the OAuth `error` code and `error_description`
/// (for Microsoft Entra ID, an `AADSTS` code with trace and correlation IDs),
/// which identify causes such as a reused or expired code or a bad client
/// secret.
///
/// SECURITY: Never include a response body. A body that fails to parse can
/// hold access or ID tokens, so a parse failure reports only the JSON path.
fn describe_token_exchange_error<RE: std::error::Error + 'static>(
    error: &RequestTokenError<RE, StandardErrorResponse<CoreErrorResponseType>>,
) -> String {
    match error {
        RequestTokenError::ServerResponse(response) => format!(
            "provider returned error={} description={}",
            response.error(),
            response
                .error_description()
                .map_or("(none)", String::as_str)
        ),
        RequestTokenError::Request(source) => format!("token request failed: {source}"),
        RequestTokenError::Parse(source, _body) => format!(
            "token response could not be parsed at path `{}`",
            source.path()
        ),
        RequestTokenError::Other(message) => format!("token exchange failed: {message}"),
    }
}

// The typed conflict comes only from the exact key recheck under the creation
// lock. PostgreSQL names the unique index in the constraint field for creators
// that do not use that lock. User email/name collisions and all other database
// failures must remain errors, not linking.
fn is_identity_creation_conflict(error: &AuthRepositoryError) -> bool {
    matches!(error, AuthRepositoryError::IdentityAlreadyBound)
        || matches!(error, AuthRepositoryError::Database(sqlx::Error::Database(database))
        if database.code().as_deref() == Some("23505")
            && database.constraint() == Some("idx_external_identities_provider_subject_tenant"))
}

/// Generate the OIDC state cookie name based on security context.
///
/// In production (HTTPS), uses `__Host-oidc-state` prefix for enhanced security.
/// In development (HTTP), uses `oidc-state` to avoid browser rejection.
fn oidc_state_cookie_name(is_secure: bool) -> &'static str {
    if is_secure {
        "__Host-oidc-state"
    } else {
        "oidc-state"
    }
}

/// Create an OIDC state cookie string with appropriate security attributes.
///
/// **Security Note**: In production (HTTPS), uses:
/// - `__Host-` prefix (requires HTTPS, Path=/, no Domain)
/// - `Secure` flag
/// - `HttpOnly` flag
/// - `SameSite=None` (allows cross-origin OAuth redirects)
///
/// In development (HTTP), uses:
/// - Regular cookie name without `__Host-` prefix
/// - No `Secure` flag (browsers reject Secure cookies on HTTP)
/// - No `SameSite` attribute (SameSite=None requires Secure)
///
/// Note: The cookie is defense-in-depth. Primary CSRF protection comes from
/// server-side session store validation.
fn create_oidc_state_cookie(state_value: &str, is_secure: bool) -> String {
    let cookie_name = oidc_state_cookie_name(is_secure);
    if is_secure {
        // Production HTTPS: Use SameSite=None to allow OAuth redirects from IdP
        format!(
            "{}={}; Path=/; Secure; HttpOnly; SameSite=None; Max-Age=600",
            cookie_name, state_value
        )
    } else {
        // Development HTTP: Omit SameSite (defaults to Lax behavior, but not enforced)
        // SameSite=None requires Secure flag, which we can't use on HTTP
        format!(
            "{}={}; Path=/; HttpOnly; Max-Age=600",
            cookie_name, state_value
        )
    }
}

/// Create a cookie deletion string for the OIDC state cookie.
fn delete_oidc_state_cookie(is_secure: bool) -> &'static str {
    if is_secure {
        "__Host-oidc-state=; Path=/; Secure; HttpOnly; SameSite=None; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT"
    } else {
        "oidc-state=; Path=/; HttpOnly; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT"
    }
}

/// Extract OIDC state from cookie (tries both secure and non-secure names).
fn extract_oidc_state_cookie(headers: &HeaderMap) -> Option<String> {
    let cookie_header = headers.get(header::COOKIE)?.to_str().ok()?;

    // Try both cookie names (secure and non-secure)
    for prefix in ["__Host-oidc-state=", "oidc-state="] {
        if let Some(value) = cookie_header
            .split(';')
            .find_map(|cookie| cookie.trim().strip_prefix(prefix).map(|v| v.to_string()))
        {
            return Some(value);
        }
    }

    None
}

/// OIDC error responses.
#[derive(Debug)]
pub enum OidcError {
    ProviderError {
        error: String,
        description: String,
    },
    MissingStateCookie,
    StateMismatch,
    InvalidCsrfToken,
    TokenExchangeFailed,
    MissingIdToken,
    JwksFetchFailed,
    InvalidIdToken,
    MissingNonce,
    InvalidNonce,
    ClaimExtractionFailed,
    MissingEmail,
    UnverifiedEmail,
    RoleAssignmentFailed,
    /// Entitlement evidence or its atomic reconciliation failed; no session issues.
    EntitlementReconciliationFailed,
    SessionCreationFailed,
    DatabaseError,
}

impl IntoResponse for OidcError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            OidcError::ProviderError { error, description } => (
                StatusCode::BAD_REQUEST,
                format!("OIDC provider error: {} - {}", error, description),
            ),
            OidcError::MissingStateCookie => (
                StatusCode::BAD_REQUEST,
                "Missing OIDC state cookie - login session not found".to_string(),
            ),
            OidcError::StateMismatch => (
                StatusCode::BAD_REQUEST,
                "State mismatch - possible login CSRF attack".to_string(),
            ),
            OidcError::InvalidCsrfToken => (
                StatusCode::BAD_REQUEST,
                "Invalid or expired CSRF state token".to_string(),
            ),
            OidcError::TokenExchangeFailed => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to exchange authorization code for tokens".to_string(),
            ),
            OidcError::MissingIdToken => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "OIDC provider did not return an ID token".to_string(),
            ),
            OidcError::JwksFetchFailed => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch JWKS from provider".to_string(),
            ),
            OidcError::InvalidIdToken => (
                StatusCode::UNAUTHORIZED,
                "ID token validation failed".to_string(),
            ),
            OidcError::MissingNonce => (
                StatusCode::UNAUTHORIZED,
                "ID token missing nonce claim".to_string(),
            ),
            OidcError::InvalidNonce => (
                StatusCode::UNAUTHORIZED,
                "Nonce validation failed - possible token replay attack".to_string(),
            ),
            OidcError::ClaimExtractionFailed => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to extract claims from ID token".to_string(),
            ),
            OidcError::MissingEmail => (
                StatusCode::BAD_REQUEST,
                "User email not found in OIDC claims".to_string(),
            ),
            OidcError::UnverifiedEmail => (
                StatusCode::FORBIDDEN,
                "Email not verified by OIDC provider - cannot create/link account".to_string(),
            ),
            OidcError::RoleAssignmentFailed => (
                StatusCode::FORBIDDEN,
                "No valid OIDC role mapping found for user".to_string(),
            ),
            OidcError::EntitlementReconciliationFailed => (
                StatusCode::FORBIDDEN,
                "OIDC entitlement reconciliation failed".to_string(),
            ),
            OidcError::SessionCreationFailed => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Authenticated but failed to create session".to_string(),
            ),
            OidcError::DatabaseError => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Database error during user lookup/creation".to_string(),
            ),
        };

        (status, message).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_exchange_error_names_the_provider_error_code_and_description() {
        let error: RequestTokenError<std::io::Error, _> =
            RequestTokenError::ServerResponse(StandardErrorResponse::new(
                CoreErrorResponseType::InvalidGrant,
                Some("AADSTS54005: OAuth2 Authorization code was already redeemed.".to_string()),
                None,
            ));
        assert_eq!(
            describe_token_exchange_error(&error),
            "provider returned error=invalid_grant \
             description=AADSTS54005: OAuth2 Authorization code was already redeemed."
        );

        let error: RequestTokenError<std::io::Error, _> = RequestTokenError::ServerResponse(
            StandardErrorResponse::new(CoreErrorResponseType::InvalidClient, None, None),
        );
        assert_eq!(
            describe_token_exchange_error(&error),
            "provider returned error=invalid_client description=(none)"
        );
    }

    #[test]
    fn oidc_state_cookie_uses_host_prefix_in_secure_context() {
        assert_eq!(oidc_state_cookie_name(true), "__Host-oidc-state");
        assert_eq!(oidc_state_cookie_name(false), "oidc-state");
    }

    #[test]
    fn oidc_state_cookie_includes_secure_flag_in_secure_context() {
        let secure_cookie = create_oidc_state_cookie("test-state", true);
        assert!(secure_cookie.contains("__Host-oidc-state="));
        assert!(secure_cookie.contains("Secure"));
        assert!(secure_cookie.contains("HttpOnly"));
        assert!(secure_cookie.contains("SameSite=None"));
    }

    #[test]
    fn oidc_state_cookie_omits_secure_and_samesite_in_insecure_context() {
        let insecure_cookie = create_oidc_state_cookie("test-state", false);
        assert!(insecure_cookie.contains("oidc-state="));
        assert!(!insecure_cookie.contains("__Host-"));
        assert!(!insecure_cookie.contains("Secure"));
        assert!(insecure_cookie.contains("HttpOnly"));
        assert!(!insecure_cookie.contains("SameSite"));
    }

    #[test]
    fn delete_oidc_state_cookie_matches_context() {
        let secure_delete = delete_oidc_state_cookie(true);
        assert!(secure_delete.contains("__Host-oidc-state="));
        assert!(secure_delete.contains("Max-Age=0"));

        let insecure_delete = delete_oidc_state_cookie(false);
        assert!(insecure_delete.contains("oidc-state="));
        assert!(!insecure_delete.contains("__Host-"));
        assert!(insecure_delete.contains("Max-Age=0"));
    }

    #[test]
    fn extract_oidc_state_cookie_handles_both_formats() {
        use axum::http::HeaderMap;

        // Test secure cookie
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("__Host-oidc-state=secure-value; other=cookie"),
        );
        assert_eq!(
            extract_oidc_state_cookie(&headers),
            Some("secure-value".to_string())
        );

        // Test non-secure cookie
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("oidc-state=insecure-value; other=cookie"),
        );
        assert_eq!(
            extract_oidc_state_cookie(&headers),
            Some("insecure-value".to_string())
        );

        // Test missing cookie
        let headers = HeaderMap::new();
        assert_eq!(extract_oidc_state_cookie(&headers), None);
    }
}
