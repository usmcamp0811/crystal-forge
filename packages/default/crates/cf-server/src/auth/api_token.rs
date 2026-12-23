//! Bearer admission of `api` access tokens on allow-listed REST GET routes
//! (CF-AGENT-ACCESS-001 milestone M5 REST amendment, TASK-534.10.1).
//!
//! External integrations (dashboards, GRC and SIEM tools) read CVE and system
//! data with `Authorization: Bearer cfat_v1_...` instead of a browser session.
//! [`admission`] is one middleware that `bin/server.rs` adds with
//! `Router::route_layer`, so it runs for every matched route. It does nothing
//! unless the request presents a `cfat_` credential on a path under `/api/`.
//! For such a request the check order is fixed, and every failure ends the
//! request:
//!
//! 1. A session cookie is also present: 401. The credential type of a request
//!    is never ambiguous.
//! 2. The method is not `GET`, or the matched route is not in
//!    [`API_TOKEN_ROUTES`]: 401.
//! 3. The header is not exactly one well-formed `Bearer` token with a
//!    parseable token id: 401. No database work happens before this point.
//! 4. [`MAX_PENDING_ADMISSIONS`] token validations are already running in
//!    the process: 429. This global bound limits the database work that
//!    unauthenticated requests can cause and allocates nothing per token id.
//! 5. [`validate_presented_token`] rejects the token, or its audience is not
//!    [`API_AUDIENCE`]: 401. An `mcp` token never reads REST data.
//! 6. The token does not grant every scope of the route: 403.
//! 7. Four requests of the same token are already in flight: 429. Per-token
//!    concurrency state is created only for a validated token and removed
//!    when its last in-flight request ends (`mcp::TokenPermit`), so invalid
//!    credentials never grow it and finished tokens leave nothing behind.
//!
//! Steps 5 to 7 and the handler run under one [`REQUEST_TIMEOUT`] deadline;
//! on expiry the request is cancelled (open transactions roll back) and the
//! response is 503.
//!
//! An admitted request continues with an [`ApiTokenActor`] request extension
//! that carries the immutable [`RestrictedGrant`]. The session extractors and
//! [`crate::handlers::api::rbac::authenticated_reader`] expose it as
//! `CredentialIdentity::Restricted`. Domain services that refresh authority
//! (POA&M reads, system inventory, system detail) intersect the grant with the
//! owner's current state in their own transaction, so the grant survives every
//! refresh and a token never gains the owner's Admin bypass.
//!
//! SECURITY: The token never acts as Admin, even for an Admin owner, and never
//! reaches a state-changing route: the allow-list holds only GET routes, and
//! every POA&M mutation path admits only the `mcp` audience. All 401
//! responses are identical and do not tell a missing, malformed, unknown,
//! expired, revoked or wrong-audience token apart. Every response that this
//! module builds or admits sets `Cache-Control: no-store`. No log line or
//! response contains the presented token.
//!
//! To expose another route to `api` tokens: add it to [`API_TOKEN_ROUTES`]
//! with every scope its response needs, make its handler read the caller
//! through `AuthenticatedUser` and pass `AuthenticatedUser::credential` (never
//! `BrowserSession`) to domain services, add it to `openapi/api-token-rest.json`
//! in this crate, and update `docs/knowledge/security/api-token-rest-access.md`.
//! The unit tests below fail when the list, `bin/server.rs` and the OpenAPI
//! file disagree.

