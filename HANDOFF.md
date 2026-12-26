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

## Current state (2026-12-26)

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
- Algorithmic routing pass: every non-plane A* search first runs a bounded
  reverse reachability BFS from its targets (2048-cell budget, mirroring
  forward orthogonal/diagonal/via rules); negotiation rounds end on a pass with
  pending connections that neither ripped copper nor deferred a parallel
  conflict candidate, and deterministic route-state cycle detection ends a
  round when the routed trace/via geometry plus sorted pending set repeats.
  Negotiation defaults to four rounds. A speculative batch conflict is
  re-searched sequentially on the settled maps before soft rip-up; if a
  multithreaded grid still leaves connections unrouted, the same grid is
  retried single-threaded and the better routed count is kept. With adaptive
  default pitch, two finer levels (half and quarter, snapped down to whole
  micrometres, duplicate effective pitches skipped, four-million-cell cap per
  layer) are tried and the level with more routed connections wins. All
  attempts' nodes/passes/GPU maps are summed; `grid_refinements` counts the
  improving retries (CLI `refinement:` line, MCP field).
- Optional style and placement groundwork: with
  `--router.octilinear_style.enabled=true` (MCP `octilinear_style_enabled`),
  after the optimizer each final trace is greedily rewritten into clear
  one- or two-segment octilinear joins (axis/45-degree plus L candidates,
  lowest octilinear step cost, clearance-checked on the reused winning or
  optimizer maps); every accepted rewrite adds its new copper to all class
  maps beside the old copper, and CLI/MCP report `style_traces`. It is off by
  default because it can lengthen traces or add bends. DSN
  `(lock_type position)` is parsed into `Place.fixed` and preserved by SES
  output; no component movement is performed yet.
- KiCad/EasyEDA Pro DSN compatibility: pin-local `(rotate ...)` scopes before
  pin names, quoted component references followed directly by `-pin` suffixes
  (including names with spaces), and image keepouts (mounting holes/connector
  shields) are parsed; supplemental `.kicad_pcb` files map canonical
  `F.Cu`/`B.Cu`/`InN.Cu` names onto DSN layer aliases and turn top-level
  copper `gr_text` into conservative rectangular keepouts; `.kicad_pro`
  `min_copper_edge_clearance: 0` is honored as an explicit zero override.
- Optional GPU rasterization: the `gpu` Cargo feature adds `wgpu` 31.0.1 +
  `pollster` 1.0.3 and `src/gpu.rs`/`src/gpu.wgsl`. With
  `--router.gpu.enabled=true` (MCP `gpu_enabled`), hardware Vulkan/DX12 adapters
  supporting `SHADER_INT64` rasterize per-class obstacle maps from CPU-encoded
  tiles using exact signed 64-bit WGSL predicates, 128-bit product comparison
  for point-to-segment tests and atomic phase merging that matches the CPU map
  values byte for byte; planes are still applied on the CPU after download.
  Adapter selection ignores CPU devices and prefers discrete GPUs and Vulkan
  among equally ranked devices; `--router.gpu.enabled` works without the
  feature as an accepted CPU fallback. Cold/warm element-class thresholds scaled by
  `sqrt(min(classes, CPU workers))` keep small boards and default high-core
  runs on CPU. CLI prints `gpu: N obstacle map(s) rasterized` and MCP exposes
  `gpu_maps`; features and limitations are documented in `docs/router*.md`.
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
  routing, DRC, negotiated flags, GPU-option fallback, MCP stdio/HTTP and
  combined supplemental inputs. Default `cargo test` has 48 lib + 10 CLI tests
  (including reverse reachability pruning, no-ripup early stop, state hash,
  refinement gating, octilinear style cleanup, lock round-tripping, rotated
  and quoted DSN pin parsing, image keepouts, copper-text keepouts and
  project edge overrides). `cargo test --features gpu` adds three GPU tests:
  coordinate-range boundary, threshold calibration and a synthetic
  multi-layer/multi-class CPU-vs-GPU map equivalence check (51 lib + 10 CLI;
  skipped cleanly when no suitable adapter exists; passed on the RTX 2060
  validation host).
