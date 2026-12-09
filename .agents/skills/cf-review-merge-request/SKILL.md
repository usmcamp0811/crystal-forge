---
name: cf-review-merge-request
description: Independently review a Crystal Forge merge request or branch against its approved task and exact base. Use to find regressions, scope drift, unsafe changes, or missing verification without editing or merging.
---

# Review a merge request

1. Follow [AGENTS.md](../../../AGENTS.md). Treat review as read-only unless the user additionally asks for changes. Identify the exact head and intended base. For stacked work, compare to the predecessor, not the integration branch. Read the task, approved design, and [MR template](../../../.gitlab/merge_request_templates/default.md). Treat the author's summary and verification claims as leads, not proof.
2. Read the full scoped diff and the source around each affected boundary. Check acceptance criteria and non-goals. Prioritize defects in correctness, authorization, data integrity, compatibility, and error behavior. Check migration immutability and SQLx metadata when relevant. Flag unnecessary complexity where a simpler complete solution is available.
3. Check that changed contracts, rationale, and required Rust documentation agree with the implementation. Compare applicable UI states against the approved design and check the impact record and owning scenario. Prefer current source and approved requirements over screenshots or historical behavior alone.
4. Check that evidence matches the review revision and covers the changed contracts. Distinguish a passed gate from a preview, `.run` artifact, or older successful pipeline. Run targeted checks if authorized and feasible under the remote-build rules; state what was not independently verified.
5. Report findings first, in severity order, with file/line, affected behavior, and a concise correction or acceptance criterion. If there are no findings, say so and identify remaining evidence gaps. Do not post review comments, approve, or merge on the user's behalf without explicit instruction.
