# Contributing to zeesm

The repository contains an executable Rust daemon, coordinator emulator and optional browser UI. Build and E2E commands, verified behavior and remaining requirements are recorded in [Implementation and acceptance status](docs/implementation-status.md). Start with the [vision](docs/vision.md), [architecture](docs/architecture.md), and [decision register](docs/decisions.md).

Keep product priorities in their documented order. Explain the behavior a change enables, its resource costs, its compatibility boundaries, and how it will be verified. A modern library or language feature is useful only if it improves those outcomes.

For documentation changes, check local links, examples and consistency between requirements, architecture, contracts, limits and implementation status. Validate implementation against the selected product specification and operating scenarios. Measurements may justify explicit design revisions; they do not become support claims without the corresponding evidence.

Documentation describes the current project state. Update requirements and design in place; omit conversational history, clarification notes, personal decision attribution, and superseded alternatives. Preserve technical rationale, source provenance, and explicit validation status.

Describe the complete intended product without development phases, reduced prototype scope, or staged feature deferrals. Product priorities rank design tradeoffs; optional components are deployment choices. Preserve selected decisions and clearly distinguish design targets from verified support.

Device contributions should name the model, manufacturer fingerprint, firmware when known, implemented functions, known omissions, source provenance, and sanitized input/output fixtures. Physical validation and fixture validation are different support levels. Remove credentials and network keys from shared traces.

Original project code, documentation and profiles use [GPL-3.0-or-later](LICENSE). Contributions must be compatible with that license. Reference repositories keep their own licenses: the inspected herdsman and converter code is MIT, HA/ZHA is Apache-2.0, and Z2M application code is GPL-3.0. Preserve upstream notices and record file/commit provenance for reused material. Reimplement Z2M protocol behavior from its contracts; do not copy GPL-only application code into the core. This is the project's contribution policy, not a claim that every upstream file or dependency has been audited.

Keep reference checkouts separate from development work. Do not alter the user's existing Z2M/herdsman branches to obtain a clean benchmark; use a separate pinned baseline when needed.