- Real-fixture validation after the earlier performance pass:
  `Issue026-J2_reference.dsn` (2 layers, 24 nets, 65 pads, 33 connections)
  routes 33/33 with 0 DRC violations in about 0.18 s single-thread and 0.20 s
  with the default pool (baseline 0.29 s / 0.34 s); dense benchmarks were: `DAC2020_bm09` 6.03 s -> 2.43 s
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
- GPU validation (RTX 2060, driver 620.70.06, Vulkan 1.4.357, `gpu` feature):
  with `--router.max_threads=1`, `Issue027-zMRETestFixture.dsn` dropped from
  about 3.4-3.6 s CPU to 2.4-2.6 s GPU (`gpu: 10 obstacle map(s)`), SES
  byte-identical; GPU map build was ~0.30 s warm vs ~1.55 s CPU single-thread,
  plus 0.18-0.31 s one-time wgpu device/pipeline init. Cold/warm thresholds
  kept bm09, PCBench and the default 20-thread Issue027 run on CPU with
  unchanged output/timing. A temporary forced-GPU test build matched CPU SES
  and DRC JSON byte for byte on Issue026, bm09, Issue027, PCBench quad,
  bm07, Issue035, Issue558, SMD demo and the KiCad JSON fixture (every run
  reported GPU maps); source thresholds were then restored. `cargo check
  --features gpu --target x86_64-pc-windows-msvc --lib` and
  `--target x86_64-unknown-linux-musl --lib` both passed; runtime remains
  Linux-Vulkan-only validated. The container needed `libvulkan1`,
  `vulkan-tools`, `libegl1` and `libxext6` (disposable apt layer) for the
  NVIDIA Vulkan ICD to enumerate in `vulkaninfo`.
- Algorithm validation (commit `8bcf306` baseline, single thread, 20 s timeout):
  full local 233-fixture corpus had zero exit/routed/DRC differences on every
  baseline-completed fixture; 33 baseline-timeout fixtures completed within
  20 s (timeouts 57 -> 24) and total wall time on the 176 fixtures completed
  by both fell about 21.5%. On the 100 fixtures still unrouted or timed out
  after the pruning/cycle pass, the final refinement/conflict-guard build had
  zero regressions, completed 28 baseline timeouts, and improved all four
  `DAC2020_bm06` variants 52/57 -> 57/57. A 20-fixture default-20-thread
  comparison also had zero regressions: `PCBench quad` 64/64 5.8 s -> 2.2 s,
  `Issue035` 219/225 19.0 s -> 9.7 s, `Issue508 bm06` 52/57 6.7 s -> 57/57
  0.9 s, `Issue558-dev-board` 53/59 6.9 s -> 59/59 6.9 s, `Issue027` 188/188
  about 2.1 s -> 2.2 s. Single-thread spot improvements: `PCBench quad`
  7.0 s -> 2.0 s, `Issue508 bm07` 1.4 s -> 0.6 s, `Issue508 bm06` 6.1 s ->
  0.8 s (57/57), `Issue558` 6.4 s -> 2.0 s (53/59), `Issue035` 7.3 s -> 7.1 s,
  `Issue034` 18.9 s -> 18.8 s (113/113, unchanged routed count).
- Octilinear style validation (233-fixture local corpus, single thread, 20 s
  timeout, opt-in flag on): zero DRC increases and zero routed/exit
  regressions; `Issue433-my-board` DRC 1 -> 0; two fixtures that sat at the
  20 s limit completed within noise. Representative wall times stayed within
  measurement noise since the pass reuses existing maps. An earlier prototype
  that rewrote traces without updating the map produced trace-trace clearance
  violations on Issue155/157/297; adding each accepted trace to all class maps
  fixed them (old plus new copper is conservative).
