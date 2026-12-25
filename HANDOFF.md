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
- Routing: per-class clearance-aware maps with corridor rasterization and
  parallel per-class building on a `rayon` pool, plane connectivity via a
  per-net union-find, plane target routing, plane-as-obstacle mode,
  deterministic A* grid router using a reusable monotone `radix-heap` with
  packed 64-bit `(f, g)` keys, packed generation/g state and grouped via links,
  `fromto`/MST connection planning, rip-up/reroute with soft searches,
  negotiated-congestion rounds (per-cell corridor history cost, failed-first
  reordering, best-round retention and a two-round stagnation guard), priority
  net classes, deterministic per-search step limit, post-route optimizer
  (reusing the winning round's maps on its first pass, per-pass reroutes/no-via
  candidates, weighted cost and improvement threshold), optional fanout vias
  for high-pin-count components, optional teardrop stubs, and deterministic
  speculative multithreading with a reusable `rayon` worker pool and Searcher
  buffers (distinct-net batches, immutable map snapshots, ordered merge and
  conflict validation).
- Output/checks: DRC JSON report, Specctra SES writer, shared engine
  configuration layer.
- MCP server: stdio newline-delimited JSON-RPC 2.0 and stateless, JSON-only
  Streamable HTTP at `POST /mcp` (alias `/v1/mcp`), `GET /.well-known/agent.json`
  and `GET /health`; protocol 2025-06-18 with validated `initialize`/params,
  JSON Schema 2020-12 tool contracts, `structuredContent`, loopback Origin/CORS
  checks, bounded request/concurrency limits and optional
  `RURUTING_MCP_TOKEN` bearer auth; `route`, `drc` and `inspect` tools.
- CLI: `-de` accepts a `+`-separated primary `.dsn`/`.json` plus supplemental
  files; `-do`, `-drc`, `-mp`, `-mt`, `-inc` and the long `--router.*` flags
  (passes, negotiation rounds, per-search step limit, priority net classes,
  grid pitch, edge clearance, plane obstacle, optimizer, threads, fanout,
  teardrops). GUI and REST API remain unsupported; `-mcp_server.enabled`
  points to `rurouting mcp`.
- `just check` is green: fmt, docs alignment, clippy with all/pedantic denied,
  cargo audit, cargo deny and tests. Unit tests cover parsing, geometry, DSN,
  clearance matrix, planes, grid, corridor-rasterization equivalence,
  parallel-map equivalence, router, negotiation/stagnation, priority classes,
  step limits, optimizer, fanout, teardrops, DRC, SES, MCP
  JSON-RPC/schema/HTTP/stdio handlers, `KiCad` files and rules; CLI tests cover
  routing, DRC, negotiated flags, MCP stdio/HTTP and combined supplemental
  inputs.
- Real-fixture validation: `Issue026-J2_reference.dsn` (2 layers, 24 nets,
  65 pads, 33 connections) routes 33/33 with 0 DRC violations. In the release
  build on this 20-logical-CPU container, optimized wall time is about 0.18 s
  single-thread and 0.20 s with the default pool (baseline 0.29 s / 0.34 s);
  dense benchmarks improve as follows: `DAC2020_bm09` 6.03 s -> 2.43 s
  single and 6.38 s -> 1.80 s default; `Issue027-zMRETestFixture` 9.00 s ->
  3.65 s single and 10.10 s -> 2.15 s default; `PCBench-SMDBreakouts` 9.85 s
  -> 7.08 s single and 7.46 s -> 5.13 s default. Repeated fixed-thread runs
  produce identical SES output. In the 167-fixture baseline run (15 s timeout
  per fixture, single-thread), 55 fixtures exited 0 and 18 left connections
  unrouted. On the optimized build all 55 kept identical exit status, routed
  count and DRC count, and the 18 fixture results matched the prior
  negotiated-congestion outcomes: two rounds fully route all four
  `DAC2020_bm07` variants (29/30 -> 30/30), `SMDBreakouts` (58/64 -> 64/64)
  and `Issue035-ReadPlaceScope` (218/225 -> 225/225, DRC still reports 28
  pre-existing violations), improve `Issue508-SMD-routing-issue-demo` (3/6 ->
  4/6), and leave the other 11 unchanged.
