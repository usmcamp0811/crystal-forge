//! OIDC claim extraction and mapping.

use crate::config::ClaimMappingConfig;
use anyhow::Result;
use serde_json::Value;
use std::collections::HashMap;

/// Extracted user information from OIDC claims.
#[derive(Debug, Clone)]
pub struct OidcUserInfo {
    /// Unique subject identifier (from `sub` claim)
    pub subject: String,

    /// Email address
    pub email: Option<String>,

    /// Provider assertion about the email address (`email_verified` claim).
    ///
    /// `None` means the provider did not send the claim (or sent `null`).
    /// Microsoft Entra ID never sends it. The callback rejects only
    /// `Some(false)`; see `docs/knowledge/security/oidc-entitlement-ownership.md`.
    pub email_verified: Option<bool>,

    /// Full display name
    pub display_name: Option<String>,

    /// Given name (first name)
    pub given_name: Option<String>,

    /// Family name (last name)
    pub family_name: Option<String>,

    /// Preferred username
    pub preferred_username: Option<String>,

    /// Roles/groups (extracted from configurable claim)
    pub roles: Vec<String>,

    /// Raw custom claims (for provider-specific attributes)
    pub custom_claims: HashMap<String, Value>,
}

/// OIDC claim extractor with configurable mappings.
#[derive(Debug, Clone)]
pub struct ClaimExtractor {
    config: ClaimMappingConfig,
}

impl ClaimExtractor {
    /// Create a new claim extractor with the given configuration.
    pub fn new(config: ClaimMappingConfig) -> Self {
        Self { config }
    }

    /// Extract user information from OIDC token claims.
    ///
    /// Prioritizes standard typed claims over custom claims to avoid missing
    /// standard fields when providers include them in both locations.
    ///
    /// # Arguments
    ///
    /// * `typed_email` - Email from standard typed claim (if present)
    /// * `typed_email_verified` - Email verified flag from typed claim; `None`
    ///   is kept as `None` (never converted to `false`)
    /// * `typed_name` - Full name from typed claim
    /// * `typed_given_name` - Given name from typed claim
    /// * `typed_family_name` - Family name from typed claim
    /// * `typed_preferred_username` - Preferred username from typed claim
    /// * `custom_claims` - Additional custom claims map
    /// * `subject` - The `sub` claim (unique user identifier)
    pub fn extract_user_info(
        &self,
        typed_email: Option<String>,
        typed_email_verified: Option<bool>,
        typed_name: Option<String>,
        typed_given_name: Option<String>,
        typed_family_name: Option<String>,
        typed_preferred_username: Option<String>,
        custom_claims: &HashMap<String, Value>,
        subject: String,
    ) -> Result<OidcUserInfo> {
        // Extract email - prefer typed claim, fall back to custom claim
        let email = typed_email
            .or_else(|| self.extract_string_claim(custom_claims, &self.config.email_claim));

        // Extract email_verified - prefer typed claim, fall back to custom claim.
        // Keep absence distinct from `false`: some providers never send it.
        let email_verified = typed_email_verified.or_else(|| {
            custom_claims
                .get("email_verified")
                .and_then(|v| v.as_bool())
        });

        // Extract display name - prefer typed claim, fall back to custom claim
        let display_name = typed_name
            .or_else(|| self.extract_string_claim(custom_claims, &self.config.name_claim));

        // Extract given name - prefer typed claim, fall back to custom claim
        let given_name = typed_given_name
            .or_else(|| self.extract_string_claim(custom_claims, &self.config.given_name_claim));

        // Extract family name - prefer typed claim, fall back to custom claim
        let family_name = typed_family_name
            .or_else(|| self.extract_string_claim(custom_claims, &self.config.family_name_claim));

        // Extract preferred username - prefer typed claim, fall back to custom claim
        let preferred_username = typed_preferred_username.or_else(|| {
            self.extract_string_claim(custom_claims, &self.config.preferred_username_claim)
        });

        // Extract roles/groups (only from custom claims)
        let roles = self.extract_roles(custom_claims)?;

        Ok(OidcUserInfo {
            subject,
            email,
            email_verified,
            display_name,
            given_name,
            family_name,
            preferred_username,
            roles,
            custom_claims: custom_claims.clone(),
        })
    }