- PCBWorld-Bench local validation (2026-12-26): generated the official D2
  synthetic `synth_2L_v2` test split (128 boards, seed 9999), and preprocessed
  the official D3-A/D3-B PCBench splits with stock KiCad 9.0.2. Three D3-A
  boards had duplicate `Edge.Cuts` segments and were repaired with
  `bench/pcbworld/dedupe_outline.py`, yielding all 99 D3-A boards and 10 D3-B
  boards. Routing each board from its DSN with matching unrouted `.kicad_pcb`
  and `.kicad_pro` supplements under default settings now gives: D2 128/128
  Clean Pass, 0 DRC, Routability 1.00, paper-reward Pot. 17.25, mean 1.09 s,
  325.0 mm, 3.70 vias; D3-A 99/99 Clean Pass, 0 DRC, Routability 1.00, Pot.
  23.73, mean 0.52 s, 116.5 mm, 3.05 vias; D3-B 10/10 Clean Pass, 0 DRC,
  Routability 1.00, Pot. 66.05, mean 2.72 s, 418.2 mm, 17.6 vias. Potential
  uses the paper-era `drc_dense_promoted` rule through the independent
  equivalent scorer in `bench/pcbworld/score.py` (stock KiCad DRC, no Engine
  build). The full published Table 3 peer values and local rows are in
  `README.md`; the harness and reproduction commands are in
  `bench/pcbworld/README.md`. `just verify` also runs
  `cargo test --locked --features gpu`.
- `reference/freerouting/` is a local, git-ignored checkout used for
  validation. No Freerouting source code or fixtures are committed. A local
  `reference/` survey covered Freerouting upstream PRs (#1325, #1328, #1335,
  #1340, #1343-#1346, #1348, #1352, #1354, #1308, #1294), `ecto/vcad` PR #357
  (PathFinder negotiation), `janekm/gridroute` PR #1/#2 (topological router
  speed, blocker report, remembered soft searches), `ranzbak/ranz-topor` and
  `pcb-rnd`; only the applicable ideas were ported and cited in
  `docs/router.md`.
- GitHub remote: `origin` is `https://github.com/NIyueeE/rurouting`; releases
  are tag-driven via `just tag` / `v*` push (current release: `v0.1.0`).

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
  `negotiation_rounds = 4` (1 disables) was raised from the earlier A/B-chosen
  2 after the D3-B `kicad-workshop_fancyboard` GND pair only closed on the
  third round; fully routed boards still stop after round 0. A
  soft-search-based early stop was tried and rejected: boards such as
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
- Performance: added only two default runtime crates, `radix-heap` for the
  monotone A* open set and `rayon` for the work-stealing worker pool and
  parallel per-class map builds (`serde_json` remains); optional `wgpu` and
  `pollster` are behind the `gpu` feature only. The A* key packs `(f, g)` into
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
- Algorithmic routing choices: reverse reachability mirrors the exact forward
  rules with a deterministic 2048-cell budget and falls back to A* when the
  budget is exceeded or plane targets exist. A count-only stagnation cutoff
  was rejected after it lost one route on `Issue034-Green14SegLED.dsn`; exact
  route-state hashing catches true oscillation instead. Early round stop is
  allowed only when a pass has pending work, removed no copper by rip-up and
  deferred no speculative batch conflict, because a conflict-deferred candidate
  can find a different route against the updated map (parallel runs regressed
  before this guard). Adaptive refinement is limited to the default pitch,
  runs two finer levels (half and quarter, snapped to whole micrometres) and
  accepts a level only with more routed connections; explicit
  `--router.grid_pitch_um` disables it. `grid_refinements` counts improving
  retries and the stats sum all attempted nodes/passes/GPU maps.
- GPU acceleration is an optional `gpu` Cargo feature (not in default builds
  or the release command). `wgpu` + WGSL was chosen over CUDA-only `cudarc`
  and CubeCL for Windows/Linux portability without a CUDA toolkit; exact
  integer semantics use native `i64` plus a WGSL 128-bit multiply helper, with
  no floating-point geometry. The GPU only builds base obstacle maps; A*,
  rip-up, optimizer and DRC remain CPU, keeping deterministic results and the
  CPU fallback authoritative. Cold-start and CPU-worker-scaled thresholds
  prevent GPU init from regressing small boards or high-core default runs.
  `libvulkan1` + NVIDIA ICD are required on Linux; slim containers also need
  GLVND `libegl1` for ICD loading. DX12 selection is limited to adapters that
  expose `SHADER_INT64` (no `static-dxc` feature was added).
