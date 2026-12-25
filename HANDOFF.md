# HANDOFF.md — working state for agents

Agent-facing handoff notes. AGENTS.md owns the **rules**; this file owns the
**state**: where the project stands, which decisions were made and why, and
what is still open. Update this file (in the same commit) whenever you change
something the next session needs to know.

## Quick orientation

- What this repo is: `rurouting` — a headless Specctra DSN / KiCad JSON
  autorouter with a CLI and an MCP server.
- Read order: AGENTS.md (rules) → this file (state) → docs/ (topic pages).
- Pipeline: `sexpr` → `dsn`/`kicad` → `model`/`geom` → `connectivity`/`grid`/
  `router` → `drc`/`ses`, shared through `engine` and exposed by `cli`/`mcp`;
  `specctra_rules` applies supplemental rule files.
- Local loop: `just setup` (once) → `just check` (local hooks) → commit/push.
  CI/release use the context-free `just verify`, `just build-release` and
  `just deps`.
- Tests: `just test` (cargo-nextest when installed, otherwise `cargo test`).

## Current state (2026-12-25)

- Implemented the headless pipeline: S-expression reader, Specctra DSN
  reader, `KiCad` JSON board reader, supplemental `.rules`/`.kicad_dru`/
  `.kicad_pro`/`.kicad_pcb` readers, integer geometry, board/net-class/via/
  keepout model, per-net clearance matrix (typed item classes and class pairs).
- Routing: per-class clearance-aware maps, plane connectivity via a per-net
  union-find, plane target routing, plane-as-obstacle mode, deterministic A*
  grid router with via transitions, `fromto`/MST connection planning,
  rip-up/reroute with soft searches, post-route optimizer (per-pass map rebuild,
  reroute/no-via candidates, weighted cost and improvement threshold), optional
  fanout vias for high-pin-count components, optional teardrop stubs, and
  deterministic speculative multithreading (distinct-net batches, immutable map
  snapshots, ordered merge and conflict validation).
- Output/checks: DRC JSON report, Specctra SES writer, shared engine
  configuration layer.
- MCP server: stdio newline-delimited JSON-RPC and HTTP JSON-RPC (`POST
  /v1/mcp`, `GET /.well-known/agent.json`, `GET /health`) with `route`, `drc`
  and `inspect` tools.
- CLI: `-de` accepts a `+`-separated primary `.dsn`/`.json` plus supplemental
  files; `-do`, `-drc`, `-mp`, `-mt`, `-inc` and the long `--router.*` flags
  (passes, grid pitch, edge clearance, plane obstacle, optimizer, threads,
  fanout, teardrops). GUI and REST API remain unsupported; `-mcp_server.enabled`
  points to `rurouting mcp`.
- `just check` is green: fmt, docs alignment, clippy with all/pedantic denied,
  cargo audit, cargo deny and tests. Unit tests cover parsing, geometry, DSN,
  clearance matrix, planes, grid, router, optimizer, fanout, teardrops, DRC,
  SES, MCP handlers, `KiCad` files and rules; CLI tests cover routing, DRC,
  MCP stdio, KiCad JSON and combined supplemental inputs.
- Real-fixture validation: `Issue026-J2_reference.dsn` (2 layers, 24 nets,
  65 pads, 33 connections) routes 33/33 with 0 DRC violations in about 300 ms
  with the release build and one worker thread (about 725,000 A* nodes,
  942 x 511 grid at 50 um pitch); eight workers are comparable on this small
  board. A batch of
  40 small reference fixtures all parsed; remaining non-zero exits are mostly
  pad-to-edge DRC reports and geometry/feature parity cases.
- `reference/freerouting/` is a local, git-ignored checkout used for
  validation. No Freerouting source code or fixtures are committed.
- The repository is local-only: `main` has the commits and no remote has been
  created.

## Decisions

- Coordinates are exact integers; DSN coordinates are multiplied by the file
  resolution. Geometry and shape distances use integer arithmetic.