    /// Extract a string claim from the claims map.
    fn extract_string_claim(
        &self,
        claims: &HashMap<String, Value>,
        claim_name: &str,
    ) -> Option<String> {
        self.extract_claim_value(claims, claim_name)
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    }

    fn extract_claim_value<'a>(
        &self,
        claims: &'a HashMap<String, Value>,
        claim_name: &str,
    ) -> Option<&'a Value> {
        let mut segments = claim_name.split('.');
        let first = segments.next()?;

        let mut current = claims.get(first)?;
        for segment in segments {
            current = current.get(segment)?;
        }

        Some(current)
    }

    /// Extracts authoritative group evidence from the configured claim path.
    ///
    /// Accepts string arrays, single strings and comma-separated strings. An
    /// empty array or blank string is valid empty evidence. Every array element
    /// must be a string; invalid elements are never silently discarded.
    ///
    /// # Errors
    /// Returns an error for missing, null or malformed evidence, including an
    /// invalid intermediate value in a dotted claim path. Errors omit claim data.
    pub fn extract_authoritative_groups(
        &self,
        claims: &HashMap<String, Value>,
    ) -> Result<Vec<String>, String> {
        let value = self
            .extract_claim_value(claims, &self.config.roles_claim)
            .ok_or_else(|| "missing OIDC group evidence".to_string())?;
        let groups = match value {
            Value::Array(values) => values
                .iter()
                .map(|value| {
                    value
                        .as_str()
                        .map(ToString::to_string)
                        .ok_or_else(|| "invalid OIDC group array element".to_string())
                })
                .collect::<Result<Vec<_>, _>>()?,
            Value::String(value) => value.split(',').map(ToString::to_string).collect(),
            _ => return Err("invalid OIDC group evidence".to_string()),
        };
        Ok(groups
            .into_iter()
            .map(|group| group.trim().to_ascii_lowercase())
            .filter(|group| !group.is_empty())
            .collect())
    }

    /// Extract roles/groups from claims.
    ///
    /// Supports multiple formats:
    /// - Array of strings: `["admin", "operator"]`
    /// - Single string: `"admin"`
    /// - Comma-separated string: `"admin,operator"`
    fn extract_roles(&self, claims: &HashMap<String, Value>) -> Result<Vec<String>> {
        let roles_claim = self.extract_claim_value(claims, &self.config.roles_claim);

        let roles = match roles_claim {
            Some(Value::Array(arr)) => {
                // Array of strings
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .map(|s| s.to_string())
                    .collect()
            }
            Some(Value::String(s)) => {
                // Single string or comma-separated
                if s.contains(',') {
                    s.split(',')
                        .map(str::trim)
                        .filter(|role| !role.is_empty())
                        .map(ToString::to_string)
                        .collect()
                } else {
                    vec![s.clone()]
                }
            }
            _ => {
                // No roles claim or unsupported format
                tracing::debug!(
                    "No roles found in claim '{}' or unsupported format",
                    self.config.roles_claim
                );
                vec![]
            }
        };

        Ok(roles)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn default_config() -> ClaimMappingConfig {
        ClaimMappingConfig::default()
    }

    #[test]
    fn authoritative_groups_accept_entra_group_object_ids_from_the_configured_claim() {
        // Microsoft Entra ID sends security group object IDs in `groups`.
        let claims = HashMap::from([(
            "groups".to_string(),
            json!([
                "F3E3A92D-3E91-4A9F-ACE6-D42D24C31FA2",
                "0b1c2d3e-4f50-6172-8394-a5b6c7d8e9f0"
            ]),
        )]);
        let extractor = ClaimExtractor::new(default_config());
        assert_eq!(
            extractor.extract_authoritative_groups(&claims),
            Ok(vec![
                "f3e3a92d-3e91-4a9f-ace6-d42d24c31fa2".to_string(),
                "0b1c2d3e-4f50-6172-8394-a5b6c7d8e9f0".to_string(),
            ])
        );

        // With `roles` configured, a token that carries only `groups` has no
        // group evidence. This must deny, not silently grant Viewer.
        let mut config = default_config();
        config.roles_claim = "roles".to_string();
        assert_eq!(
            ClaimExtractor::new(config).extract_authoritative_groups(&claims),
            Err("missing OIDC group evidence".to_string())
        );
    }

    #[test]
    fn authoritative_groups_distinguish_empty_from_invalid_evidence() {
        let extractor = ClaimExtractor::new(default_config());
        assert!(
            extractor
                .extract_authoritative_groups(&HashMap::new())
                .is_err()
        );
        for value in [
            json!(null),
            json!(true),
            json!(42),
            json!({}),
            json!(["admin", 1]),
            json!([null]),
        ] {
            let claims = HashMap::from([("groups".to_string(), value)]);
            assert!(extractor.extract_authoritative_groups(&claims).is_err());
        }
        for value in [json!([]), json!(""), json!("  ")] {
            let claims = HashMap::from([("groups".to_string(), value)]);
            assert_eq!(extractor.extract_authoritative_groups(&claims), Ok(vec![]));
        }
    }

    #[test]
    fn authoritative_groups_validate_nested_paths_and_normalize_supported_formats() {
        let mut config = default_config();
        config.roles_claim = "realm_access.roles".to_string();
        let extractor = ClaimExtractor::new(config);
        for value in [json!([" Admin ", "Operator"]), json!(" Admin , Operator ")] {
            let claims = HashMap::from([("realm_access".to_string(), json!({"roles": value}))]);
            assert_eq!(
                extractor.extract_authoritative_groups(&claims),
                Ok(vec!["admin".to_string(), "operator".to_string()])
            );
        }
        for value in [
            json!(null),
            json!([]),
            json!("roles"),
            json!({}),
            json!({"roles": ["admin", false]}),
        ] {
            let claims = HashMap::from([("realm_access".to_string(), value)]);
            assert!(extractor.extract_authoritative_groups(&claims).is_err());
        }
        let claims = HashMap::from([("realm_access".to_string(), json!({"roles": []}))]);
        assert_eq!(extractor.extract_authoritative_groups(&claims), Ok(vec![]));
    }

    #[test]
    fn extract_user_info_with_all_claims() {
        let extractor = ClaimExtractor::new(default_config());

        let mut claims = HashMap::new();
        claims.insert("groups".to_string(), json!(["admin", "operator"]));

        let user_info = extractor
            .extract_user_info(
                Some("user@example.com".to_string()),
                Some(true),
                Some("John Doe".to_string()),
                Some("John".to_string()),
                Some("Doe".to_string()),
                Some("johndoe".to_string()),
                &claims,
                "user-123".to_string(),
            )
            .unwrap();

        assert_eq!(user_info.subject, "user-123");
        assert_eq!(user_info.email, Some("user@example.com".to_string()));
        assert_eq!(user_info.email_verified, Some(true));
        assert_eq!(user_info.display_name, Some("John Doe".to_string()));
        assert_eq!(user_info.given_name, Some("John".to_string()));
        assert_eq!(user_info.family_name, Some("Doe".to_string()));
        assert_eq!(user_info.preferred_username, Some("johndoe".to_string()));
        assert_eq!(user_info.roles, vec!["admin", "operator"]);
    }

    #[test]
    fn extract_roles_from_array() {
        let extractor = ClaimExtractor::new(default_config());

        let mut claims = HashMap::new();
        claims.insert("groups".to_string(), json!(["admin", "operator", "viewer"]));

        let roles = extractor.extract_roles(&claims).unwrap();
        assert_eq!(roles, vec!["admin", "operator", "viewer"]);
    }

    #[test]
    fn extract_roles_from_comma_separated_string() {
        let extractor = ClaimExtractor::new(default_config());

        let mut claims = HashMap::new();
        claims.insert("groups".to_string(), json!("admin,operator,viewer"));

        let roles = extractor.extract_roles(&claims).unwrap();
        assert_eq!(roles, vec!["admin", "operator", "viewer"]);
    }

    #[test]
    fn extract_roles_from_single_string() {
        let extractor = ClaimExtractor::new(default_config());

        let mut claims = HashMap::new();
        claims.insert("groups".to_string(), json!("admin"));

        let roles = extractor.extract_roles(&claims).unwrap();
        assert_eq!(roles, vec!["admin"]);
    }

    #[test]
    fn extract_roles_handles_whitespace_in_comma_separated() {
        let extractor = ClaimExtractor::new(default_config());

        let mut claims = HashMap::new();
        claims.insert("groups".to_string(), json!("admin , operator ,  viewer  "));

        let roles = extractor.extract_roles(&claims).unwrap();
        assert_eq!(roles, vec!["admin", "operator", "viewer"]);
    }

    #[test]
    fn extract_roles_missing_claim() {
        let extractor = ClaimExtractor::new(default_config());
        let claims = HashMap::new();

        let roles = extractor.extract_roles(&claims).unwrap();
        assert!(roles.is_empty());
    }

    #[test]
    fn extract_user_info_with_minimal_claims() {
        let extractor = ClaimExtractor::new(default_config());

        let claims = HashMap::new();

        let user_info = extractor
            .extract_user_info(
                None,
                None,
                None,
                None,
                None,
                None,
                &claims,
                "user-456".to_string(),
            )
            .unwrap();

        assert_eq!(user_info.subject, "user-456");
        assert_eq!(user_info.email, None);
        assert_eq!(user_info.email_verified, None);
        assert_eq!(user_info.display_name, None);
        assert!(user_info.roles.is_empty());
    }

    #[test]
    fn extract_user_info_keeps_email_verified_absence_distinct_from_false() {
        let extractor = ClaimExtractor::new(default_config());
        let extract = |typed: Option<bool>, custom: HashMap<String, Value>| {
            extractor
                .extract_user_info(
                    Some("user@example.com".to_string()),
                    typed,
                    None,
                    None,
                    None,
                    None,
                    &custom,
                    "user-789".to_string(),
                )
                .unwrap()
                .email_verified
        };

        // Microsoft Entra ID omits the claim; absence must not become `false`.
        assert_eq!(extract(None, HashMap::new()), None);
        let null_claim = HashMap::from([("email_verified".to_string(), Value::Null)]);
        assert_eq!(extract(None, null_claim), None);
        let false_claim = HashMap::from([("email_verified".to_string(), json!(false))]);
        assert_eq!(extract(None, false_claim), Some(false));
        assert_eq!(extract(Some(false), HashMap::new()), Some(false));
        assert_eq!(extract(Some(true), HashMap::new()), Some(true));
    }

    #[test]
    fn extract_roles_from_nested_claim_path() {
        let mut config = default_config();
        config.roles_claim = "realm_access.roles".to_string();
        let extractor = ClaimExtractor::new(config);

        let mut claims = HashMap::new();
        claims.insert(
            "realm_access".to_string(),
            json!({"roles": ["admin", "operator"]}),
        );

        let roles = extractor.extract_roles(&claims).unwrap();
        assert_eq!(roles, vec!["admin", "operator"]);
    }

    #[test]
    fn extract_roles_from_comma_separated_string_ignores_empty_values() {
        let extractor = ClaimExtractor::new(default_config());

        let mut claims = HashMap::new();
        claims.insert("groups".to_string(), json!("admin, operator, ,viewer, "));

        let roles = extractor.extract_roles(&claims).unwrap();
        assert_eq!(roles, vec!["admin", "operator", "viewer"]);
    }
}