- `reference/freerouting/` is a local, git-ignored checkout used for
  validation. No Freerouting source code or fixtures are committed. A local
  `reference/` survey covered Freerouting upstream PRs (#1325, #1328, #1335,
  #1340, #1343-#1346, #1348, #1352, #1354, #1308, #1294), `ecto/vcad` PR #357
  (PathFinder negotiation), `janekm/gridroute` PR #1/#2 (topological router
  speed, blocker report, remembered soft searches), `ranzbak/ranz-topor` and
  `pcb-rnd`; only the applicable ideas were ported and cited in
  `docs/router.md`.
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
- Negotiation: a fresh obstacle map is built per round. After an incomplete
  round, each failed connection adds `HISTORY_STEP = 10` to cells in a band of
  `class_width/2 + 8 * pitch` around its pin-to-pin Manhattan corridor; A*
  adds the entered cell's history cost to the step cost, and failed
  connections are reordered first (priority classes still first, then failure
  count, direct length and index). The best round by routed count is kept.
  Two consecutive non-improving rounds stop the loop. Default
  `negotiation_rounds = 2` (1 disables) was chosen from A/B runs: fully routed
  boards stop after round 0 and dense boards gain most of the benefit by round
  2. A soft-search-based early stop was tried and rejected: boards such as
  `DAC2020_bm07` and the SMD demo can improve in round 2 through reordering
  and history even when the soft search found no removable foreign copper.
