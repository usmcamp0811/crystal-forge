-- REST API access tokens (CF-AGENT-ACCESS-001 milestone M5, TASK-534.10.1).
--
-- Adds the `api` audience next to `mcp` and the `systems:read` scope. An `api`
-- token authenticates only the allow-listed GET routes under `/api/v1`
-- (`crate::auth::api_token::API_TOKEN_ROUTES`); an `mcp` token authenticates
-- only `POST /mcp`. Existing rows keep audience `mcp` and their scopes.
--
-- The scope list repeats the service catalog (`SCOPES` in
-- `services/access_tokens.rs`) at the database boundary, as in 0336, 0343,
-- 0346 and 0348. This migration has a higher version than all of them, so it
-- leaves the final constraint in every migration order.

ALTER TABLE api_access_tokens
    DROP CONSTRAINT IF EXISTS api_access_tokens_audience_check;

ALTER TABLE api_access_tokens
    ADD CONSTRAINT api_access_tokens_audience_check
    CHECK (audience IN ('mcp', 'api'));

ALTER TABLE api_access_token_scopes
    DROP CONSTRAINT IF EXISTS api_access_token_scopes_scope_check;

ALTER TABLE api_access_token_scopes
    ADD CONSTRAINT api_access_token_scopes_scope_check
    CHECK (scope IN ('cves:read','poams:read','provenance:read','scans:request',
                     'poams:write','poams:verify','poams:close','poams:create',
                     'policies:read','policies:draft','policies:import',
                     'bundles:read','bundles:draft','compliance:preview',
                     'systems:read'));
