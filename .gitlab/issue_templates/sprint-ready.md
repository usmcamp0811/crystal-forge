# Title

---

# Problem Statement

<!--
Clear description of the problem in plain language.
-->

---

# Goal

<!--
What should be true after this task is complete?
Describe outcome, not implementation.
-->

---

# Non-Goals

<!--
Explicitly state what this task does NOT include.
Prevents scope creep.
-->

-
-

---

# Acceptance Criteria

<!--
All criteria must be objective and testable.
-->

- [ ]
- [ ]
- [ ]

---

# Architectural Constraints

<!--
Required boundaries.
Examples:
- No business logic in UI
- Must follow service pattern
- No schema changes
-->

---

# Verification Plan

Automated:

- Farm builds of the affected component derivations (check phases run unit tests)
- Owning integration scenarios
- Applicable database-test selections (`database-tests` and/or `database-launcher-tests` CI jobs), if database-backed behavior changes
- `nix flake check --keep-going`, if required by the scope

Manual:

<!--
Describe manual testing
-->

---

# Impact Areas

<!--
UI | API | Domain | Infrastructure | Database
-->

---

# Risk Level

Low | Medium | High

<!--
Explain
-->

---

# Dependencies

<!--
Blocking tasks
-->

---

# Follow-Up Tasks (if discovered during grooming)

<!--
These remain Backlog items
-->
