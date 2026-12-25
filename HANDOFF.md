# HANDOFF.md — working state for agents

Agent-facing handoff notes. AGENTS.md owns the **rules**; this file owns the
**state**: where the project stands, which decisions were made and why, and
what is still open. Update this file (in the same commit) whenever you change
something the next session needs to know.

## Quick orientation

- What this repo is: `rurouting` — a Rust PCB autorouter. No router code
  exists yet; `src/main.rs` is the template's hello-world stub.
- Read order: AGENTS.md (rules) → this file (state) → docs/ (topic pages).
- Local loop: `just setup` (once) → `just check` (local hooks) → commit/push.
  CI/release use the context-free `just verify`, `just build-release` and
  `just deps`.
- Tests: `just test` (cargo-nextest when installed, otherwise `cargo test`).

## Current state (2026-12-25)

- Repository scaffolded from `rust-agents-template` with the rename checklist
  in `docs/using-this-template.md` applied: package name `rurouting`, version
  `0.1.0`, repository URL, README pair, LICENSE and source doc comment.
- `reference/freerouting/` is a local, git-ignored checkout of
  <https://github.com/freerouting/freerouting> used as the reference
  implementation. It is not part of the repository.
- No router functionality yet: `cargo run` prints the template's greeting and
  `tests/cli.rs` asserts it.

## Decisions

- Start from the template's strict lint policy (`unsafe_code = "forbid"`,
  clippy `all`/`pedantic` denied); waivers follow AGENTS.md §2.
- Keep the reference implementation outside version control; consult it
  locally while porting behavior.
- Version starts at `0.1.0`; `CHANGELOG.md` records the scaffold under
  `## [Unreleased]` and has no release section yet.

## Open threads

- Define the router's scope, CLI and input format (Specctra DSN is the
  reference implementation's interface).
- Replace the hello-world stub and its smoke test with the first real
  subcommand.
- Decide the crate/module layout before the first feature commit.
