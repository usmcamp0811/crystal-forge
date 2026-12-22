//! Authorization extractors for Axum handlers.
//!
//! This module provides type-safe authorization enforcement through Axum's extractor pattern.
//! Extractors validate session cookies, load user roles, and enforce permission requirements.

use std::collections::BTreeSet;

use axum::{
    Json, async_trait,
    extract::{FromRef, FromRequestParts},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::api_token::ApiTokenActor;
use crate::auth::session::{SESSION_COOKIE_NAME, extract_cookie, hash_token};
use crate::config::ServerConfig;
use crate::handlers::api::access_tokens::bearer_access_token_presented;
use crate::models::auth_identity::AuthRole;
use crate::queries::auth_identity::{
    find_active_session_by_token_hash, find_user_roles, touch_session_last_seen,
};

/// Authorization error response with consistent JSON structure
#[derive(Debug)]
pub enum AuthError {
    Unauthorized,
    Forbidden,
    Internal,
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let (status, error, message) = match self {
            AuthError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "Authentication required",
            ),
            AuthError::Forbidden => (
                StatusCode::FORBIDDEN,
                "forbidden",
                "Insufficient permissions",
            ),
            AuthError::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "Authentication service unavailable",
            ),
        };

        (
            status,
            Json(json!({
                "error": error,
                "message": message,
            })),
        )
            .into_response()
    }
}

/// Authenticated user context extracted from session cookie.
///
/// Contains the user's ID and all assigned roles. Use this directly in handlers
/// when you need to check roles conditionally, or use one of the role guard
/// extractors (`RequireAuth`, `RequireOperator`, `RequireAdmin`) for declarative
/// permission enforcement.
///
/// An admitted `api` access token ([`ApiTokenActor`]) also produces this
/// value: `user_id` is the token owner, `roles` is only Viewer, and
/// `token_environment_ids` holds the token's effective environments.
#[derive(Debug, Clone)]
pub struct AuthenticatedUser {
    pub user_id: Uuid,
    pub roles: Vec<AuthRole>,
    /// `None` for a browser session. For an `api` token, the only
    /// environments the caller may read; scope resolvers use this set instead
    /// of `user_environment_memberships`. Empty means no environment.
    pub token_environment_ids: Option<BTreeSet<Uuid>>,
}

impl From<&ApiTokenActor> for AuthenticatedUser {
    /// SECURITY: A token caller is always a scoped Viewer, never Operator or
    /// Admin, so no Admin bypass and no mutation guard can pass for it.
    fn from(actor: &ApiTokenActor) -> Self {
        Self {
            user_id: actor.owner_user_id,
            roles: vec![AuthRole::Viewer],
            token_environment_ids: Some(actor.environment_ids.clone()),
        }
    }
}

impl AuthenticatedUser {
    /// Check if the user has a specific role.
    pub fn has_role(&self, role: AuthRole) -> bool {
        self.roles.contains(&role)
    }

    /// Check if the user has the Admin role.
    pub fn is_admin(&self) -> bool {
        self.has_role(AuthRole::Admin)
    }

    /// Check if the user has Admin or Operator role.
    pub fn is_operator_or_higher(&self) -> bool {
        self.has_role(AuthRole::Admin) || self.has_role(AuthRole::Operator)
    }

    /// Check if the user has any assigned roles.
    ///
    /// Note: A user can be validly authenticated but have zero roles
    /// (e.g., during migration, misconfiguration, or new user provisioning).
    pub fn has_any_role(&self) -> bool {
        !self.roles.is_empty()
    }
}

#[async_trait]
impl<S> FromRequestParts<S> for AuthenticatedUser
where
    S: Send + Sync,
    PgPool: FromRef<S>,
    ServerConfig: FromRef<S>,
    ServerConfig: FromRef<S>,
{
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        // `api_token::admission` admitted a bearer token for this route.
        if let Some(actor) = parts.extensions.get::<ApiTokenActor>() {
            return Ok(AuthenticatedUser::from(actor));
        }
        // SECURITY: Without an admission, a `cfat_` credential authenticates
        // nothing, even next to a valid session cookie.
        if bearer_access_token_presented(&parts.headers) {
            return Err(AuthError::Unauthorized);
        }

        // Extract session cookie
        let session_token =
            extract_cookie(&parts.headers, SESSION_COOKIE_NAME).ok_or(AuthError::Unauthorized)?;

        // Hash the token
        let session_hash = hash_token(&session_token);

        // Get database pool from state
        let pool = PgPool::from_ref(state);
        let server_config = ServerConfig::from_ref(state);

        // Look up active session
        let session = find_active_session_by_token_hash(&pool, &session_hash)
            .await
            .map_err(|e| {
                tracing::error!("failed to query active session: {}", e);
                AuthError::Internal
            })?
            .ok_or(AuthError::Unauthorized)?;

        if let Err(err) = touch_session_last_seen(
            &pool,
            session.id,
            server_config.session_last_seen_throttle_seconds as i64,
        )
        .await
        {
            tracing::warn!(%err, session_id = %session.id, "failed to update throttled session last_seen_at");
        }

        // Fetch user roles
        let role_assignments = find_user_roles(&pool, session.user_id).await.map_err(|e| {
            tracing::error!("failed to query user roles for {}: {}", session.user_id, e);
            AuthError::Internal
        })?;

        let roles = role_assignments.into_iter().map(|ra| ra.role).collect();

        Ok(AuthenticatedUser {
            user_id: session.user_id,
            roles,
            token_environment_ids: None,
        })
    }
}

