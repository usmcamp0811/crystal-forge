use std::collections::BTreeSet;

use axum::http::HeaderMap;
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::api_token::ApiTokenActor;
use crate::auth::extractors::AuthenticatedUser;
use crate::auth::session::{SESSION_COOKIE_NAME, extract_cookie, hash_token};
use crate::models::auth_identity::AuthRole;
use crate::queries::auth_identity::{get_session_by_token_hash, get_user_roles, is_user_active};

pub async fn require_admin(pool: &PgPool, headers: &HeaderMap) -> Option<Uuid> {
    require_admin_session(pool, headers)
        .await
        .map(|(user_id, _)| user_id)
}

/// Returns the acting Admin and the session that authenticated the request.
///
/// Applies the same token, session expiry, session invalidation, active-user
/// and Admin-role checks as [`require_admin`]. The result is `(user id,
/// session id)`.
///
/// SECURITY: This result is a point-in-time read made without a lock. A
/// mutation that must not outlive a concurrent demotion, disablement or
/// logout MUST pass both identifiers to its transaction and repeat the checks
/// there after it acquires its synchronization locks. Returns `None` when any
/// check fails.
pub async fn require_admin_session(pool: &PgPool, headers: &HeaderMap) -> Option<(Uuid, Uuid)> {
    let (user_id, session_id, roles) = resolve_authenticated_session(pool, headers).await?;
    if has_admin_role(&roles) {
        Some((user_id, session_id))
    } else {
        None
    }
}

pub async fn require_operator_or_admin(pool: &PgPool, headers: &HeaderMap) -> Option<Uuid> {
    let (user_id, roles) = resolve_authenticated_roles(pool, headers).await?;
    if has_operator_or_admin_role(&roles) {
        Some(user_id)
    } else {
        None
    }
}

pub async fn require_viewer_or_above(pool: &PgPool, headers: &HeaderMap) -> Option<Uuid> {
    let (user_id, roles) = resolve_authenticated_roles(pool, headers).await?;
    if has_viewer_or_above_role(&roles) {
        Some(user_id)
    } else {
        None
    }
}

pub async fn authenticated_user_roles(
    pool: &PgPool,
    headers: &HeaderMap,
) -> Option<(Uuid, Vec<AuthRole>)> {
    resolve_authenticated_roles(pool, headers).await
}

/// Resolves the caller of a read route that also accepts an `api` token.
///
/// `api_token` is the request extension that `auth::api_token::admission`
/// inserts for an admitted token. It yields a Viewer-only caller that carries
/// the token's immutable grant. Handlers MUST pass
/// [`AuthenticatedUser::credential`] to domain services and the grant
/// environments to transactional visibility checks. Without it, the browser
/// session is resolved as by [`authenticated_user_roles`].
///
/// SECURITY: A `cfat_` credential without an admission authenticates nothing,
/// even next to a valid session cookie. Returns `None` for every failure;
/// handlers keep their existing response for a missing session.
pub async fn authenticated_reader(
    pool: &PgPool,
    headers: &HeaderMap,
    api_token: Option<&ApiTokenActor>,
) -> Option<AuthenticatedUser> {
    if let Some(actor) = api_token {
        return Some(AuthenticatedUser::from(actor));
    }
    if crate::handlers::api::access_tokens::bearer_access_token_presented(headers) {
        return None;
    }
    let (user_id, roles) = resolve_authenticated_roles(pool, headers).await?;
    Some(AuthenticatedUser {
        user_id,
        roles,
        api_token: None,
    })
}

/// Returns the environments that a reader may see without the Admin bypass.
///
/// An `api` token caller gets its admission-time effective environment set; a
/// browser session gets its current memberships. Use the result only for the
/// pre-check before a transaction; the transaction rechecks against the grant.
///
/// # Errors
/// Returns a database error when memberships cannot be loaded.
pub async fn reader_environment_ids(
    pool: &PgPool,
    reader: &AuthenticatedUser,
) -> anyhow::Result<BTreeSet<Uuid>> {
    match reader.token_environment_ids() {
        Some(ids) => Ok(ids.clone()),
        None => {
            crate::queries::systems::get_user_environment_membership_ids(pool, reader.user_id).await
        }
    }
}

pub fn has_admin_role(roles: &[AuthRole]) -> bool {
    roles.contains(&AuthRole::Admin)
}

pub fn has_operator_or_admin_role(roles: &[AuthRole]) -> bool {
    roles
        .iter()
        .any(|role| matches!(role, AuthRole::Admin | AuthRole::Operator))
}

pub fn has_viewer_or_above_role(roles: &[AuthRole]) -> bool {
    roles.iter().any(|role| {
        matches!(
            role,
            AuthRole::Admin | AuthRole::Operator | AuthRole::Viewer
        )
    })
}

pub fn extract_request_origin(headers: &HeaderMap) -> Option<String> {
    // NOTE: Header values are request-supplied unless a trusted proxy contract is configured.
    // Treat this as best-effort origin metadata, not a cryptographically trusted client IP.
    let forwarded = headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    if forwarded.is_some() {
        return forwarded;
    }

    headers
        .get("x-real-ip")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

async fn resolve_authenticated_roles(
    pool: &PgPool,
    headers: &HeaderMap,
) -> Option<(Uuid, Vec<AuthRole>)> {
    let (user_id, _, roles) = resolve_authenticated_session(pool, headers).await?;
    Some((user_id, roles))
}

/// Resolves `(user id, session id, roles)` for a live session of an active user.
async fn resolve_authenticated_session(
    pool: &PgPool,
    headers: &HeaderMap,
) -> Option<(Uuid, Uuid, Vec<AuthRole>)> {
    let token = extract_cookie(headers, SESSION_COOKIE_NAME)?;
    let token_hash = hash_token(&token);
    let session = get_session_by_token_hash(pool, &token_hash).await.ok()??;

    if session.is_expired() || session.is_invalidated() {
        return None;
    }

    if !is_user_active(pool, session.user_id).await.ok()? {
        return None;
    }

    let roles = get_user_roles(pool, session.user_id)
        .await
        .ok()?
        .into_iter()
        .map(|assignment| assignment.role)
        .collect::<Vec<_>>();

    Some((session.user_id, session.id, roles))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_predicates_match_expected_matrix() {
        assert!(has_admin_role(&[AuthRole::Admin]));
        assert!(!has_admin_role(&[AuthRole::Operator]));
        assert!(!has_admin_role(&[AuthRole::Viewer]));

        assert!(has_operator_or_admin_role(&[AuthRole::Admin]));
        assert!(has_operator_or_admin_role(&[AuthRole::Operator]));
        assert!(has_operator_or_admin_role(&[
            AuthRole::Viewer,
            AuthRole::Operator,
        ]));
        assert!(!has_operator_or_admin_role(&[AuthRole::Viewer]));

        assert!(has_viewer_or_above_role(&[AuthRole::Viewer]));
        assert!(has_viewer_or_above_role(&[AuthRole::Operator]));
        assert!(has_viewer_or_above_role(&[AuthRole::Admin]));
        assert!(!has_viewer_or_above_role(&[]));
    }
}
