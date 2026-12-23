---
id: TASK-565
title: Serve Swagger UI for the published REST OpenAPI contract
status: Backlog
assignee: []
created_date: '2026-12-23T03:15:40Z'
updated_date: '2026-12-23T03:30:53Z'
field_updated_at:
  content: '2026-12-23T03:30:53.946Z'
labels:
  - api
  - docs
dependencies:
  - TASK-534.10.2
priority: medium
type: feature
ordinal: 596000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem

The REST contract for api access tokens exists as OpenAPI 3.1 (packages/default/crates/cf-server/openapi/api-token-rest.json, TASK-534.10.1). Integrators have no browsable, interactive view of it and no stable download URL.

## Desired outcome

Crystal Forge serves an interactive Swagger UI for the published REST integration contract on the same origin, with try-it-out using an explicitly supplied api token only.

## Approved decisions (owner, 2026-12-22)

| Topic | Decision |
| --- | --- |
| Documentation URL | `/api/docs` |
| OpenAPI document | `/api/openapi.json` (the existing contract file, served as is) |
| Try it out | Enabled, bearer authentication only |
| Hosting | Same origin |
| Asset packaging | Pinned Nix dependency, served locally; no CDN |
| Page authentication | Existing browser session |
| Token persistence | Disabled (`persistAuthorization: false`) |
| External validation | Disabled (`validatorUrl: null`) |
| API coverage | Published REST integration endpoints only |

Mixed credentials: the REST admission rejects a request that carries both a session cookie and a cfat_ bearer token (401). This rule is NOT relaxed. Swagger UI must send API requests without browser cookies: a `requestInterceptor` sets `credentials: "omit"` for `/api/v1/` requests and refuses any cross-origin request URL, for example:

```javascript
requestInterceptor: (request) => {
  const url = new URL(request.url, window.location.origin);
  if (url.origin !== window.location.origin) {
    throw new Error("Cross-origin API requests are prohibited");
  }
  if (url.pathname.startsWith("/api/v1/")) {
    request.credentials = "omit";
  }
  return request;
}
```

Verify this against the pinned Swagger UI version (that its fetch honors `credentials` from the interceptor and that a thrown error stops the request) before implementation.

## Non-goals

- Relaxing the cookie-plus-bearer rejection.
- Documenting browser-only routes.
- Generating OpenAPI from Rust code (separate task).
<!-- SECTION:DESCRIPTION:END -->

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 Swagger UI is served at /api/docs from pinned local assets and requires a browser session; /api/openapi.json serves the published contract
- [ ] #2 Try-it-out sends API requests with credentials omitted and only an explicitly entered bearer token; cross-origin request URLs are refused; the token is not persisted and no external validator is contacted
- [ ] #3 The requestInterceptor and credentials-omit behavior is verified against the pinned Swagger UI version
- [ ] #4 Browser integration test: a logged-in Admin using a restricted api token through Swagger UI sees only the token's permitted environments, not the Admin's full authority
- [ ] #5 The cookie-plus-bearer rejection (401) is unchanged and covered by a test
<!-- AC:END -->
