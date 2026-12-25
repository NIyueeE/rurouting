# HANDOFF.md — working state for agents

Agent-facing handoff notes. AGENTS.md owns the **rules**; this file owns the
**state**: where the project stands, which decisions were made and why, and
what is still open. Update this file (in the same commit) whenever you change
something the next session needs to know.

## Quick orientation

- What this repo is: `rurouting` — a headless Specctra DSN autorouter.
  Read order: AGENTS.md (rules) → this file (state) → docs/ (topic pages).
- Pipeline: `sexpr` → `dsn` → `model`/`geom` → `grid`/`router` → `drc`/`ses`,
  driven by `cli`.
- Local loop: `just setup` (once) → `just check` (local hooks) → commit/push.
  CI/release use the context-free `just verify`, `just build-release` and
  `just deps`.
- Tests: `just test` (cargo-nextest when installed, otherwise `cargo test`).

## Current state (2026-12-25)

- Implemented the core headless pipeline: S-expression reader, Specctra DSN
  reader, integer geometry, board/net-class/via/keepout model, per-class
  obstacle maps, deterministic A* grid router, `fromto` and MST connection
  planning, via transitions, rip-up/reroute, path straightening, DRC JSON
  report, SES writer and the `-de`/`-do`/`-drc` CLI.
- `rurouting mcp` is a reserved entry point (exit code 3); `src/mcp.rs` is
  the placeholder. The `hello` subcommand exists only for the image smoke
  test.
- `just check` is green: fmt, docs alignment, clippy with all/pedantic denied,
  cargo audit, cargo deny and tests. Unit tests cover the parser, geometry,
  grid, router, DRC and SES; CLI tests cover one-layer routing, two-layer via
  routing, DRC, SES and the MCP exit code.
- Real-fixture validation: `Issue026-J2_reference.dsn` (2 layers, 24 nets,
  65 pads, 33 connections) routes 33/33 with 0 DRC violations in about 190 ms
  with the release build (444,274 A* nodes, 942 x 511 grid, 50 um pitch) in
  this container. A batch of 40 small reference fixtures all parsed; the
  remaining non-zero exits are dominated by pad-to-edge DRC reports and
  plane/optimizer scenarios outside the current scope.
- `reference/freerouting/` is a local, git-ignored checkout used for
  validation. No Freerouting source code or fixtures are committed.
- The repository is local-only: `main` has the initial commit and no remote
  has been created (the user chose local initialization).

## Decisions

- Coordinates are exact integers; a DSN coordinate is multiplied by the file
  resolution. Geometry and shape distances use integer arithmetic.
- Clearance is resolved by a pairwise matrix over trace, SMD, pin, via, area
  and boundary classes. Typed DSN rules (`default_smd`, `smd_smd`, ...) and
  `class_class` scopes populate it; non-default classes with their own
  clearance rule use their class for all item types.
- Obstacle inflation is `clearance + trace_width / 2` plus one grid pitch.
  Board-edge cells are a separate marker that pads may override; real copper
  conflicts are not overridable.
- Grid pitch is adaptive: quarter of the smallest clearance, clamped to
  25-100 um, and coarsened above four million cells per layer.
- The router is deterministic and single-threaded. `--router.max_threads` is
  accepted but unused. Determinism comes from sorted nets/pins and state-index
  heap tie-breaking.
- DRC reports pads near the board outline as edge-clearance violations;
  `--router.copper_to_edge_clearance_um=0` disables that check.
- The CLI keeps the Freerouting batch surface (`-de`, `-do`, `-drc`, `-mp`,
  `-mt`, `-inc` and the long `--router.*` forms) and rejects GUI/API/MCP
  server enablement. `-de` accepts `+`-separated inputs and picks the `.dsn`.
- Freerouting is treated as a GPLv3 reference for requirements and
  algorithms; this implementation is independent and does not vendor its
  code or fixtures. See the README acknowledgements.

## Open threads

- Plane/conduction-area connectivity and plane obstacles. Planes are parsed
  and stored but not routed.
- Fanout/BGA escape, shove, teardrop and the full optimizer. The current
  optimizer stage only straightens paths.
- Multi-threaded routing while preserving deterministic output.
- MCP server implementation behind `src/mcp.rs`.
- CLI parity for `.rules`, `.kicad_dru`, `.kicad_pro`, `.kicad_pcb` and KiCad
  JSON input.
- Dense boards may still need a finer `--router.grid_pitch_um`; the default
  adaptive pitch is a heuristic, not a guarantee.
- Pins placed on the outline can produce edge-clearance DRC reports; decide
  whether to model Freerouting's pin-near-edge exception.

## Validation commands

```bash
just check
cargo run -- -de tests/fixtures/two_pin.dsn -do /tmp/two_pin.ses -drc /tmp/two_pin.drc.json
cargo run -- -de reference/freerouting/fixtures/Issue026-J2_reference.dsn \
  -do /tmp/issue026.ses -drc /tmp/issue026.drc.json
```
