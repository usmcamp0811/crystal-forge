# Crystal Forge Source Documentation Standard

Use this standard when writing or reviewing documentation under the
[implementation standards in `AGENTS.md`](../../AGENTS.md#implementation-standards).

## Source documentation and technical writing

These rules apply to source comments, Rust documentation comments, architecture notes, design notes, task notes, MR descriptions, user-facing technical text, and other technical prose created or modified by an agent.

The key words **MUST**, **MUST NOT**, **SHOULD**, **SHOULD NOT**, and **MAY** in this standard are normative and are interpreted as described by [IETF BCP 14](https://www.rfc-editor.org/info/bcp14), [RFC 2119](https://www.rfc-editor.org/rfc/rfc2119), and [RFC 8174](https://www.rfc-editor.org/rfc/rfc8174).

Agents MUST use these published standards as the baseline instead of inventing an ad hoc documentation style:

- [The Rust Style Guide](https://doc.rust-lang.org/style-guide/) controls Rust source and comment formatting.
- [The rustdoc Book](https://doc.rust-lang.org/rustdoc/) controls Rust API documentation behavior and doctests.
- [Rust RFC 1574](https://rust-lang.github.io/rfcs/1574-more-api-documentation-conventions.html) controls Rust API documentation conventions.
- [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/documentation.html) controls expectations for complete and useful Rust public API documentation.
- [ASD-STE100 Simplified Technical English, Issue 9](https://www.asd-ste100.org/) controls technical prose style, subject to necessary Rust, Nix, SQL, protocol, product, and Crystal Forge terminology.
- [ISO/IEC/IEEE 42010:2022](https://www.iso.org/standard/74393.html) applies when an agent creates or materially changes architecture descriptions. Source comments MUST NOT be used as a substitute for required architecture documentation.

Repository-specific rules below are intentionally stricter when needed. Do not interpret any cited guideline as permission to weaken an explicit rule in this standard.

### Documentation objective

Code MUST communicate its intended semantics, not only its mechanics.

A competent maintainer MUST be able to determine the contract and the reasons for non-obvious behavior without reverse-engineering unrelated code, database constraints, tests, historical commits, or author intent.

When applicable, documentation MUST make these concepts explicit:

- contracts, preconditions, postconditions, and caller obligations;
- invariants and properties that future changes must preserve;
- state meanings, valid state transitions, terminal states, and forbidden transitions;
- side effects and significant operations that intentionally do not occur;
- error conditions, retry behavior, cancellation behavior, and partial-failure behavior;
- concurrency, ownership, locking, ordering, atomicity, and race-prevention assumptions;
- persistence behavior, transaction boundaries, uniqueness assumptions, and data-integrity requirements;
- authorization, trust boundaries, security assumptions, redaction requirements, and sensitive-data handling;
- external protocol, serialization, compatibility, versioning, and deployed-component assumptions;
- units, ranges, thresholds, timeouts, sentinel values, and the reason for arbitrary-looking constants;
- non-obvious business rules and domain semantics;
- non-obvious performance tradeoffs or deliberate optimizations;
- `unsafe` requirements and the local proof that each unsafe operation is valid.

Do not rely on tests as the only description of an intended contract. Tests prove observed behavior. Documentation identifies which behavior is intentional and why.

Do not use comment count, comment-to-code ratio, or documentation volume as a quality target. A comment that only restates identifiers, syntax, or immediately visible control flow SHOULD NOT exist.

### Required Rust documentation

Every public item added or materially modified by a change MUST have useful rustdoc documentation. This includes crates, modules, structs, enums, traits, public fields, functions, methods, associated items, constants, statics, type aliases, and macros. Existing lint configuration does not waive this requirement.

An agent MUST NOT add `allow(missing_docs)` or another suppression to avoid documenting code.

Crate-level and module-level documentation MUST explain responsibility, boundaries, and important invariants when those facts are not already obvious from the surrounding architecture.

Public type documentation MUST explain the semantic meaning of the type and any invariant that valid values maintain.

Public enum documentation MUST explain the meaning of states or variants when they represent a lifecycle, protocol, status, policy, or domain state. Document valid and forbidden transitions when transition rules exist.

Public function and method documentation MUST state the observable contract. Include the following sections when applicable:

- `# Errors` for meaningful error conditions returned by fallible APIs.
- `# Panics` for caller-reachable panic conditions.
- `# Safety` for every `unsafe fn` and unsafe trait contract.
- `# Examples` for non-trivial public APIs. Examples SHOULD be doctests and MUST remain valid when behavior changes.
- `# Aborts` or `# Undefined Behavior` when those conditions are relevant.

The first rustdoc sentence MUST be a concise summary and SHOULD use the RFC 1574 third-person singular present form, for example, `Returns`, `Creates`, or `Schedules`.

Use intra-doc links for related Rust items when they improve understanding. Broken documentation links are defects.

### Required maintainer-facing comments

Private code does not need comments merely because it is private. It MUST be documented when correct maintenance depends on information that cannot be reliably inferred from local names, types, and control flow.

The following implementation concepts MUST have adjacent explanatory documentation when they occur:

- concurrency control, lock ordering, worker ownership, deduplication, and race prevention;
- transaction boundaries and multi-step persistence invariants;
- security or authorization decisions whose placement or ordering matters;
- retry, idempotency, recovery, lease, heartbeat, timeout, or cancellation semantics;
- state-machine transitions and restrictions not enforced completely by the type system;
- compatibility paths, legacy formats, deployed-version assumptions, and temporary workarounds;
- algorithms whose correctness depends on a non-obvious invariant;
- non-obvious performance optimizations or query-shape choices;
- domain rules that would otherwise have to be inferred from implementation behavior;
- arbitrary-looking constants, thresholds, limits, durations, or ordering choices whose source or constraint is external to the local expression;
- deliberate lint suppressions or unusual language/toolchain workarounds.

Use these labels consistently when they make the semantic category clearer:

```rust
// INVARIANT:
// CONCURRENCY:
// SAFETY:
// SECURITY:
// COMPATIBILITY:
// PERFORMANCE:
```

The text after a label MUST state the property or rationale that must remain true. Do not add a label to an obvious comment solely to satisfy this rule.

Every significant `unsafe` block MUST have an immediately preceding `// SAFETY:` comment that explains why the unsafe operation is valid at that exact location. The comment MUST identify the relevant lifetime, aliasing, initialization, bounds, ownership, thread-safety, FFI, or other safety invariant. Writing only what the unsafe expression does is insufficient.

### Comment and rustdoc formatting

Rust comments MUST follow the current Rust Style Guide.

In particular:

- Prefer `//` to `/* ... */`.
- Prefer `///` to `/** ... */`.
- Use `//!` only for crate-level or module-level documentation.
- Put ordinary comments on their own line unless an inline comment is substantially clearer.
- Put one space after `//`, `///`, or `//!`.
- Write ordinary comments as complete sentences unless a short annotation is clearer.
- Start a normal sentence with a capital letter and end it with punctuation.
- Limit lines that consist entirely of comments to 80 characters where the Rust Style Guide permits; never exceed the repository's normal Rust line-width rules.
- Put rustdoc before item attributes as required by the Rust Style Guide.
- Use Markdown in rustdoc according to RFC 1574 and rustdoc conventions.

Do not commit commented-out production code. Version control retains removed implementations.

`TODO` and `FIXME` comments MUST identify a tracked task unless the comment will be resolved in the same change. They MUST state the specific remaining condition, not only `fix this` or equivalent.

Example:

```rust
// TODO(TASK-482): Remove the version-2 compatibility path after all
// supported agents advertise protocol version 3.
```

## Crystal Forge knowledge base

`docs/knowledge/` is the canonical maintainer-facing knowledge base for
Crystal Forge. Start at the [knowledge base index](../knowledge/index.md).

When a change affects documented behavior, architecture, configuration,
operations, security, APIs, data models, UI behavior, or workflows, update
the applicable knowledge concepts in the same change.

Follow these rules:

- Treat current implementation, approved design, proposed behavior, and
  historical behavior as different states. Do not present historical or
  superseded behavior as current.
- Verify current-behavior claims against the implementation. Do not copy
  stale documentation forward merely to preserve text.
- Preserve useful historical rationale in a historical or deprecated concept
  with a clear successor link when appropriate.
- Do not leave known-wrong instructions or diagrams in current guidance with
  only a note saying they are stale. Correct the main text.
- Keep `implementation_status` and other OKF metadata accurate when behavior
  changes.
- Update related indexes and cross-links when concepts are added, renamed,
  split, consolidated, deprecated, or removed.
- Do not invent provenance, verification, approval, timestamps, or
  implementation status.
- Keep operational control files such as `AGENTS.md` separate from ordinary
  knowledge concepts.

### Architecture and diagrams

All authored architecture, workflow, state, sequence, relationship, and UI
structure diagrams in project documentation MUST use Mermaid.

Do not add new ASCII or Unicode box-and-arrow diagrams.

When replacing or modifying a diagram:

- preserve meaningful nodes, relationships, direction, labels, conditions,
  retries, failure paths, trust boundaries, and authority boundaries;
- choose the Mermaid diagram type that matches the semantics;
- verify the diagram against the current implementation or the approved design
  that owns the behavior;
- do not simplify away important behavior only to make the diagram easier to
  render.

Literal command output, source code, configuration examples, logs, and test
fixtures are not diagrams and MUST remain literal when their exact text matters.

### Current architecture boundaries

Documentation MUST preserve these current Crystal Forge boundaries unless an
approved design explicitly changes them:

- The server owns persistence, authorization, authoritative evaluation,
  coordination, and server-side domain policy.
- API-only builders do not access PostgreSQL directly.
- Builders obtain work and report results through authenticated server APIs.
- Builder-side source re-evaluation, when configured, verifies the
  server-authorized build plan; it does not replace server-authoritative
  evaluation.
- Agents communicate with the server, not builders.
- The Dioxus Web UI communicates through Crystal Forge APIs. It does not read
  PostgreSQL directly.
- Grafana is not the primary Crystal Forge product UI or architectural control
  surface. Any remaining Grafana support must be described as optional,
  legacy, testing, or historical according to its actual status.

### Documentation verification

For changes that affect `docs/knowledge/`, run the repository-owned
documentation validation through Nix:

```bash
nix build .#okf-knowledge -L
```

### Technical writing standard

Technical prose MUST follow ASD-STE100 principles to the extent that they are compatible with exact software terminology.

Agents MUST:

- use short, direct, declarative sentences;
- use active voice when the actor is known and active voice improves clarity;
- use one term consistently for one concept instead of rotating through synonyms;
- use exact identifiers, state names, units, boundaries, and conditions;
- make cause and effect explicit;
- make required, prohibited, optional, and conditional behavior explicit;
- use project and domain terms consistently with the code and design documents;
- prefer specific nouns over vague references such as `this`, `that`, `it`, or `they` when the referent could be ambiguous;
- separate distinct requirements or actions instead of joining unrelated ideas in one long sentence;
- state negative guarantees when they are part of the contract, such as operations that MUST NOT enqueue work, mutate state, reveal existence, or retry;
- keep prose concise without omitting information needed for safe maintenance.

Agents MUST NOT use filler or vague technical prose such as `it is important to note`, `basically`, `simply`, `as needed`, `appropriately`, `properly`, or `handle this` unless the sentence defines the exact condition or behavior.

Project names, Rust identifiers, SQL identifiers, API names, protocol terms, security terms, and other necessary subject-specific vocabulary are permitted even when they are not in the ASD-STE100 general dictionary.

### Documentation maintenance and review gate

Documentation is part of the implementation, not a follow-up activity.

When behavior changes, the same change MUST update every affected source comment, rustdoc contract, architecture note, design document, example, and tracked technical description within the active task's scope.

Stale documentation is a correctness defect. An agent MUST remove or correct a comment that no longer describes the resulting code.

Before reporting implementation ready for review, the agent MUST inspect the diff specifically for documentation quality and confirm:

- every new or materially changed public Rust item is documented;
- required `# Errors`, `# Panics`, `# Safety`, and `# Examples` sections are present where applicable;
- every significant unsafe block has a valid local `SAFETY` rationale;
- non-obvious concurrency, persistence, security, compatibility, state, and performance semantics are documented;
- no comment merely paraphrases obvious code;
- no stale comment remains after implementation changes;
- no untracked `TODO` or `FIXME` was introduced;
- rustdoc examples and links affected by the change are verified when practical.

If the repository already provides documentation lints or rustdoc checks, run them. For Rust API changes, run the applicable rustdoc build or doctest command through the repository's Nix environment when it is needed to verify the changed documentation. Do not modify repository-wide lint policy solely to make an unrelated task pass.