- Correlation with upstream research: negotiation follows the PathFinder
  history-cost loop in
  [ecto/vcad#357](https://github.com/ecto/vcad/pull/357); the deterministic
  step budget and stagnation guard follow Freerouting
  [#1340](https://github.com/freerouting/freerouting/pull/1340),
  [#1352](https://github.com/freerouting/freerouting/pull/1352) and
  [#1335](https://github.com/freerouting/freerouting/pull/1335); priority
  ordering follows Freerouting's `priority_net_classes`. `max_steps` defaults
  to 10,000,000 popped states per search (0 = unlimited); priority net class
  names match case-insensitively. Freerouting's shape-tree allocation and
  layer-skipping PRs (#1325, #1328, #1343, #1344, #1345, #1354) target a
  different search structure and were not ported; the applicable parts are
  covered by the micro-optimizations below.
- Performance: A* decodes each neighbor value once, skips history lookups in
  round 0, uses bounding-box prechecks in `Shape::violates` and binary search
  for target cells; when fanout is disabled the initial grid is planned
  without rasterizing obstacle maps, avoiding a duplicate map build. On
  `Issue026-J2_reference.dsn` this brings user CPU back to slightly below the
  committed baseline (roughly 3-4% lower) despite negotiation support.
- MCP: implements protocol 2025-06-18 only. `initialize` validates
  `protocolVersion`, `capabilities` and `clientInfo`, negotiates down to
  2025-06-18 when another version is requested, and advertises only the
  `tools` capability. JSON-RPC batches are rejected as required by 2025-06-18;
  `resources/list` and `prompts/list` are not implemented and return method
  not found. The HTTP transport is stateless and JSON-only: `/mcp` is primary
  with `/v1/mcp` as an alias, notifications/responses return `202`,
  parse/invalid-request/batch errors return `400` with a JSON-RPC error body,
  and `GET`/`DELETE` on the endpoint return `405` (no SSE/session
  termination). Requests require `Content-Type: application/json`, validate
  `Origin` to loopback hosts, echo only allowed CORS origins (never `*`), and
  validate `MCP-Protocol-Version` when present. Limits are 64 KiB headers,
  32 MiB body, 32 concurrent connections and 30 s socket timeouts. Setting
  `RURUTING_MCP_TOKEN` requires `Authorization: Bearer <token>` on MCP
  endpoint requests using a constant-time comparison; preflight `OPTIONS` and
  the health/agent metadata stay unauthenticated, and binding a non-loopback
  address without a token logs a warning.
- MCP tools: all three tools declare JSON Schema 2020-12 input/output
  schemas, titles, descriptions and conservative annotations (`route`/`drc`
  mark `destructiveHint` because optional output paths can overwrite files).
  A small schema validator enforces `additionalProperties: false`, required
  fields, exactly one of `design`/`design_text`, types, ranges and array item
  types before execution. Invalid arguments and unknown tools are JSON-RPC
  `-32602` protocol errors; design parsing, I/O and routing failures are tool
  results with `isError: true`. Successful results include both pretty JSON
  text content and `structuredContent` validated against the tool output
  schema in tests. The `drc` output schema is shared with the route summary's
  `drc` field.
- MCP research sources: MCP 2025-06-18 lifecycle/transports/tools/security
  specifications and the official Rust SDK `rmcp` README (plus TypeScript SDK
  conventions) informed the stateless JSON-only transport, JSON Schema
  2020-12, structured results, Origin validation and optional bearer auth.
  Adopting `rmcp` was rejected to keep the synchronous lightweight design;
  SDK-heavy features (tasks, elicitation, sampling, resources, prompts) are
  not needed for this CLI.
- Performance: added only two runtime crates, `radix-heap` for the monotone
  A* open set and `rayon` for the work-stealing worker pool and parallel
  per-class map builds (`serde_json` remains). The A* key packs `(f, g)` into
  a 64-bit word (pop order is deterministic insertion order for equal keys);
  state stores generation+g in one `u64` plus parent, and buffers are reused
  per worker. Via links are grouped by via definition, per-search target
  heuristics have a single-box fast path, and neighbor coordinates use direct
  bounds checks instead of i64 conversions. `smallvec`/`arrayvec`,
  `rustc-hash`/`foldhash`/`ahash`, indexed priority queues and
  `mimalloc`/jemalloc were evaluated but not added because per-search small
  allocations and hash lookups are not hot after buffer/map reuse and C
  allocators complicate static musl/cross-platform builds. Obstacle rasterizer
  scans row-wise corridors for path segments (with an equivalence unit test
  against the old bbox scan), the optimizer reuses the winning round's maps
  on its first pass, fanout reuses initial maps on round 0, and `build_mapset`
  parallelizes independent per-class maps only when workers/classes > 1.
  These changes preserve fixture routed/DRC counts while cutting wall time by
  roughly 28-79% on the dense benchmark set; output differs from pre-optimization
  SES in some boards because equal-key pop ordering now uses insertion order
  instead of state index, but remains deterministic for a fixed thread count.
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
- Dense boards may still need a finer `--router.grid_pitch_um` or more
  negotiation rounds; negotiation is coarse per-cell history, not a full
  PathFinder resource negotiation.
- Large searches can stop early at the default per-search `max_steps`
  (10,000,000); pass `0` to remove the limit.
- Pins placed on the outline can produce edge-clearance DRC reports; decide
  whether to model Freerouting's pin-near-edge exception.
- MCP is stateless JSON-only: no SSE streams, sessions/resumability,
  server-initiated requests, OAuth/OIDC or built-in TLS; use a TLS reverse
  proxy and set `RURUTING_MCP_TOKEN` for remote access. Only protocol
  2025-06-18 is implemented; `resources`/`prompts`, tasks, elicitation and the
  2026-07-28 server/discover era are not.
- Further routing performance work could use a cell-major search array layout
  for many-layer boards, reduce Searcher parent storage to u32 (guarded for
  state counts), avoid optimizer map rebuilds across passes, or parallelize
  optimizer/soft-retry trials; the current bottlenecks are single-thread soft
  retries on dense boards and serial optimizer passes.

## Validation commands

```bash
just check
cargo run -- -de tests/fixtures/two_pin.dsn -do /tmp/two_pin.ses -drc /tmp/two_pin.drc.json
cargo run -- -de tests/fixtures/kicad_board.json -do /tmp/kicad.ses
cargo run -- -de tests/fixtures/two_pin.dsn+tests/fixtures/two_pin.rules+tests/fixtures/two_pin.kicad_dru+tests/fixtures/two_pin.kicad_pro+tests/fixtures/two_pin.kicad_pcb -do /tmp/combo.ses
cargo run -- mcp                                   # stdio JSON-RPC
cargo run -- mcp --http 127.0.0.1:8765              # stateless HTTP JSON-RPC (set RURUTING_MCP_TOKEN to require auth)
cargo run -- -de reference/freerouting/fixtures/Issue026-J2_reference.dsn \
  -do /tmp/issue026.ses -drc /tmp/issue026.drc.json
```