- Style cleanup is opt-in: enforcing 45-degree geometry where possible
  reduces non-standard angles but increases trace length by roughly 1-3% and
  can add bends when an extra corner is required, so the default keeps the
  shorter arbitrary-angle simplification. Accepted rewrites must be added to
  the obstacle maps immediately because later rewrites are clearance-checked
  against them; the pass reuses the optimizer/winning map and never reroutes.
  Placement movement is deliberately left as metadata groundwork: `route_board`
  takes an immutable `Board` and returns only traces/vias, so moving unlocked
  components requires carrying translated pads and placements through routing,
  DRC, SES and MCP output. The intended negative-feedback pass is deterministic
  coordinate descent: after a route attempt, rank failed/long/high-via
  connections, try small grid-aligned translations of their unlocked endpoint
  components, reject pad-overlap/outline/keepout conflicts before routing,
  reroute, and accept only if routed count improves, DRC does not worsen and
  route length + via cost + displacement penalty decreases; lock
  `(lock_type position)` and any component with existing copper attached.
  Start opt-in with a bounded trial count/displacement radius for determinism.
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
  state counts), bound/prioritize optimizer candidates or parallelize
  optimizer trials; after this pass, large-board time is dominated by the
  optimizer (Issue027/Issue035) and remaining dense failed searches.
- Routing style beyond the optional octilinear cleanup:
  bend/via/length-aware scoring in the optimizer and A* tie-breaking,
  perpendicular pad exits, preferred layer directions, parallel bus spacing
  and necked-width/fanout pad escapes are open. The current style pass only
  changes final trace geometry when a clear 1/2-segment 45-degree join exists;
  it leaves blocked arbitrary-angle segments untouched and does not optimize
  via placement.
- Placement micro-adjustment (negative feedback): only locked metadata is
  implemented so far. A future opt-in pass needs a mutable board result,
  legalization (pad clearances, outline, keepouts, fixed/locked components and
  existing copper), deterministic small-offset candidate trials driven by
  unrouted/long/high-via connections, and acceptance only on objective
  improvement; see the decision note above for the intended objective.
- Reverse reachability pruning has a 2048-cell budget and no cross-connection
  cache; larger disconnected components fall back to A*. Negotiation is still
  a grid-cell history heuristic rather than full PathFinder occupancy.
  Adaptive refinement runs two finer levels and cannot enter pads that are
  physically inaccessible at the current width/clearance (SMD demo 4/6 and
  CONGFLOCK 5/10 at default settings; Issue558 reaches 94/94 after two levels
  but takes about a minute single-threaded). Necked-width routing/fanout for
  fine-pitch pads remains open.
- GPU work is limited to base obstacle-map rasterization. A*, soft/rip-up
  searches, optimizer and DRC remain CPU. Cold init hurts one-shot small
  boards and default high-core runs, so thresholds skip GPU there; the warm
  path benefits long-lived MCP processes and single-thread/huge-map runs.
  Possible follow-ups: batch targets/classes per submit, move existing-copper
  marks back to CPU to shorten finalize passes, consider optional CUDA via
  CubeCL/cudarc for NVIDIA-only hosts, enable `static-dxc` or test Windows
  DX12, and verify Windows compilation/runtime on real hardware (only Linux
  Vulkan RTX 2060 was validated in this session).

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

# optional GPU feature: Linux needs libvulkan1 + NVIDIA Vulkan ICD/loader
# (slim containers also libegl1); no CUDA toolkit required
cargo test --features gpu
cargo build --release --features gpu
cargo run --release --features gpu -- -de reference/freerouting/fixtures/Issue027-zMRETestFixture.dsn \
  -do /tmp/issue027-gpu.ses --router.max_threads=1 --router.gpu.enabled=true
```
