---
id: TASK-567
title: 'Design importer: support Claude exports with named ext_resources'
status: Backlog
assignee: []
created_date: '2026-12-23T14:27:21Z'
updated_date: '2026-12-23T15:13:31Z'
field_updated_at:
  content: '2026-12-23T15:13:31.317Z'
labels:
  - design
  - tooling
dependencies: []
priority: high
type: bug
ordinal: 599000
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
## Problem

packages/devScripts/web-ui/design-parity/import-design-export.py rejects the Claude HTML export of 2026-12-23 (Access Tokens REST audience update): "Unsupported external resources/nested pages: __bundler/ext_resources". Earlier exports had an empty ext_resources list. This export lists 69 entries of the form {"id": "packed-file:<path>", "uuid": "<manifest id>"} (for example packed-file:components/AccessTokens.jsx, packed-file:data-caches.js); every uuid is present in the 72-entry manifest. The canonical reference docs/design/CrystalForge/crystal-forge.html therefore cannot be updated, and UI work must read the decoded export instead.

## Desired outcome

The importer accepts named ext_resources when every entry resolves to a manifest resource, reproduces how the runtime resolves packed-file names, keeps deterministic output (stable labels, identical bytes on reimport), and still fails on unresolved or unsupported shapes. Extend test_import_design_export.py with a fixture of this shape, then import the 2026-12-23 export (sha256 399d8c0629919adee4fab0908936bd4f1d707fe5ca7d449e786cfd1cf13a9212).
<!-- SECTION:DESCRIPTION:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Implemented on the TASK-534.10.2 branch (commit 'TASK-534.10.2: import the 2026-12-23 design export'): named ext_resources, image assets written next to the output, CDN tag mapping by integrity (owner decision 2026-12-23: restore CDN script tags), 10 importer tests pass, design-parity manifest contracts OK. Close when that MR merges.
<!-- SECTION:NOTES:END -->
