//! Bearer admission of `api` access tokens on allow-listed REST GET routes
//! (CF-AGENT-ACCESS-001 milestone M5, TASK-534.10.1).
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
//! 3. The header is not exactly one well-formed `Bearer` token, or
//!    [`validate_presented_token`] rejects it: 401.
//! 4. The token audience is not [`API_AUDIENCE`]: 401. An `mcp` token never
//!    reads REST data.
//! 5. The token does not grant the route's scope: 403.
//! 6. Four requests of the same token are already in flight: 429.
//!
//! An admitted request continues with an [`ApiTokenActor`] request extension.
//! The session extractors and [`crate::handlers::api::rbac::authenticated_reader`]
//! turn it into a Viewer-only caller whose environment set is fixed to the
//! token's effective environments. Handlers keep their existing role and
//! environment checks, so the response equals the response for a non-Admin
//! session that holds exactly those environments.
//!
//! SECURITY: The token never acts as Admin, even for an Admin owner, and never
//! reaches a state-changing route: the allow-list holds only GET routes. All
//! 401 responses are identical and do not tell a missing, malformed, unknown,
//! expired, revoked or wrong-audience token apart. Every response that this
//! module builds sets `Cache-Control: no-store`. No log line or response
//! contains the presented token.
//!
//! To expose another route to `api` tokens: add it to [`API_TOKEN_ROUTES`]
//! with its read scope, make its handler read the caller through
//! `AuthenticatedUser` (extractor or `rbac::authenticated_reader`), add it to
//! `openapi/api-token-rest.json` in this crate, and update
//! `docs/knowledge/security/api-token-rest-access.md`. The unit tests below
//! fail when the list, `bin/server.rs` and the OpenAPI file disagree.

use std::collections::BTreeSet;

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

use crate::auth::authorization::{API_AUDIENCE, CredentialIdentity};
use crate::auth::session::{SESSION_COOKIE_NAME, extract_cookie};
use crate::handlers::agent_request::CFState;
use crate::queries::access_tokens::{active_environment_ids, touch_last_used};
use crate::services::access_tokens::{AccessTokenSettings, validate_presented_token};

/// Routes that accept an `api` token, as `(axum route pattern, scope)`.
///
/// Only `GET` is accepted. The pattern is the exact string registered in
/// `bin/server.rs`; the unit test `allow_list_matches_server_routes` fails
/// when a pattern is not registered there as a GET route.
pub const API_TOKEN_ROUTES: [(&str, &str); 16] = [
    ("/api/v1/systems", "systems:read"),
    ("/api/v1/systems/:id", "systems:read"),
    ("/api/v1/systems/:id/cves", "cves:read"),
    ("/api/v1/systems/:id/cve-inventory", "cves:read"),
    ("/api/v1/systems/:id/cve-inventory-page", "cves:read"),
    ("/api/v1/cves", "cves:read"),
    ("/api/v1/cves/grouped", "cves:read"),
    ("/api/v1/cves/stats", "cves:read"),
    ("/api/v1/cves/packages", "cves:read"),
    ("/api/v1/cves/inventory/pairs", "cves:read"),
    ("/api/v1/cves/inventory/groups", "cves:read"),
    ("/api/v1/cves/inventory/members", "cves:read"),
    ("/api/v1/cves/export", "cves:read"),
    ("/api/v1/cves/:cve_id", "cves:read"),
    ("/api/v1/cves/:cve_id/systems", "cves:read"),
    ("/api/v1/cves/:cve_id/fleet", "cves:read"),
];

/// Realm in the `WWW-Authenticate` challenge of a 401 response.
const WWW_AUTHENTICATE: &str = "Bearer realm=\"crystal-forge-api\"";

/// Identifies the token and effective scope of an admitted request.
///
/// [`admission`] inserts it as a request extension. Only the session
/// extractors and `rbac::authenticated_reader` read it.
#[derive(Debug, Clone)]
pub struct ApiTokenActor {
    /// Public token id, never a secret.
    pub token_id: Uuid,
    /// Owner whose current state bounded the admission.
    pub owner_user_id: Uuid,
    /// Active environments that the token may read: the grant intersected
    /// with the owner's current memberships (an Admin owner skips only the
    /// membership side). Empty means no environment, never all.
    pub environment_ids: BTreeSet<Uuid>,
}