use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use axum::{
    Json,
    extract::{MatchedPath, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use chrono::Utc;
use serde_json::json;
use uuid::Uuid;

use crate::auth::access_token::parse_access_token;
use crate::auth::authorization::{API_AUDIENCE, CredentialIdentity, RestrictedGrant};
use crate::auth::session::{SESSION_COOKIE_NAME, extract_cookie};
use crate::handlers::agent_request::CFState;
use crate::queries::access_tokens::{active_environment_ids, touch_last_used};
use crate::services::access_tokens::{AccessTokenSettings, validate_presented_token};

/// Scopes of the CVE list and export routes.
const CVES: &[&str] = &["cves:read"];
/// Scopes of the system list and detail routes.
const SYSTEMS: &[&str] = &["systems:read"];
/// Scopes of the per-system CVE routes. Their rows carry active and historical
/// POA&M summaries, so they need `poams:read` too, as the restricted POA&M
/// relationship services require.
const CVES_POAMS: &[&str] = &["cves:read", "poams:read"];
/// Scope of the POA&M detail route (`services::poam::restricted_detail`).
const POAMS: &[&str] = &["poams:read"];

/// Routes that accept an `api` token, as `(axum route pattern, scopes)`.
///
/// Only `GET` is accepted, and the token must hold every listed scope. The
/// pattern is the exact string registered in `bin/server.rs`; the unit test
/// `allow_list_matches_server_routes` fails when a pattern is not registered
/// there as a GET route.
///
/// `/api/v1/cves/:cve_id/fleet` is deliberately absent: its service accepts
/// only browser sessions and has no restricted projection of its POA&M
/// dispositions. `/api/v1/poams` and `/api/v1/poams/export` are absent for the
/// same reason until TASK-534.10.3 adds a restricted register projection.
pub const API_TOKEN_ROUTES: [(&str, &[&str]); 16] = [
    ("/api/v1/systems", SYSTEMS),
    ("/api/v1/systems/:id", SYSTEMS),
    ("/api/v1/systems/:id/cves", CVES_POAMS),
    ("/api/v1/systems/:id/cve-inventory", CVES_POAMS),
    ("/api/v1/systems/:id/cve-inventory-page", CVES_POAMS),
    ("/api/v1/cves", CVES),
    ("/api/v1/cves/grouped", CVES),
    ("/api/v1/cves/stats", CVES),
    ("/api/v1/cves/packages", CVES),
    ("/api/v1/cves/inventory/pairs", CVES),
    ("/api/v1/cves/inventory/groups", CVES),
    ("/api/v1/cves/inventory/members", CVES),
    ("/api/v1/cves/export", CVES),
    ("/api/v1/cves/:cve_id", CVES),
    ("/api/v1/cves/:cve_id/systems", CVES),
    ("/api/v1/poams/:id", POAMS),
];

/// Upper bound on one admitted request, from token validation to the
/// response. The same value as the MCP endpoint.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum token validations that run at the same time in this process,
/// before any credential is authenticated.
///
/// Each validation runs about six short statements. The bound keeps a flood
/// of unauthenticated requests from occupying more than this many database
/// connections; the server pool default is larger. A request over the bound
/// fails at once with 429 and never waits.
pub const MAX_PENDING_ADMISSIONS: usize = 32;

/// Process-wide permits for [`MAX_PENDING_ADMISSIONS`]. One fixed semaphore:
/// its memory does not depend on the presented credentials.
static PENDING_ADMISSIONS: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MAX_PENDING_ADMISSIONS)));

/// Realm in the `WWW-Authenticate` challenge of a 401 response.
const WWW_AUTHENTICATE: &str = "Bearer realm=\"crystal-forge-api\"";

/// Identifies the token, its immutable grant and its admission-time scope.
///
/// [`admission`] inserts it as a request extension. Only the session
/// extractors and `rbac::authenticated_reader` read it.
#[derive(Debug, Clone)]
pub struct ApiTokenActor {
    /// Public token id, never a secret.
    pub token_id: Uuid,
    /// Owner whose current state bounded the admission.
    pub owner_user_id: Uuid,
    /// Immutable grant (audience `api`). Domain services receive it as
    /// `CredentialIdentity::Restricted` and intersect it with the owner's
    /// current state in their own transaction.
    pub grant: RestrictedGrant,
    /// Active environments that the token could read at admission: the grant
    /// intersected with the owner's memberships (an Admin owner skips only the
    /// membership side). Single-statement list reads use this set; reads that
    /// refresh authority use [`Self::grant`]. Empty means no environment.
    pub environment_ids: BTreeSet<Uuid>,
}

/// Returns the scopes that a GET on `route` requires, or `None` when `api`
/// tokens may not call it.
pub fn route_scopes(method: &Method, route: &str) -> Option<&'static [&'static str]> {
    if method != Method::GET {
        return None;
    }
    API_TOKEN_ROUTES
        .iter()
        .find(|(pattern, _)| *pattern == route)
        .map(|(_, scopes)| *scopes)
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    no_store((status, Json(json!({ "error": code, "message": message }))).into_response())
}

/// Builds the single 401 response used for every authentication failure.
fn unauthorized() -> Response {
    let mut response = error(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "Authentication required",
    );
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static(WWW_AUTHENTICATE),
    );
    response
}

