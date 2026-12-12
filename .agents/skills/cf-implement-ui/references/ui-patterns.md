# Web UI patterns and anti-patterns

Use this reference when you implement or review a Web UI change. Paths are relative to `packages/web-ui/src/` unless they start with `docs/` or `packages/`. Cite symbols rather than line numbers, and read the current symbol before you copy it. Several examples are inconsistent elsewhere; copy only the named pattern.

## Design completeness inventory

Visual similarity does not prove completeness. Before implementation, and again before handoff, build an inventory from the approved design:

1. Locate the design source. The canonical reference is `docs/design/CrystalForge/crystal-forge.html`; components are named functions in that file, for example `SystemDetail`, `CvesTab`, `CveDrawer`, and `ScanLogDrawer`. The design's fixture data is inline in that file. `fixtures/crystal-forge.fixtures.json` is a separate snapshot for seeding and screenshot tooling; editing it does not change the design. Follow the [single-file design reference](../../../../docs/knowledge/ui/single-file-design-reference.md). The `components/*.jsx` paths named by older records are historical.
2. For each affected region, list in design order: sections and headings; every control and its action; every field, label, unit, and metadata item; every state (loading, empty, error, unauthorized, stale, partial, long content); every interaction (open, close, select, filter, sort, navigate, mutate, confirm, back and forward); and relationships to other regions, such as which list refreshes after a drawer mutation.
3. Map each entry to its implementation, data source, and owning integration assertion. Mark each entry present, missing, or different. Classify differences with the [contract categories](../../../../docs/knowledge/testing/integration-test-contract.md#deferred-ui-design-parity-follow-up): missing section, order, merged concepts, metadata, interaction, or visual hierarchy.
4. A field with no data contract is a backend gap to report, not a placeholder to invent. Check the [deferred design-parity punch list](../../../../docs/knowledge/testing/integration-coverage-map.md#deferred-ui-design-parity-punch-list) for affected behavior IDs.

Record the inventory in the task or MR impact record. Report every missing or different entry.

## Established patterns

| Need | Current example | What to copy |
| --- | --- | --- |
| Detail drawer | `views/cves.rs`: `ExactCveFleetDrawer` and its body `FleetCveDetailBody` | Backdrop and `aside role="dialog"`, focus restore and sentinels, header identity and actions, mutation callouts, a state enum match, then body sections. |
| Stale-response guard | `views/cves.rs`: `request_token_is_current` with a generation signal and a `use_drop` mounted flag; `views/evaluations.rs`: `publish_list` | Apply a response only if its request token is still the newest and the component is still mounted. |
| Selection change | `views/cves.rs`: the drawer is keyed on the selection | Keying the drawer remounts it so tabs, dialogs, errors, and generations reset for a new row. |
| Refresh after mutation | `views/evaluations.rs`: `active_refresh` changes the queue key, reloads the list, and then refreshes the open drawer | Refresh every region that shows the mutated data, not only the region that made the request. For the refreshing state only, see the `views/cves.rs` drawer, which bumps its own refresh generation but does not refresh the CVE list. |
| Loading, empty, error, 403 | `views/cves.rs`: `FleetDetailState` and `fleet_error_state` | Separate rendered states with `role="status"` or `role="alert"` and a retry action. `components/loading.rs` provides `LoadingSpinner` and `ErrorMessage`. No shared empty or unauthorized component exists. |
| Domain adapter | `environments/adapter.rs`: `api_to_environment_item` and its unit tests | Map DTOs to view state outside markup in pure, tested functions. |
| URL state and history | `views/cves.rs`: `sync_cve_url_state` and its `popstate` listener; `views/system_detail.rs` tab handling | Store selection and filters in the URL. Opening or closing a drawer pushes history; back and forward restore it. |
| Tokens and components | `--cf-*` variables in `packages/web-ui/assets/app.css`, `components/chips.rs`, `components/status_badge.rs` | Use `--cf-*` variables for color. `theme.rs` holds shared Tailwind class constants, some with raw Tailwind colors. Showcase demos are in `views/style_guide.rs` and `showcase/fixtures.rs`. |

## Anti-patterns

- Starting a detail fetch for each selection with no stale-response guard, as in `views/systems_list.rs`. A late reply for row A can overwrite row B.
- Leaving drawer state unkeyed when the selection changes. `EvalDrawer` in `views/evaluations.rs` keeps its `drawer_tab` across targets.
- Refreshing only the drawer after a mutation while the list still shows old values, as the `views/cves.rs` triage drawer does.
- Hard-coded hex or raw Tailwind colors instead of `--cf-*` variables. The `views/cves.rs` drawer body and `ErrorMessage` contain existing examples.
- Duplicated markup across branches of one drawer, as in the Queue and History branches of `EvalDrawer`.
- Showing an unavailable or failed state as empty or clean.
- Calling `crate::api::client` from a view when the domain has an adapter.
- Inventing fields, counts, or labels that the API does not provide.

## Failure diagnosis

- **The browser shows the old build:** Rust changes recompile, while RSX and style changes hot-reload. Check the build output and network panel before you call the preview current.
- **The API works but the browser does not:** Check `cf_backend_origin` in local storage and the API origin in network requests.
- **Missing styles:** Tailwind is generated once at startup. Regenerate it or run a task-owned watcher.
- **Backend changes are not visible:** Restarting Dioxus does not restart the backend. Rebuild and restart the task-owned backend.