/// Returns the scope that a GET on `route` requires, or `None` when `api`
/// tokens may not call it.
pub fn route_scope(method: &Method, route: &str) -> Option<&'static str> {
    if method != Method::GET {
        return None;
    }
    API_TOKEN_ROUTES
        .iter()
        .find(|(pattern, _)| *pattern == route)
        .map(|(_, scope)| *scope)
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
pub async fn admission(State(state): State<CFState>, mut request: Request, next: Next) -> Response {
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
    let Some(scope) = route
        .as_deref()
        .and_then(|route| route_scope(request.method(), route))
    else {
        return unauthorized();
    };
    let Some(presented) = crate::mcp::bearer_token(headers) else {
        return unauthorized();
    };

    let config = &state.server_config;
    // SECURITY: An unreadable freshness bound becomes zero seconds, which
    // denies every OIDC-owned account and never relaxes the check.
    let max_age = crate::config::entitlement_max_age_seconds_from_env().unwrap_or(0);
    let settings = AccessTokenSettings::from_server_config(config, max_age);
    let Ok(validated) =
        validate_presented_token(&state.pool, presented, Utc::now(), &settings).await
    else {
        return unauthorized();
    };
    if validated.grant.audience() != Some(API_AUDIENCE) {
        return unauthorized();
    }
    let token_id = validated.grant.token_id();
    let Some(granted) = CredentialIdentity::Restricted(validated.grant).reading_environments(
        API_AUDIENCE,
        validated.owner_is_admin,
        validated.owner_environment_ids,
        &[scope],
        Utc::now(),
    ) else {
        return error(
            StatusCode::FORBIDDEN,
            "forbidden",
            &format!("This token does not grant {scope}"),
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
    let Some(_permit) = crate::mcp::try_acquire(token_id) else {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many concurrent requests for this token",
        );
    };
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
        environment_ids,
    });
    // CONCURRENCY: `_permit` lives until the handler has built the response.
    no_store(next.run(request).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every allow-listed pattern must be registered as a GET route in
    /// `bin/server.rs`. Whitespace is removed so both rustfmt layouts of
    /// `.route("...", get(...))` compare equal.
    #[test]
    fn allow_list_matches_server_routes() {
        let server: String = include_str!("../bin/server.rs")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        for (pattern, scope) in API_TOKEN_ROUTES {
            let registration = format!(".route(\"{pattern}\",get(");
            assert!(
                server.contains(&registration),
                "{pattern} is not a GET route in bin/server.rs"
            );
            assert!(
                ["cves:read", "systems:read", "poams:read"].contains(&scope),
                "{pattern} uses a scope that api tokens cannot hold: {scope}"
            );
        }
    }

    #[test]
    fn only_get_on_listed_routes_has_a_scope() {
        assert_eq!(
            route_scope(&Method::GET, "/api/v1/systems"),
            Some("systems:read")
        );
        assert_eq!(
            route_scope(&Method::GET, "/api/v1/cves/export"),
            Some("cves:read")
        );
        assert_eq!(route_scope(&Method::POST, "/api/v1/cves/export"), None);
        assert_eq!(route_scope(&Method::HEAD, "/api/v1/cves"), None);
        assert_eq!(route_scope(&Method::PATCH, "/api/v1/systems/:id"), None);
        for hidden in [
            "/api/v1/cves/summary",
            "/api/v1/cves/top-systems",
            "/api/v1/user/access-tokens",
            "/api/v1/admin/mcp/status",
            "/api/v1/systems/:id/cve-inventory-sources",
        ] {
            assert_eq!(route_scope(&Method::GET, hidden), None, "{hidden}");
        }
    }

    /// The published contract (`openapi/api-token-rest.json`) lists exactly
    /// the allow-listed routes, each as one GET with the same scope and a 401
    /// response. Axum `:name` segments are `{name}` in OpenAPI.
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
            assert_eq!(
                get["x-cf-scope"].as_str(),
                route_scope(&Method::GET, &route),
                "{path} scope"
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