/// Admits an `api` token on an allow-listed GET route, or passes the request
/// through unchanged when it presents no access token.
///
/// The module documentation lists the check order and the response for each
/// failure. A request without a `cfat_` credential, and any request outside
/// `/api/`, continues to the session-authenticated handler unchanged.
pub async fn admission(State(state): State<CFState>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    if !request.uri().path().starts_with("/api/")
        || !crate::handlers::api::access_tokens::bearer_access_token_presented(headers)
    {
        return next.run(request).await;
    }
    if extract_cookie(headers, SESSION_COOKIE_NAME).is_some() {
        return unauthorized();
    }
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|matched| matched.as_str().to_owned());
    let Some(scopes) = route
        .as_deref()
        .and_then(|route| route_scopes(request.method(), route))
    else {
        return unauthorized();
    };
    let Some(presented) = crate::mcp::bearer_token(headers) else {
        return unauthorized();
    };
    let Some(token_id) = parse_access_token(presented) else {
        return unauthorized();
    };
    let presented = presented.to_owned();
    // CONCURRENCY: The global permit is taken before any database work and
    // is released once the token is validated. A request over the bound fails
    // at once and never waits.
    let Ok(pending) = Arc::clone(&PENDING_ADMISSIONS).try_acquire_owned() else {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many pending authentications",
        );
    };
    match tokio::time::timeout(
        REQUEST_TIMEOUT,
        admit_and_run(&state, presented, scopes, pending, request, next),
    )
    .await
    {
        Ok(response) => response,
        Err(_elapsed) => {
            tracing::warn!(%token_id, "api token: request exceeded the time limit");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "timeout",
                "The request timed out",
            )
        }
    }
}