/// Extractor that requires an authenticated user with at least one role.
///
/// Returns 401 if no valid session exists.
/// Returns 403 if the session is valid but the user has no role assignments.
///
/// # Example
/// ```ignore
/// pub async fn list_items(
///     RequireAuth(user): RequireAuth,
///     State(pool): State<PgPool>,
/// ) -> impl IntoResponse {
///     // user.user_id and user.roles are available
/// }
/// ```
pub struct RequireAuth(pub AuthenticatedUser);

#[async_trait]
impl<S> FromRequestParts<S> for RequireAuth
where
    S: Send + Sync,
    PgPool: FromRef<S>,
    ServerConfig: FromRef<S>,
{
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let user = AuthenticatedUser::from_request_parts(parts, state).await?;

        if !user.has_any_role() {
            return Err(AuthError::Forbidden);
        }

        Ok(RequireAuth(user))
    }
}

/// Extractor that requires Admin or Operator role.
///
/// Returns 401 if no valid session exists.
/// Returns 403 if the user is authenticated but lacks Operator or Admin role.
///
/// # Example
/// ```ignore
/// pub async fn create_flake(
///     RequireOperator(user): RequireOperator,
///     State(pool): State<PgPool>,
///     Json(payload): Json<CreateFlakeRequest>,
/// ) -> impl IntoResponse {
///     // Only Admins and Operators reach here
/// }
/// ```
pub struct RequireOperator(pub AuthenticatedUser);

#[async_trait]
impl<S> FromRequestParts<S> for RequireOperator
where
    S: Send + Sync,
    PgPool: FromRef<S>,
    ServerConfig: FromRef<S>,
{
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let user = AuthenticatedUser::from_request_parts(parts, state).await?;

        if !user.is_operator_or_higher() {
            return Err(AuthError::Forbidden);
        }

        Ok(RequireOperator(user))
    }
}

/// Extractor that requires Admin role.
///
/// Returns 401 if no valid session exists.
/// Returns 403 if the user is authenticated but lacks Admin role.
///
/// # Example
/// ```ignore
/// pub async fn delete_flake(
///     RequireAdmin(user): RequireAdmin,
///     State(pool): State<PgPool>,
///     Path(flake_id): Path<i32>,
/// ) -> impl IntoResponse {
///     // Only Admins reach here
/// }
/// ```
pub struct RequireAdmin(pub AuthenticatedUser);

#[async_trait]
impl<S> FromRequestParts<S> for RequireAdmin
where
    S: Send + Sync,
    PgPool: FromRef<S>,
    ServerConfig: FromRef<S>,
{
    type Rejection = AuthError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let user = AuthenticatedUser::from_request_parts(parts, state).await?;

        if !user.is_admin() {
            return Err(AuthError::Forbidden);
        }

        Ok(RequireAdmin(user))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_role_checks() {
        let admin_user = AuthenticatedUser {
            user_id: Uuid::new_v4(),
            roles: vec![AuthRole::Admin],
            token_environment_ids: None,
        };

        assert!(admin_user.is_admin());
        assert!(admin_user.is_operator_or_higher());
        assert!(admin_user.has_role(AuthRole::Admin));
        assert!(!admin_user.has_role(AuthRole::Viewer));

        let operator_user = AuthenticatedUser {
            user_id: Uuid::new_v4(),
            roles: vec![AuthRole::Operator],
            token_environment_ids: None,
        };

        assert!(!operator_user.is_admin());
        assert!(operator_user.is_operator_or_higher());
        assert!(operator_user.has_role(AuthRole::Operator));

        let viewer_user = AuthenticatedUser {
            user_id: Uuid::new_v4(),
            roles: vec![AuthRole::Viewer],
            token_environment_ids: None,
        };

        assert!(!viewer_user.is_admin());
        assert!(!viewer_user.is_operator_or_higher());
        assert!(viewer_user.has_role(AuthRole::Viewer));
        assert!(viewer_user.has_any_role());
    }

    #[test]
    fn test_multiple_roles() {
        let multi_role_user = AuthenticatedUser {
            user_id: Uuid::new_v4(),
            roles: vec![AuthRole::Admin, AuthRole::Operator],
            token_environment_ids: None,
        };

        assert!(multi_role_user.is_admin());
        assert!(multi_role_user.is_operator_or_higher());
        assert!(multi_role_user.has_role(AuthRole::Admin));
        assert!(multi_role_user.has_role(AuthRole::Operator));
    }

    #[test]
    fn test_admin_passes_operator_guard_semantics() {
        let admin_user = AuthenticatedUser {
            user_id: Uuid::new_v4(),
            roles: vec![AuthRole::Admin],
            token_environment_ids: None,
        };

        assert!(admin_user.is_operator_or_higher());
    }

    #[test]
    fn test_has_any_role_false_for_empty_roles() {
        let user = AuthenticatedUser {
            user_id: Uuid::new_v4(),
            roles: vec![],
            token_environment_ids: None,
        };

        assert!(!user.has_any_role());
        assert!(!user.is_operator_or_higher());
        assert!(!user.is_admin());
    }

    #[test]
    fn api_token_caller_is_a_scoped_viewer_without_admin_bypass() {
        let environment = Uuid::new_v4();
        let user = AuthenticatedUser::from(&ApiTokenActor {
            token_id: Uuid::new_v4(),
            owner_user_id: Uuid::new_v4(),
            environment_ids: [environment].into(),
        });
        assert_eq!(user.roles, vec![AuthRole::Viewer]);
        assert!(!user.is_admin());
        assert!(!user.is_operator_or_higher());
        assert_eq!(user.token_environment_ids, Some([environment].into()));
    }

    #[test]
    fn test_auth_error_internal_response_shape() {
        let response = AuthError::Internal.into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
}