- Clearance resolves through a pairwise matrix over trace, SMD, pin, via, area
  and boundary classes. Typed DSN rules and `class_class` scopes populate it;
  non-default classes with explicit clearance use their class for all item
  types. `KiCad` rules raise class/item pairs conservatively.
- Obstacle inflation is `clearance + trace_width / 2` plus one grid pitch.
  Board-edge cells are a separate marker pads may override; real copper
  conflicts are never overridable. Grid pitch is quarter of the smallest
  clearance, clamped to 25-100 um, and coarsened above four million cells per
  layer.
- Planes: a per-net union-find over pads, existing traces, existing vias and
  planes finds components already connected; components not touching a plane
  are routed to the plane. Non-signal layers are only used for via landings.
  `--router.plane_as_obstacle` marks planes for foreign nets while preserving
  pads/traces already there.
- Optimizer: each pass rebuilds maps once, re-routes connections with vias or
  detours >50% over pin-to-pin Manhattan distance, tries a no-via candidate,
  and accepts a lower weighted cost (Manhattan length + 10 pitches per via).
  Stops on the configured improvement threshold or max passes.
- Multithreading: with more than one worker, batches contain connections from
  distinct nets; each thread searches an immutable map snapshot; results merge
  in connection-index order and conflicting candidates are retried. Output is
  deterministic for a fixed thread count and input.
- KiCad/rules: `.rules` updates widths, typed clearances, classes and via
  padstacks; `.kicad_pro` supplies minimum width and copper-to-edge overrides;
  `.kicad_pcb` reads setup minima and zone clearance floors; `.kicad_dru`
  translates clearance/creepage constraints using `NetName`/`NetClass`
  conditions and applies unknown condition terms conservatively. `KiCad` JSON
  follows Freerouting's schema (y axis negated, `resolution` scaling).
- Fanout is opt-in for components with at least `fanout_min_pins` unique pins
  and scans deterministic ring offsets; teardrops are opt-in widened straight
  stubs validated against foreign copper. Both are approximations, not full
  Freerouting stages.
- DRC reports pads near the board outline as edge-clearance violations;
  `--router.copper_to_edge_clearance_um=0` disables that check.
- Freerouting is a GPLv3 reference for requirements and algorithms; this
  implementation is independent and does not vendor its code or fixtures.

## Open threads

- Geometric push-and-shove is not implemented; rip-up/reroute and the
  optimizer are the substitute.
- Initial `.ses` session input is not supported.
- `KiCad` thermal/antipad topology, zone refill connectivity and full `.kicad_dru`
  condition expressions (geometry functions, type filters) are not modeled.
- Full BGA escape/fanout routing; current fanout is a heuristic ring search.
- Teardrops are widened straight stubs, not tapered polygons.
- Dense boards may still need a finer `--router.grid_pitch_um`.
- Pins placed on the outline can produce edge-clearance DRC reports; decide
  whether to model Freerouting's pin-near-edge exception.
- MCP HTTP has no SSE/WebSocket event streams; only JSON-RPC POST and the
  metadata endpoints exist.

## Validation commands

```bash
just check
cargo run -- -de tests/fixtures/two_pin.dsn -do /tmp/two_pin.ses -drc /tmp/two_pin.drc.json
cargo run -- -de tests/fixtures/kicad_board.json -do /tmp/kicad.ses
cargo run -- -de tests/fixtures/two_pin.dsn+tests/fixtures/two_pin.rules+tests/fixtures/two_pin.kicad_dru+tests/fixtures/two_pin.kicad_pro+tests/fixtures/two_pin.kicad_pcb -do /tmp/combo.ses
cargo run -- mcp                                   # stdio JSON-RPC
cargo run -- mcp --http 127.0.0.1:8765              # HTTP JSON-RPC
cargo run -- -de reference/freerouting/fixtures/Issue026-J2_reference.dsn \
  -do /tmp/issue026.ses -drc /tmp/issue026.drc.json
```