/// Validates the token and runs the handler; steps 5 to 7 of the module
/// documentation. `pending` is the global admission permit; it is released
/// before the handler runs.
async fn admit_and_run(
    state: &CFState,
    presented: String,
    scopes: &'static [&'static str],
    pending: OwnedSemaphorePermit,
    mut request: Request,
    next: Next,
) -> Response {
    // SECURITY: An unreadable freshness bound becomes zero seconds, which
    // denies every OIDC-owned account and never relaxes the check.
    let max_age = crate::config::entitlement_max_age_seconds_from_env().unwrap_or(0);
    let settings = AccessTokenSettings::from_server_config(&state.server_config, max_age);
    let Ok(validated) =
        validate_presented_token(&state.pool, &presented, Utc::now(), &settings).await
    else {
        return unauthorized();
    };
    drop(presented);
    if validated.grant.audience() != Some(API_AUDIENCE) {
        return unauthorized();
    }
    let token_id = validated.grant.token_id();
    let grant = validated.grant;
    let Some(granted) = CredentialIdentity::Restricted(grant.clone()).reading_environments(
        API_AUDIENCE,
        validated.owner_is_admin,
        validated.owner_environment_ids,
        scopes,
        Utc::now(),
    ) else {
        return error(
            StatusCode::FORBIDDEN,
            "forbidden",
            &format!("This token does not grant {}", scopes.join(", ")),
        );
    };
    let environment_ids = match active_environment_ids(&state.pool, &granted).await {
        Ok(ids) => ids.into_iter().collect(),
        Err(err) => {
            let detail = format!("{err:#}");
            tracing::error!(%token_id, error = %detail, "api token: environment lookup failed");
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "Authentication service unavailable",
            );
        }
    };
    // CONCURRENCY: Per-token state exists only for this validated token. The
    // permit lives until the handler has built the response; a request over
    // the limit fails at once and never waits.
    let Some(_permit) = crate::mcp::try_acquire(token_id) else {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many concurrent requests for this token",
        );
    };
    drop(pending);
    // `last_used_at` is informational and never part of an authorization
    // decision, so a failed write does not fail the request.
    if let Err(err) = touch_last_used(
        &state.pool,
        token_id,
        crate::mcp::LAST_USED_THROTTLE_SECONDS,
    )
    .await
    {
        let detail = format!("{err:#}");
        tracing::warn!(%token_id, error = %detail, "api token: last_used_at update failed");
    }

    request.extensions_mut().insert(ApiTokenActor {
        token_id,
        owner_user_id: validated.owner_user_id,
        grant,
        environment_ids,
    });
    no_store(next.run(request).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scopes that an `api` token can hold (`services::access_tokens`).
    const API_SCOPES: [&str; 3] = ["cves:read", "poams:read", "systems:read"];

    /// Every allow-listed pattern must be registered as a GET route in
    /// `bin/server.rs`. Whitespace is removed so both rustfmt layouts of
    /// `.route("...", get(...))` compare equal.
    #[test]
    fn allow_list_matches_server_routes() {
        let server: String = include_str!("../bin/server.rs")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        for (pattern, scopes) in API_TOKEN_ROUTES {
            let registration = format!(".route(\"{pattern}\",get(");
            assert!(
                server.contains(&registration),
                "{pattern} is not a GET route in bin/server.rs"
            );
            assert!(!scopes.is_empty(), "{pattern} needs a scope");
            for scope in scopes {
                assert!(
                    API_SCOPES.contains(scope),
                    "{pattern} uses a scope that api tokens cannot hold: {scope}"
                );
            }
        }
    }

    #[test]
    fn only_get_on_listed_routes_has_scopes() {
        assert_eq!(route_scopes(&Method::GET, "/api/v1/systems"), Some(SYSTEMS));
        assert_eq!(
            route_scopes(&Method::GET, "/api/v1/systems/:id/cve-inventory-page"),
            Some(CVES_POAMS)
        );
        assert_eq!(
            route_scopes(&Method::GET, "/api/v1/cves/export"),
            Some(CVES)
        );
        assert_eq!(route_scopes(&Method::POST, "/api/v1/cves/export"), None);
        assert_eq!(route_scopes(&Method::HEAD, "/api/v1/cves"), None);
        assert_eq!(route_scopes(&Method::PATCH, "/api/v1/systems/:id"), None);
        assert_eq!(route_scopes(&Method::GET, "/api/v1/poams/:id"), Some(POAMS));
        assert_eq!(route_scopes(&Method::PATCH, "/api/v1/poams/:id"), None);
        for hidden in [
            "/api/v1/cves/:cve_id/fleet",
            "/api/v1/poams",
            "/api/v1/poams/export",
            "/api/v1/cves/summary",
            "/api/v1/cves/top-systems",
            "/api/v1/user/access-tokens",
            "/api/v1/admin/mcp/status",
            "/api/v1/systems/:id/cve-inventory-sources",
        ] {
            assert_eq!(route_scopes(&Method::GET, hidden), None, "{hidden}");
        }
    }

    /// The published contract (`openapi/api-token-rest.json`) lists exactly
    /// the allow-listed routes, each as one GET with the same scopes and a
    /// 401 response. Axum `:name` segments are `{name}` in OpenAPI.
    #[test]
    fn openapi_matches_allow_list() {
        let document: serde_json::Value =
            serde_json::from_str(include_str!("../../openapi/api-token-rest.json"))
                .expect("openapi/api-token-rest.json is valid JSON");
        assert_eq!(document["openapi"], "3.1.0");
        let paths = document["paths"].as_object().expect("paths object");
        let mut documented = BTreeSet::new();
        for (path, item) in paths {
            let operations = item.as_object().expect("path item object");
            assert_eq!(
                operations.keys().collect::<Vec<_>>(),
                ["get"],
                "{path} documents only GET"
            );
            let get = &item["get"];
            assert!(get["responses"]["401"].is_object(), "{path} documents 401");
            let route = path
                .split('/')
                .map(|segment| match segment.strip_prefix('{') {
                    Some(name) => format!(":{}", name.trim_end_matches('}')),
                    None => segment.to_owned(),
                })
                .collect::<Vec<_>>()
                .join("/");
            let documented_scopes: Vec<&str> = get["x-cf-scopes"]
                .as_array()
                .unwrap_or_else(|| panic!("{path} documents x-cf-scopes"))
                .iter()
                .map(|scope| scope.as_str().unwrap_or_default())
                .collect();
            assert_eq!(
                Some(documented_scopes.as_slice()),
                route_scopes(&Method::GET, &route),
                "{path} scopes"
            );
            documented.insert(route);
        }
        let listed: BTreeSet<String> = API_TOKEN_ROUTES
            .iter()
            .map(|(route, _)| (*route).to_owned())
            .collect();
        assert_eq!(documented, listed);
    }

    #[test]
    fn allow_list_has_no_duplicate_routes() {
        let unique: BTreeSet<&str> = API_TOKEN_ROUTES.iter().map(|(route, _)| *route).collect();
        assert_eq!(unique.len(), API_TOKEN_ROUTES.len());
    }
}
