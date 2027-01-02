# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Failed-set oscillation detection and opt-in alternate window repair (M5;
  oscillation detection default on, alternates default off). The negotiation
  round loop now tracks each round's sorted failed-connection set and stops
  early when non-improving rounds repeat the same set or alternate between two
  sets for `--router.autorouter.oscillation_round_limit` matches (default 2;
  0 disables). The stop is reported as `routing.negotiation_stopped:
  "oscillation"` with a structured `routing.oscillation` object (`pattern`
  `repeated`/`alternating`, `round`, `matches`, `failed_connections`,
  `rounds_without_improvement`) and a `negotiation_oscillated` diagnostic.
  Existing stop reasons, `routing.rounds` and stagnation precedence are
  unchanged, so default `stagnation_round_limit=2` runs keep the existing
  `"stagnation"` stop and results; `oscillation_detection` is echoed in
  requested/effective options. On spin configurations
  (`stagnation_round_limit=0`, ten negotiation rounds) the SMD demo drops from
  ten rounds/39 passes/18.5M A* nodes to three rounds/11 passes/5.1M nodes and
  CONGFLOCK from ten rounds/40 passes/282k nodes to three rounds/12 passes/91k
  nodes with identical routed connections and DRC. The baseline local window
  repair now ends a window round early when the promoted order repeats an order
  already tried, removing repeated identical deterministic searches: the SMD
  demo drops from 7.23M to 5.12M A* nodes (4/6, 0 DRC unchanged) and CONGFLOCK
  from 182k to 91k nodes (5/10 and the same 9 fixed-input DRC findings) with
  identical committed copper. `--router.autorouter.window_repair_alternates`
  (default false, opt-in) adds deterministic alternate window configurations
  after the baseline window and dense-bus repairs leave connections open:
  wider 4 mm/12-route and narrower 1 mm/6-route windows, foreign-first,
  reverse-length and corridor-rank orderings, and bounded exact order
  enumeration of at most 12 orderings for windows of at most four connections,
  under a shared 20-trial budget divided fairly across configurations and the
  existing all-or-nothing commit gate. Alternate variants recovered no extra
  connections on the SMD demo, CONGFLOCK, Issue558 or bm06 while adding A*
  nodes, so they stay out of default; `routing` now also reports
  `window_repair_recovered`, `window_repair_alternate_recovered`,
  `window_repair_variants` and `dense_bus_recovered`, and the CLI prints the
  same counters. Fixture and spin evidence is in `docs/benchmarks.md` and
  `docs/performance-notes.md`; a pre-merge D3-B run was 10/10 field-identical,
  and the full 247/D* validation completed clean in the Phase 3 integrated validation recorded in `docs/benchmarks.md`.

- Portfolio auto-gating and default-on racing. `--router.portfolio.enabled`
  accepts `true|false|auto` and defaults to true with the auto policy
  (`--router.portfolio.auto`, default true): the baseline always runs first and
  the G-Cell variant runs only when structural baseline evidence (connections,
  pads, fine-grid area, passes, dense-bus crossing links) says the board is
  hard and safe, so A* node counts reduced by GPU search pruning do not change
  the decision. The structural part calls the shared `gcell_auto_gate`
  predicate; auto skips wide crossing dense-bus boards, easy/small boards
  (unless baseline needed at least 15 passes, which lifts only the candidate's
  `min_connections`/`min_grid_cells` small-board thresholds while keeping the
  wide-bus and coarse-plan cost gates), over-worked medium boards,
  high-pin-count boards (at
  least 250 pads), boards with more than 100 connections and excessive-pass
  large boards. `routing.portfolio` adds `variants_skipped`, `auto_mode` and
  `auto_skip_reason`; options echo `portfolio_auto` and `portfolio_policy`
  (`off`/`auto`/`always`); CLI stats print skips and the auto reason. Full-base
  evidence: always mode changed D2 weighted-cost winners but raised KiCad
  wirelength 1.1% and time 56%, while auto leaves D2 on baseline; auto keeps
  G-Cell wins on hard boards (`0083`, `0048`, `0050`, `0051`, `0003`, `0005`,
  `0010`, `0400`, `0423`, `0473`) and skips the costly regressions (`0004`,
  `0008`, `0520`, `0546`, `0571`, `0599`, `0626`, `0496`).
- Geometry-based BGA escape/fanout. New `src/bga.rs` detects BGA-like
  single-layer SMD pad arrays purely from pad geometry (regular row/column
  lattice with interior pads, uniform pitch, >=16 pads; component, image and
  net names are never inspected), and the router escapes detected arrays with
  outer-ring-first, radially outward stub+vias accepted only through the
  existing exact via/clearance/DFM maps. New options
  `--router.bga_escape <auto|on|off>` (opt-in, default `off`) and
  `--router.bga_escape_min_pads <n>` (default 16), MCP equivalents
  `bga_escape`/`bga_escape_min_pads`, and additive `routing.bga_escape`
  statistics (`mode`, `arrays`, `components`, `candidates`, `vias`,
  `skipped`; null when the stage did not run). Generic `fanout` skips pads
  already handled by BGA escape. The stage is a local per-pad escape/fanout
  planner, not a joint layer/lane BGA router; boards without detected arrays
  keep identical routing, SES and DRC output. Bounded fixture evidence
  (max_passes 6, negotiation_rounds 2, no refinement, CPU): false-positive
  garland 38/38 clean with `off` (32.7M nodes, 8.5 s, 502.24 mm, 27 vias)
  versus 37/38 with `auto` (133.3M nodes, 36.6 s, 539.93 mm, 59 vias; generic
  fanout on 32/38); partial-escape garland 5/24 with `off` (325.6M nodes,
  79.12 mm, 2 vias) versus 3/24 with `auto` (388.9M nodes, 52.34 mm, 4 vias;
  generic fanout on identical to off); PocketBone-BGA400 unchanged at 193/195
  (228.8M nodes, 1463.83 mm, 205 vias; `auto` detected one array and placed 0
  vias). On HARD with a 120 s time budget, baseline off routes 287/356
  (300.7M nodes, 130.9 s, 7234.38 mm, 416 vias, 0 DRC), generic fanout on
  278/356, and `bga_escape auto` 293/356 (342.6M nodes, 126.6 s, 7829.66 mm,
  747 vias, 0 DRC). Since the stage regresses the garland fixtures it remains
  opt-in (default `off`).
- Explicit differential-pair metadata, soft partner coupling and length
  equalization. New `src/diff_pair.rs` parses `rurouting-diff-pairs/1`
  documents (`{schema, pairs:[{name?, a, b, gap?, width?, target_skew?}]}` in
  micrometres) supplied through `--diff_pairs <json|file>`/`--diff_pairs_file`,
  MCP `diff_pairs`/`diff_pairs_file` or job-file fields; pair membership is
  never inferred from net names. Validation keeps pair width within the board
  default and class widths and rejects a declared gap above the pairwise class
  clearance. With metadata, `--router.diff_pair_routing <auto|on|off>` applies
  the pair width, routes the leader before the follower and adds a soft
  distance-band coupling guide derived from the leader's routed copper;
  `--router.diff_pair_meander <auto|on|off>` equalizes the shorter net with
  45-degree meanders validated by the exact clearance engine and board-edge
  rule. Additive `routing.diff_pairs` reports per-pair lengths, skew
  before/after, target, exact minimum gap and `gap_ok`, coupling ratio and
  meander status (null without metadata); new fixtures/tests cover the
  synthetic pair and explicit TXN/TXP metadata. On
  `tests/fixtures/diff_pair.dsn` (gap 200, width 150, target skew 50) the
  metadata run routes 3/3 clean with min gap 300 um (ok), coupling 76.4%,
  skew 1002.4 -> 8.3 um and an 8-bump meander (+994.1 um), while routing off
  gives 0% coupling and 2400 um min gap, meander off keeps skew 1002.4 um, and
  both off matches the no-metadata copper (30.164 mm). On
  `Priority-net-classes-adc-pair-4layer.dsn` with explicit TXN/TXP metadata
  (gap 200, width 200, target skew 200) the pre-merge branch run routed 47/47
  clean in 4.08 s with pair lengths 48.56/48.76 mm, skew 2185.8 -> 197.6 um
  (target ok), min gap 295.0 um (ok), coupling 22.8% and an 8-bump meander;
  without metadata it also routes 47/47 clean (408.73 mm, 52 vias). Under the
  merged Phase 3 defaults the same metadata run still routes 47/47 clean and
  meets the skew target via meander (2394.5 -> 74.9 um) but keeps the lanes
  apart (min gap 2349.5 um, coupling 0.0%), because the follower guide is soft
  and portfolio auto changes the winner route; coupled dual-net negotiation is
  not implemented and residual skew or low coupling is reported honestly.
- Plane `window` cutout scopes in Specctra DSN `plane` definitions are now
  skipped with a `plane_window_skipped` warning instead of failing the whole
  design; planes remain solid polygons (no cutout modeling).

- Opt-in copper-cell mid-trace attach for multi-pin nets (default off). The
  main-round A* source set for an MST-decomposed multi-pin connection may now
  also contain passable grid cells strictly inside routed same-net trace copper
  (trace width) and inside via padstack shapes (per layer, relative to the via
  center) of the connection's connected component; the lowest route index owns
  a shared cell and the anchor stays an endpoint pin of the owning route that is
  already in the component. Each attached route records the anchor pin and a
  `copper_dep` (owner index + join cell), and component edges follow the real
  anchor. Dependency tracking keeps attached branches connected: rip-up expands
  to transitive copper dependents and refuses when that closure hits a
  protected route, last-mile window repair includes dependents in its window
  and drops roots whose closure hits protected routes, the optimizer skips any
  route with a copper-attached dependent (re-checked at acceptance),
  `octilinear_style` cleanup skips parent routes, the neckdown recovery runs
  with copper attach disabled, and boards with any dense-bus link (`bus_group`
  or `bus_crossing`) keep pad-only attach so lane planning and dense-bus
  windows stay untouched. A final output gate drops a branch whose owner copper
  no longer covers its join cell. New option `--router.attach.copper` (MCP
  `copper_attach`, `RouteConfig.copper_attach`), echoed in requested and
  effective options (`effective_options.copper_attach` is false when
  `octilinear_style_enabled` is true). Default false; off runs are unchanged.
  First evaluation: on D3-B (10 boards) it keeps 10/10 Clean Pass with zero
  DRC/unconnected regressions and lowers mean wirelength 425.832 -> 424.959 mm
  (-0.20%) but raises mean vias 15.5 -> 16.1 and A* nodes 1.0% (76.74M vs
  75.98M), with per-board wirelength from -7.24 to +13.53 mm. On failure
  fixtures it is neutral on the SMD demo, costs four extra passes and 40% more
  nodes on CONGFLOCK at the same routed count/DRC, and adds one pass and 3.1%
  nodes on Issue558 at the same 94/94 and zero DRC; the flag-off candidate is
  identical to main on all three. The full base-247 and D* validation is still
  pending, so the feature stays opt-in and default off.
- Opt-in coarse G-Cell corridor guidance (experimental, default off). A new
  `src/gcell.rs` planner builds an adaptive 0.5/1.0 mm coarse grid from the
  board bbox, estimates conservative per-layer capacity from the initial fine
  obstacle maps (area floor with at least one reference lane per passable cell
  and terminal exemption for passable pin states and plane targets), maps
  connections to coarse terminal states and runs deterministic PathFinder-style
  present/history negotiation (up to 4 sweeps, fixed order, expansion caps) to
  emit one soft corridor plus dilation ring per connection. The detailed A*
  charges a finite per-coarse-cell-entry penalty outside the corridor (half in
  the near ring) on horizontal and via relaxations; passability, angle rules,
  via slots, DFM and DRC are unchanged, lane/via guides win, and soft/rip-up,
  window/dense-bus repairs, the optimizer, neckdown and placement quick probes
  are unguided (repair guidance is opt-in). New options:
  `--router.gcell.enabled|pitch_um|target_cells|max_cells|max_iterations|
  present_weight|history_weight|via_cost|bend_cost|corridor_dilation|
  off_penalty_factor|capacity_scale_permille|max_expansions|
  max_expansions_per_connection|repair_guidance|min_corridor_cells|
  layer_agnostic|guide_bus_links|max_guided_rounds` (MCP `gcell_*`), echoed in
  requested/effective options; `routing.gcell` reports grid, capacity,
  mapped/corridor/skipped counts, iterations, overflow, convergence, budget
  state and emitted penalties. Default off: with `gcell_enabled=false` the
  planner is not called and SES/DRC/nodes/passes/existing stats are identical
  to a build without G-Cell (only additive `routing.gcell: null` and `gcell_*`
  echo fields are new). On the merged main tree with the default corridor
  factor 0.5, `0473` keeps 92/92 in 1 pass with 14.48M vs 15.40M A* nodes and
  weighted cost 13.44M vs 15.02M (-10.5%; wirelength 1151.79 vs 1271.12 mm,
  vias 90 vs 100) and `0083` keeps 17/17 and 11 passes with 74.33M vs 84.54M
  nodes and 5.258M vs 6.164M weighted cost (-14.7%); `0599` is cost-neutral
  (17.73M vs 17.97M) but needs 6 passes/92.3M nodes vs 2/44.8M, `0626` is
  +1.7% cost and 33.4M vs 32.5M nodes, and `0099` regresses (+29% cost, 0.67M
  vs 0.26M nodes). D3-B harness A/B: 10/10 Clean Pass with zero regressions,
  mean wirelength 428.66 vs 425.83 mm (+0.7%), vias 16.9 vs 15.5. The run
  exposed an optimizer defect on `0003_sensorboard_DiffIR`: a multi-pin attach
  candidate that reduced to a single fine cell was accepted at zero cost,
  replacing a routed connection's copper with an empty path; optimizer passes
  now reject single-cell candidates. Because an enabled variant is not
  guaranteed non-regressing, gating is validation-only and the feature stays off
  by default as a portfolio/opt-in variant; details in `docs/router.md`,
  `docs/usage.md`, `docs/benchmarks.md` and `docs/performance-notes.md`.

- G-Cell structural/cost gates and default decision. With `gcell_enabled=true`,
  planning now skips wide crossing dense-bus boards (`gcell_gate_wide_bus`,
  >= 8 crossing links: `0496`, `0033`), small/easy boards
  (`gcell_min_connections` 24 and `gcell_min_grid_cells` 3,000,000: all D2,
  97/99 D3-A including `0099`) and drops guides when coarse negotiation exceeds
  `gcell_max_plan_iterations` 2, does not converge or exhausts its budget
  (`0599`, `0626`); skipped boards stay baseline-identical and report
  `routing.gcell.skipped_reason`. Full base-247 gated A/B: 247/247 Clean Pass,
  0 DRC/unconnected, mean WL 289.522 -> 288.975 mm (-0.19%), vias 6.826 ->
  6.943 (+1.72%), nodes 7.72M -> 7.86M (+1.76%), wall +4.1% under host load
  (`0083` -19.5% WL, `0400` -12.3%, `0473` -3.8%; `0520`, `0448`, `0546`,
  `0571` and D3-B `0004`/`0006`/`0009` still regress). G-Cell therefore stays
  off by default as an opt-in portfolio variant for the auto policy.
  `Issue508-SMD-routing-issue-demo` keeps guides and improves to 9 vs 11 passes
  and 5.42M vs 7.23M nodes at the same 4/6 routed; `CONGFLOCK` and
  `Issue558-dev-board` skip and stay identical.

- Opt-in independent DSN-to-SES exact verification. `src/ses.rs` now reads the
  SES grammar it writes (session/base_design, placement with locks and
  rotation, placement/routes resolutions, `library_out` padstacks,
  `network_out` wires/vias, quoted names and `(type protect)` markers) and
  converts SES units to board units through the declared resolution.
  `src/verify.rs` reloads the original design from its source, reconstructs
  the placement-adjusted board from the SES placement, matches SES wires/vias
  one-to-one against the reloaded board's existing copper (exact including
  protect first, then geometry-only for protect drift) so fixed copper is not
  double-counted even when unprotected, runs
  `drc::check_board_with_options` with the route's resolved DFM, edge,
  fixed-copper, ignored-class and routing-intent options, and compares
  placement, routed copper, padstacks, violation multisets, category counts,
  `items_checked` and `fixed_input_dfm_findings` with the in-memory route.
  CLI: `--verify_ses true` on `route` re-reads the emitted SES (or the
  in-memory serialization without `-do`); `--ses <file>` verifies an existing
  SES against `-de` without routing; `--ses_report <file>` writes the
  `rurouting-ses-verification/1` JSON report, and `-drc` embeds
  `ses_verification`. MCP: `route` accepts `verify_ses` and
  `ses_verification_output`; `drc` accepts `ses` or `ses_text`. Verification
  failures (structural mismatch, protect/resolution/placement/library drift,
  or DRC disagreement) fail the command and MCP `success`; route-time
  verification exits nonzero on blocking SES DRC, and standalone `--ses`
  reports structural and exact DRC checks only (`drc.agreement` and
  `drc.in_memory` are null). Default routing, SES bytes, DRC JSON and MCP
  result shape are unchanged when the option is off. The exact geometry engine
  is the shared `src/drc.rs` implementation; independence is from routing
  state and the SES round-trip. Tests cover reader round-trips (quoted names,
  protect markers, padstacks, foreign resolutions), fixed/new classification on
  `fixed_copper_map.dsn`, width/coordinate/net/layer/protect/drop/placement
  mutations, rotation and lock reconstruction, ignored-class/routing-intent
  categories with fixed copper, and MCP/CLI schema and default-off checks.
- Opt-in present-congestion negotiation. `--router.autorouter.present_congestion`
  (default false) maintains an optional per-layer, per-cell routed-copper load
  on the obstacle maps and charges a non-negative present-congestion price
  (`present_congestion_weight`, default 8, load capped at 16) on foreign-cell
  step and via costs in soft/rip-up searches only; hard search keeps
  legal-only routing and is unchanged. Failed connections can optionally
  deposit `present_congestion_history_step` (default 0, disabled; set a
  positive value for experimental overuse feedback) once per
  present-congested foreign corridor cell per round. The feature is
  automatically gated off on boards with a crossing dense-bus group
  (`present_congestion_dense_bus_gate`); gated runs use flag-off maps, costs
  and feedback, match flag-off byte-for-byte and report
  `present_congestion_gated: true`, so `0496` stays 83/83 Clean Pass with
  identical SES, node count and geometry. The load surface is allocated only
  when active (+2 bytes per layer-cell per net class, included in the routing
  memory estimate). Route results echo `present_congestion`,
  `present_congestion_gated` and `present_congestion_history_cells`; CLI and
  MCP expose the three options. Default-off routing is byte/field-identical.
  The feature remains experimental: with the default present-only
  configuration the only base-247 geometry change is `0473` (+0.2 mm
  wirelength), and failure fixtures do not improve.

- Multi-pin A* attach. Main-round searches for spanning-tree connections of
  multi-pin nets now add the pad cells of every pin in the connection's current
  connected component to the A* source set, so a branch can start from the
  nearest already-connected pin pad instead of always returning to its MST
  parent pad. Each route records the pin its copper actually started from, and
  component tracking follows that real endpoint so foreign rip-up and
  optimizer re-routes cannot strand a branch on removed copper. The extension
  is disabled for guided dense-bus links, in last-mile window and dense-bus
  repairs (which stay pin-only), and on boards whose crossing dense bus has at
  least eight crossing links (`0033` and `0496` in the base set; `0033` is
  attach-neutral and `0496` keeps its exact 0.4.0 routing). Base 247 Clean Pass
  is unchanged (D2 128/128, D3-A 99/99, D3-B 10/10, D3-C 10/10) with no new
  unconnected or DRC findings; mean wirelength/vias move from 342.029/3.766 to
  342.157/3.727 (D2), 121.806/2.949 to 121.011/2.687 (D3-A), 430.600/16.5 to
  425.832/15.5 (D3-B) and 1173.994/83.3 to 1147.995/78.8 (D3-C). 53 of 247
  boards change copper; 194 are field-identical. D* placement rows were rerun
  with the same binary; Clean Pass stays 100% on all four D* splits.

- Auto GPU map policy. The default GPU map path now keeps the first
  `gpu_min_builds` (default 8) obstacle-map builds of a route on the CPU and
  attempts the GPU only for later rebuilds whose size is inside
  `gpu_auto_min_elements..gpu_auto_max_elements` (defaults 1M-20M layer-cells,
  capped by `gpu_max_elements`), so single-build boards no longer pay
  per-process `wgpu` initialization and GPU rasterization that made default
  runs slower than CPU maps, while repair-heavy boards that rebuild maps dozens
  of times keep the GPU acceleration. `--router.gpu.enabled` keeps its
  boolean meaning (`false` forces CPU); new `--router.gpu.policy auto|always|off`,
  `--router.gpu.min_builds`, `--router.gpu.auto_min_elements` and
  `--router.gpu.auto_max_elements` options (MCP `gpu_policy`,
  `gpu_min_builds`, `gpu_auto_min_elements`, `gpu_auto_max_elements`) control
  the schedule. `always` restores the unconditional attempt for A/B
  comparison and `off` disables GPU rasterization. `effective_options` adds
  `gpu_policy`, the policy thresholds, `gpu_policy_skips` and
  `gpu_policy_reason`; diagnostics add `gpu_policy_skipped` for builds kept
  on the CPU by the auto policy and keep `gpu_fallback` for failed GPU
  attempts. GPU maps remain byte-identical to CPU maps, so routing output is
  unchanged.

- Opt-in deterministic portfolio racing across router-option variants.
  `--router.portfolio.enabled` (MCP `portfolio_enabled`) runs an ordered,
  deterministic variant list sequentially and returns the champion chosen by
  `(routed descending, repair_recovered ascending, route_cost ascending,
  variant_index ascending)`, never by wall time. The registry ships `baseline`
  (configured options with the opt-in G-Cell corridor planner disabled) and
  `gcell` (G-Cell guidance enabled) and is extensible to PathFinder later.
  `baseline` always runs first and is the fallback the other variants must
  beat; `--router.portfolio.variants` selects and orders the list and
  `--router.portfolio.max_variants` truncates it deterministically to 1-8
  entries (`variants_truncated`). Non-winners run under `for_probe()` with the
  shared deadline, cancellation and stop flags and no callbacks; each variant
  resets and aggregates the thread-local GPU map policy exactly like a
  standalone route; only the champion replays round progress and offers one
  final checkpoint snapshot. Only completed variants are eligible: an
  interrupted race reports the stop status while preserving the best completed
  champion (`champion_completed`), and reaching `max_variants` with all
  variants complete is a normal completed run. `routing.portfolio` reports
  per-variant routed/repair/cost/nodes/passes/GPU maps/elapsed/status,
  winner, truncation, stop reason and summed totals; top-level routing counters
  describe the champion. `requested_options`/`effective_options` echo the
  portfolio fields, `effective_options.portfolio_selected_variants` gives the
  resolved sequence, and `memory_estimate_bytes.portfolio` reserves one
  retained champion result per extra variant without multiplying maps or
  search buffers (sequential racing keeps one map set/search pool live).
  Placement quick probes disable portfolio racing. Default off; flag-off
  output is byte-identical to the single-route path. Validation on 15 boards
  (D2 4, D3-A 3, D3-B 4, hard `0083`/`0473`/`0599`/`0626`) through the
  PCBWorld harness: race clean 15/15, baseline won 8 and G-Cell won 7, flag-off
  and baseline-only SES byte-identical to main on all 15, hard-slice wall
  153.4 s vs 56.6 s. Selection assumes each variant's router-reported
  `routed`/`repair_recovered`/`route_cost` is physically connected and
  DRC-clean and does not rerun connectivity or DRC on the emitted SES; the
  D3-B `0003_sensorboard_DiffIR` failure seen before G-Cell's optimizer
  single-cell guard was fixed by that guard (re-run clean at 191.670 mm, 15
  vias). `0496` was not re-run as a portfolio race; see
  `docs/benchmarks.md` for the tables.
  With GPU hybrid search on (`gpu_search_enabled=true`,
  `gpu_search_min_nodes=0`), flag-off/baseline-only SES stayed byte-identical
  to main and the race produced the same champion/SES as with GPU search off;
  the G-Cell variant's GPU searches fell back on `coarse_guidance` and
  per-variant `gpu_search_*` counters plus `total_gpu_search_*` totals are
  reported in `routing.portfolio`.

- Opt-in GPU hybrid search (Stage 2). `--router.gpu.search_enabled true` (MCP
  `gpu_search_enabled: true`) runs CPU A* up to `gpu_search_min_nodes` (default
  400000) and then uses an exact reverse cost-to-go field on the shared `wgpu`
  device. `--router.gpu.search_mode` (MCP `gpu_search_mode`) selects `prune`
  (default) or `path` (experimental): prune passes the optimal bound
  `C = min dist[source]` and per-state cost-to-go back to the continuing CPU A*,
  which keeps its heap, octile heuristic, parent pointers and tie order and
  prunes pops/relaxations with `g + dist[state] > C`, so the route matches CPU
  A*; an unreachable `C` returns NotFound. Path mode extracts the route in a
  fixed direction/via order (re-validated against CPU rules) whose tie order can
  differ from CPU A*: paired runs lowered wirelength on `0473`/`0083`, kept
  `0626` identical, changed `0599` (3 passes vs 2, wirelength +9%, vias
  107 -> 143, 3 `budget` fallbacks) and left `0496` at 78/83 vs 83/83 (34 vs 38
  passes, pitch 190 vs 140, refinement accepted 1/2 vs 2/2, 73 vs 40 optimizer
  candidates; internal router DRC 92 vs 96, both non-clean on that input, where
  Clean Pass is harness-scored), so path mode is experimental only. The field
  models hard/soft passability, step/via/layer/history/foreign costs, angle and
  corner rules and attach/blocked sources; plane targets, lane/via guides, coarse
  G-Cell guidance, PathFinder present congestion, zero-cost vias and every
  device/limit/budget/validation failure fall back to CPU A* with its state
  intact. `routing.gpu_search` adds `pruned` (prune hand-offs) beside `enabled`,
  `searches`, `fields`, `routes`, `uploads`, `fallbacks`, `ms` and `reasons`;
  `routing.nodes`/`search_steps` count CPU pops only. `requested_options`/
  `effective_options` echo `gpu_search_enabled`, `gpu_search_min_nodes` and
  `gpu_search_mode`; `memory_estimate_bytes` adds `gpu_search` (work buffers,
  map snapshots, history and the per-worker prune field in prune mode); the CLI
  prints a `gpu search:` summary with mode and prune/path counts. Captured hot
  searches (24 per board, 359 total) show prune paths and costs identical 24/24
  on `0599`/`0626`/`0473`/`0496` and projected search-wall savings of
  2.75x/2.14x/1.21x/3.27x at the 400000-node trigger. Full-board prune flag-on
  runs reproduce flag-off SES and DRC JSON byte-for-byte on
  `0626`/`0473`/`0599`/`0083`/`0496`; `0496` stays 83/83 in 38 passes at pitch
  140 (nodes 901.44M -> ~603M, wall 747.9 -> 724-725 s; 40-41
  `budget`/`lane_guide` fallbacks), and `0599` is faster than flag-off
  (16.18 -> 13.75 s). Budget-boundary counters vary slightly across runs with
  identical routing. Explicit off (`gpu_search_policy=off` or
  `gpu_search_enabled=false`) keeps flag-off routing, SES, DRC and existing
  stats unchanged, and no GPU search resources are initialized below the
  threshold. Present-congestion searches (PathFinder) and G-Cell
  coarse-guided searches fall back to CPU through
  `Searcher::present_congestion_active` and `Searcher::coarse.is_some()`
  (`present_congestion` / `coarse_guidance`), with router tests asserting
  fallback reasons and CPU routing identity. See the performance notes for
  measured caveats (single-engine serialization, small-board init overhead,
  budget, upload reuse).

- GPU hybrid search is now enabled by default through a scheduling policy.
  `--router.gpu.search_policy <auto|always|off>` (MCP `gpu_search_policy`,
  default `auto`) runs the exact prune-mode field only on boards with at least
  2,500,000 grid layer-cells (`grid.cells() * layers`) or 40 connections;
  `always` attempts every search above `gpu_search_min_nodes` (400000) and
  `off` disables it. The independent master switch
  `--router.gpu.search_enabled` (MCP `gpu_search_enabled`) now defaults to
  true: `false` forces off, and an explicit `true` without a policy keeps the
  legacy meaning `always`; contradictory explicit pairs are rejected with exit
  code 2 (CLI) or a validation error (MCP). `auto` skips small boards before
  GPU engine initialization and reports `auto_skipped` as a skip reason (not a
  fallback); unavailable cases report `gpu_feature_missing`, `gpu_disabled` or
  `gpu_policy_off`. `routing.gpu_search` adds `policy`, requested/effective
  options echo `gpu_search_policy` and the effective `gpu_search_enabled`, and
  the CLI `gpu search:` line includes `policy=` and stays quiet under `auto`
  when there were no attempts (explicit `always` keeps the old diagnostic
  line). `path` mode remains experimental. On the 247-board base (D2 128,
  D3-A 99, D3-B 10, D3-C 10 including `0496`), paired always-on prune runs at
  400k kept SES byte-identical on 247/247 (`0496` sha256 `ae8eb900...`) with
  total A* nodes 1906.7M -> 1209.1M (-36.6%); the auto gate covers 157 of the
  247 boards (140 with attempts), i.e. 695.9M of the 697.5M saved nodes,
  excluding only six low-value D3-A boards (1.66M nodes, 0.24%). An
  auto-default rerun on this branch was SES-identical 247/247 to both off and
  always-on: base nodes 607.68M vs 1005.26M off (-39.55%), and with `0496`
  1210.22M vs 1906.70M off (-36.5%, +0.09% vs always). Because the gate is
  evaluated per route attempt/grid, coarse refinement/retry grids below the
  threshold are skipped, so `0024` and D3-B `0004` offload only their refined
  grid and report `auto_skipped` in merged reasons alongside enabled attempts
  (SES identical); the six excluded boards make 0 attempts. A clean
  alternating 25-board sample measured CPU seconds 202.69 -> 171.54 (-15.4%)
  and wall 188.26 -> 155.09 s; a D2 threshold sweep kept 400k best
  (43.13 -> 32.74 CPU-s). `0496` prune scored runs stayed Clean Pass with
  identical DRC 0/WL 631.113 mm/90 vias in 757.86 s vs 747.9 s off under
  load. Present-congestion and coarse G-Cell searches still fall back to CPU
  under `auto` (tests assert fallback reasons and routing identity);
  independent gpu-profiler validation agreed (base 246/246 SES/nodes, 0496
  auto row matching the scored prune run).
### Changed

- Phase 3 defaults integrated and validated (PR #85, integration tree
  `6cfd8d9`, binary sha256 `b2f8a6ac...`): GPU hybrid search auto default
  (`prune`, 400k nodes, gate `states>=2.5M || connections>=40`), portfolio
  racing auto default (`portfolio_enabled=true`, `portfolio_auto=true`, shared
  `gcell_auto_gate` with the hard-small-board lift), SES verification auto
  default, repair oscillation detection on / alternate window variants opt-in,
  G-Cell gates and present-congestion gating (opt-in/off; present overuse
  history default 0), copper-cell attach opt-in off, BGA escape opt-in off,
  explicit `rurouting-diff-pairs/1` diff pairs (auto only with metadata), and
  the quoted-string UTF-8 fix. Full validation: all 247 base boards (including `0496`)
  and all four D* splits are Clean Pass with 0 unconnected/0 DRC, and
  `compare_phase3.py` reports no regressions or unexpected changes. Base
  geometry changes exactly on the portfolio-auto winners (D3-A
  `0048`/`0050`/`0051`/`0083`, D3-B `0003`/`0005`/`0010`, D3-C
  `0400`/`0423`/`0473`); D2 and `0496` are unchanged; four D3-A boards
  change only the logo image-name SES line. A* nodes fall from 1005.25M to
  597.66M (-40.5%) on base non-0496, 1906.70M to 1184.63M (-37.9%) with
  `0496`, and 2332.13M to 1166.53M (-50.0%) across D*. Full numbers, D* notes
  and residual limits (diff-pair ADC coupling context dependence, BGA/copper
  opt-in, one non-reproducible `0473` exit-139 teardown flake) are in
  `docs/benchmarks.md`.

- Portfolio racing is now on by default with the auto policy;
  `--router.portfolio.enabled=false` (or MCP `portfolio_enabled: false`)
  restores the previous single-route path and unchanged output. An explicit
  `enabled=true` keeps the default auto policy, and `portfolio_auto=false`
  selects always mode.
- SES verification now defaults to `auto` for routed runs (`--verify_ses
  auto|true|false`, MCP `verify_ses: "auto"|true|false`; `true`/`false` remain
  aliases for `always`/`never`). Every routed run re-reads the serialized SES,
  reloads the design, reruns exact DRC and compares it with the in-memory
  route. A bare CLI `-do` route verifies silently and gates only on verification
  failure, so DRC findings such as the `0496` dense-via DFM findings do not
  change pure-route output or exit status; `-drc`/`--ses_report` report the
  result and gate on verification plus clean DRC; `true`/`always` keeps forcing
  routing and the clean-DRC gate. MCP `route` always returns DRC, so it now
  verifies by default and `success` requires verification to pass;
  `verify_ses: false`/`never` restores the previous result shape.
  `--ses_report` alone routes and verifies under `auto`; `--ses` stays
  standalone and rejects explicit `always`/`never`. DRC reports and MCP
  requested/effective options echo the policy string and
  `effective_options.verify_ses_ran` (MCP `drc` with `ses`/`ses_text` reports
  `"always"`/`true`); route and drc results keep adding `ses_verification` and
  the `ses_*` reason codes. Overhead is the design reload, SES re-parse,
  comparison and one extra exact DRC pass: standalone verification CPU measured
  0-13 ms on D2, D3-A, D3-B, D3-C `0473` and the `0496` fan SES (about 13 ms for
  `0473` and 10 ms for `0496`), and route-time auto-vs-never CPU deltas were
  within scheduler noise (-0.14 s to +12 ms), while pure-route SES bytes, stdout
  and exit status stay unchanged. Tests cover default auto, `false`/`never` disabling,
  string modes, `--ses_report`/`--ses` validation, quiet pure-route exit
  semantics with fixed-input DRC findings, schema publication and MCP echo;
  targeted default validation is recorded in `HANDOFF.md`.

- Reverse-reachability pruning now uses a 100,000-cell budget per search
  (previously 2,048). An unreachable target whose reverse component fits in the
  budget is rejected before A* expands the open component; searches that
  exceed the budget and plane targets keep their previous fallback behaviour,
  so routed copper and Clean Pass are unchanged. On the base splits this cut
  A* node totals by 32% on `0496`, 42% on the nine non-wide-bus D3-C boards,
  22% on D3-A and D3-B, and 2% on D2, with lower wall time on boards dominated
  by failed rescue or optimizer searches.
  `--router.autorouter.reachability_budget_cells` still overrides the budget
  (`0` disables pruning).
- Parallel optimizer candidate search. The post-route optimizer now evaluates
  up to four distinct-net candidates (normal and optional no-via searches) in
  the existing worker pool against a batch-start map snapshot, then accepts
  results sequentially in connection-index order with the existing cost and
  conflict checks, retrying a conflicting candidate sequentially. Output is
  byte-identical on 245 of 247 base boards; the two remaining boards differ by
  at most 0.21% wirelength with the same vias and clean DRC. Optimizer stage
  time falls 1.3-1.9x and total split wall time 1.08-1.33x on D2/D3-A/D3-B/D3-C;
  `0496` is unchanged.

### Fixed

- Quoted S-expression strings now preserve UTF-8. `src/sexpr.rs` `read_quoted`
  accumulated bytes as Latin-1 chars while `read_atom` decoded UTF-8 and
  `ses::write_name` wrote UTF-8, so DSNs with quoted non-ASCII names (raw
  `D1 85` in four D3-A logo images, `logo-beehive:logo-beehive-7_2х6_7mm`)
  became mojibake in memory and were double-decoded on SES re-read. Quoted
  content is now accumulated as bytes and decoded as UTF-8, with Latin-1
  fallback only when the bytes are not valid UTF-8; `\n`, `\r`, `\t`,
  `\"` and `\\` escapes are preserved. This changes the in-memory and
  exported SES image-name bytes for `0003_kitspace_grove_adaptor`,
  `0061_kitspace_temp_breakout`, `0074_kitspace_12V5A_breakout` and
  `0094_kitspace_gas_sensor` to the faithful DSN text and fixes the default
  `verify_ses=auto` regression where direct CLI `-de <dsn> -do <ses>` exited 1
  with `placement_image_mismatch`. Routing geometry is unchanged; the other
  non-ASCII base DSNs carry UTF-8 only in unquoted `PN` atoms and are untouched.

- Optimizer passes no longer accept a candidate that reduces to a single fine
  cell. Multi-pin attach sources can include the target pad, so A* could return
  a one-cell path that replaced a routed connection's copper with an empty path
  at zero cost (observed on `0003_sensorboard_DiffIR` with G-Cell enabled, where
  an optimizer pass dropped `Net-(IC1-Pad7)`'s copper). The candidate is now
  rejected; routing is unchanged on baseline runs (flag-off SES/DRC/nodes are
  identical to `rurouting-main-merged` on sampled D2/D3-A/D3-B/D3-C boards).

## [0.4.0] - 2027-01-01

### Added

- Automatic layer planning and routing order for dense-component buses. When
  two components with at least eight pins each face each other and their
  facing-row connections cross, the router two-colours the crossing graph: one
  colour stays on the pad layer while the other prefers the opposite signal
  layer as a trunk. A link between two dense components wraps on the opposite
  layer only when an endpoint sits on the far half of its component, away from
  the other component; links fanning out on the near half stay on the pad
  layer, and long links (6 mm or more) from a dense component to a non-dense
  part also prefer the opposite layer. Connections with a planned layer
  preference are routed before the remaining dense-component links (pad-layer
  step penalty 2, back-layer penalty 1; via costs still apply). Boards without
  a crossing dense bus keep their previous layers and order, and default
  DRC/DFM rules are unchanged. A local window negotiation after the
  negotiation rounds recovers a still-blocked connection by ripping the
  nearest foreign routes around its corridor and re-routing that window for up
  to three rounds; a window is committed only when it routes completely, and
  the repair is tracked separately so repaired boards are still refined. When
  at most two connections remain open on a board with a crossing dense bus, a
  structured dense-bus repair re-plans the group on ordered lane guides
  (pad-layer front lanes, opposite-layer trunk lanes, wrap fans with staggered
  entry-via slots and a nested fan for four facing-row back links), keeps
  foreign routes that still clear the new bus, re-routes the displaced ones
  around it, recovers them with protected local repair and soft-path retries,
  and finally tries an unprotected re-negotiation; the repair commits only when
  the board ends with fewer open connections, is tracked as
  `dense_bus_recovered`, and keeps the finer-grid refinement path. When four
  facing-row back links share the channel between the dense rows, the lane
  planner packs them as a nested fan: the outer source via drops onto its lane
  row, the innermost source via moves into the target row at the previous
  source column, and the middle lanes dip under the source-via row and the
  previous dip; this frees the corridor beside the package for the side-pin
  escapes and opposite-side links. Non-optimizer copper paths now drop
  collinear vertices, which changes only SES track segmentation, not geometry
  or clearance. In the 247-board base-split regression D2 128/128, D3-A 99/99
  and D3-B 10/10 are field-identical to the previous dense-bus run, and D3-C
  reaches 10/10: nine boards are field-identical and `0496` routes 83/83
  instead of 82/83, with unconnected and DRC records falling from 1 to 0,
  wirelength rising from 612.244 to 631.113 mm, vias from 78 to 90 and
  track_count from 476 to 526. A D3-C* placement-search rerun reaches 10/10
  Clean Pass and routes `0496` at 83/83 instead of 82/83 (unconnected/DRC
  1 -> 0), with the other nine boards field-identical; against the recorded
  pre-branch baseline, six other boards change wirelength/vias or placement
  outcome because the branch's routing defaults changed since that baseline
  was recorded. Default DRC/DFM, via and 45-degree rules are unchanged.
- Routing intent for nets that are deliberately not routed:
  `routing-intent.json` (schema `easyeda-routing-intent/1`) or an inline MCP
  `routing_intent` object declares `pourNets` (closed later by top/bottom
  copper pour and stitching vias) and `fixedObstacleNets` (fixed physical
  obstacles with no connection target). Both are removed from automatic
  routing targets, `routing.unrouted`, failed connections and
  `layout.connectivity.connections`, but their copper remains a physical
  obstacle and participates in real blocking DRC even when a class is also
  listed in `ignore_net_classes`. `__ROUTING_NO_NET_OBSTACLES__` is always a
  fixed no-connect obstacle. A sibling `routing-intent.json` next to the design
  is discovered automatically; `design` can also join it with `+`, and job
  files accept inline `routing_intent`. `inspect.layout.connectivity`,
  `route`/`drc` requested/effective options and `routing_intent_*` diagnostics
  report the roles; `review.route_plan.recommended_options` preserves inline
  intent and `via_drills_um`/`via_dfm_fixed_copper` inputs, and fixed-input via
  DFM checks remain enabled.
- Tool-side preflight and DRC diagnostics for the `schema2pcb` investigation
  (default routing policy unchanged): `inspect.layout`, `layout_profile.profile`
  and `route` results report `pin_escape`, the map-based preflight of
  connections whose source or target pin has no passable cell at the selected
  class width/clearance and grid pitch, with per-class and per-component
  localisation, examples, a `pin_escape_unreachable` warning issue and
  `pin_escape_unreachable` reason code. A profile summary is computed at the
  planned grid while a route summary reflects the grid of the returned route,
  so finer-grid refinement and pad-escape neckdown may still recover preflight
  findings; the diagnostics qualify what more time at that configuration can
  start. Route results carry
  `routing.reachable_connections`/`routing.unreachable_connections`; a
  time-budget `fallback_skipped_time_budget` diagnostic reports how many
  unrouted connections are unreachable, and `route_unreachable_connections`
  separates them from routable-but-unrouted connections. DRC entries and
  reports now carry pad `component`/`pin` references with
  `same_footprint`/`placement_fixable` flags and split blocking findings into
  `new_copper_violations` and `fixed_input_clearance_violations`, with
  `same_footprint_violations` and `placement_fixable_violations` counts;
  `fixed_input_drc_intra_footprint` warns about same-footprint findings, and
  the hard-gate message reports the same-footprint/two-pin/placement-fixable
  breakdown. Review `drc_summary`/`route_summary` expose the new counts;
  `route_summary` adds `new_copper_clean` and `unreachable_connections`, and
  a route that only leaves fixed-input DRC is reported as having introduced no
  new copper violations (`route_result_fixed_input_drc`). `reason_codes` split
  into `route_fixed_input_drc`/`route_new_copper_drc` and
  `drc_fixed_input_clearance_violations`/`drc_new_copper_violations` while
  retaining the existing codes for callers without the new counts.
- Configurable pad-escape neckdown and finer pin/DRC attribution for the
  downstream `schema2pcb` rule set: `route`, the CLI, MCP and job configs
  accept `pad_escape_width_um` for an absolute local pad-escape width
  (unset keeps the default 90% class-width neckdown). The configured width
  may go below the narrowest class width and the board default width, and
  only segments that cannot widen keep it. `inspect`, `layout_profile` and
  `review` accept the option and report `pin_escape.pad_escape` (width,
  reachable/unreachable counts, unreachable pins, recoverable connections and
  per-class counts) alongside the new `pin_escape.unreachable_pin_refs`;
  `review.route_plan.recommended_options` preserves the option when a route
  is recommended. DRC findings
  add `class`/`class2` net-class names, and hard-gate/profile messages account
  for `other` findings such as board-edge clearance so intra-footprint and
  placement-fixable counts reconcile with the total. `placement_fixable`
  stays limited to cross-component pad pairs; same-footprint and edge
  findings are not placement candidates. Default routing policy is unchanged
  unless the option is set.

### Fixed

- Keep fine-pitch pad escape corridors open in the CPU and GPU obstacle maps:
  pads whose center is covered by a foreign pad's full-pitch halo use half a
  grid pitch on top of `clearance + trace_width / 2`; other pads and obstacles
  keep the full-pitch margin. Overlapping pad halos no longer seal an otherwise
  legal escape corridor along a fine-pitch pad row; diagonal steps remain
  protected by the side-cell passability checks.
- Do not start or end a trace on a pin cell that lies inside another net's
  clearance halo. Connections whose only pin cells are blocked stay unrouted
  (or are recovered by the narrower pad-escape neckdown) instead of producing
  a DRC-violating trace endpoint; pin cells passable for the connection net are
  still used normally. A layer-changing via is likewise allowed only when the
  destination layer's trace map is passable at the via cell.
- Honor class-local typed DSN clearances such as
  `(clearance 0.2 (type smd_smd))` for same-class SMD-SMD pads instead of
  collapsing them to the class's untyped clearance; cross-class pad pairs keep
  the class-to-class clearance. DRC, routing obstacle maps, placement legality
  and the GPU rasterizer share the same pad-pair model.
- Treat a positive clearance as a minimum in DRC and placement checks: a gap
  exactly equal to the required clearance is legal, while overlapping or
  touching shapes at zero clearance remain violations.
- Stop pad clearance halos from unblocking board-edge clearance cells in the
  CPU and GPU obstacle maps. Pads already inside the edge band no longer make
  the band passable, so newly routed copper is not steered beyond the outline.
- Classify blocked `review` decisions from error-severity hard-gate reasons
  only. A warning such as `hard_gate_dfm_coverage` stays in `hard_gate.reasons`,
  `reason_codes` and `issues` but no longer turns a fixed-input DRC error into
  `inspect_input`.
- Accept `via_drills_um` and `default_via_drill_um` (plus the other via DFM
  options) on MCP `inspect`, `layout_profile` and `review`, and apply them to
  the BoardProfile hard gate. This makes the documented drill-coverage
  remediation executable without a `.kicad_pro` supplement.
- Do not list the requested time budget as an additional blocking reason in a
  hard-gate-blocked `layout_score` summary, and document that `review`'s
  recommended budget is a risk-tier practical budget rather than
  `estimated_route_ms`.
- Apply `ignore_net_classes` consistently: `inspect` and `drc` now accept it,
  fixed-input DRC findings that involve an ignored net class are reported as
  `ignored_class_violations` (counted in `drc_summary.ignored_class_violations`)
  and no longer block the routing hard gate or the DRC result, while
  new-copper findings against ignored copper still block. The profile emits a
  non-blocking `hard_gate_ignored_class_drc` warning and `drc.effective_options`
  echoes the ignored classes.
- Report live routing progress inside a pass (pass start and accepted
  connections) and keep `elapsed_ms` current in job status between progress
  events, so a long first pass no longer appears as `phase=grid` with a frozen
  elapsed value. Add a `fallback_skipped_time_budget` diagnostic when a
  time-budget stop ends the negotiation rounds before the same-grid retry,
  refinement levels or pad-escape neckdown could run.
- When `review` receives a route result or a provided DRC summary, fill
  `drc_summary.via_dfm_checked` from the route's effective options when the
  provided summary omits it, and do not say "empty routed copper" in the
  fix-layout summary when routed copper is supplied.
- Make the fine-pitch pad-row escape regression test actually exercise the
  half-pitch halo rule: its 0.6 mm pitch aligned no pad centre with a grid
  cell, so it passed even with the full-pitch margin bug. The fixture now uses
  a 0.54 mm pitch on a 10 um grid, where the middle pad centre is only
  passable with the half-pitch margin.

## [0.3.0] - 2026-12-29

### Added

- DSN-routing agent workflow through MCP: new read-only `layout_profile`
  (`rurouting-profile/1` BoardProfile with hard gate, residual router
  connections, airwire, density/escape, crossings and a router-aligned
  `rurouting-layout-score/1` `layout_score` completion-probability estimate)
  and `review` (`route_now`, `route_with_tuning`, `inspect_input` or
  `fix_layout` decisions, `route_plan` with recommended options/budget/stages,
  localized issues, `next_actions` and optional DRC/route summaries) tools.
  `inspect` now returns `layout`; every BoardProfile includes `layout_score`
  with probability, percent, band, budget sweep, pressure factors, default
  router policy, estimated grid/work and external-layout `optimization` triage
  (`required`/`recommended`/`consider`/`none`). The five routing/review MCP
  tools share the
  `rurouting-agent/1` envelope (`reason_codes`, input identity and a
  deterministic `rurouting-manifest/1` with content/options digests and
  artifact records); `route`, `drc`, `layout_profile` and `review` accept
  `manifest_output`. Default routing policy and output geometry are unchanged;
  the agent product is DSN routing only, never recommends internal placement
  search, and the agent workflow does not move parts.
- Separate synchronous hosted `POST /layout-feedback` endpoint in the same
  binary: accepts `layout_profile` inputs (`design`/`design_text`, optional
  `name`, fixed-copper map, `ignore_net_classes` and `time_budget_ms`) and
  returns the `layout_profile` result with `layout_score`. It is authenticated
  like `/jobs` when `RURUTING_MCP_TOKEN` is set, is not a `/jobs` job, and does
  not consume route admission, workers or queue capacity. `GET /health` reports
  `layout_feedback`/`layout_feedback_endpoint`; the agent card exposes the
  `layoutFeedback` capability and endpoint.
- Route-only hosted jobs and artifacts: `POST /jobs` accepts legacy route
  arguments or a `{"tool":"route","arguments":{...},"artifacts":bool}` envelope
  and rejects other tools with a pointer to `/layout-feedback`;
  `--artifact-dir` or server config `artifact_dir` enables route artifacts
  (`route.ses`, `route.drc.json`, `manifest.json` under
  `<artifact_dir>/<job_id>/`) with `GET /jobs/<id>/artifacts` and
  `GET /jobs/<id>/artifacts/<name>`. Artifact jobs require inline `design_text`
  and reject server filesystem paths.
- Six MCP job tools wrapping the route-only `/jobs` lifecycle and artifacts:
  `job_submit` (same route arguments plus optional `artifacts`), `job_status`,
  `job_stop`, `job_cancel`, `job_artifacts` and `job_artifact`. They share the
  server-side job registry, admission limits and artifact directory with
  `/jobs`; `job_submit`/`job_status`/`job_stop`/`job_cancel` return the shared
  job snapshot, a finished job's `result` carries the route envelope and
  manifest, and `job_artifact` returns UTF-8 text content for listed artifacts
  (non-UTF-8 artifacts remain on the HTTP download endpoint). Artifact jobs
  keep the inline `design_text`/`artifact_dir` isolation; MCP clients no longer
  need direct `/jobs` calls for submission, status, stop/cancel or text
  artifacts.
- Read-only `rurouting profile -de <design>` CLI summary of the BoardProfile
  and `layout_score` (hard gate, risk dimensions, connections, airwire and
  completion score) that never routes or writes files. Placement reports now
  include the `baseline_profile` plus a per-trial `static_delta` (candidate
  minus baseline: connections, airwire HPWL/MST, estimated foreign crossings,
  peak 10 mm pins, layout-score percent and risk/escape transitions).
- Added `docs/agent.md` and `docs/agent.zh.md` for the agent contract,
  `layout_score`, layout-feedback and route-job workflow, and
  `.agents/skills/dsn-routing-agent/SKILL.md` as an example agent skill with
  safe defaults, budgets, stop/cancel handling, explicit route artifacts and
  no internal placement guidance.

### Changed

- MCP server exposes five routing/review tools (`route`, `drc`, `inspect`,
  `layout_profile`, `review`) plus six job tools (`job_submit`, `job_status`,
  `job_stop`, `job_cancel`, `job_artifacts`, `job_artifact`) over stdio and
  HTTP, with shared tool schemas and result shapes;
  `GET /health` reports the `artifacts`, `layout_feedback` and `agent_schema`
  capabilities, `layout_feedback_endpoint` and `artifact_dir_configured`; the
  agent card reports compiled capabilities, the `layoutFeedback` endpoint and
  configured limits.
- `docs/usage` documents the new routing/review and job tools,
  `inspect.layout` and `layout_score`, `manifest_output`,
  `artifact_dir`/`--artifact-dir`, the separate `/layout-feedback` endpoint,
  route-only `/jobs`, route artifact endpoints and MCP job wrappers, with the
  full agent contract kept in `docs/agent`.
- Agent docs, the example skill and MCP initialize instructions now state that
  a clean supplied `route_result` on a high-static-risk board keeps
  `route_with_tuning` in M0; callers should use `route_summary.assessment` and
  not reroute solely because of the static-risk decision. Reroute suppression
  is not currently planned; issue #62 records the M0 limitation.

## [0.2.5] - 2026-12-29

### Added

- The benchmark harness accepts `--dataset d3c` and validates the fixed
  10-board `hard.test` membership (`bench/pcbworld/d3c_boards.txt`).
- Fixed-copper net mapping for net-less EasyEDA/DSN copper: `fixed_copper_nets`
  or `fixed_copper_map` on the CLI, MCP `inspect`/`drc`/`route` and
  `rurouting-job/1` maps named width-bearing keepout paths to protected
  net-owned traces and named net-less wires/vias to net-owned protected
  copper. `inspect`, `drc` and `route` report per-net conversion counts and
  unknown or unconvertible keys, and leave unmapped keepouts in place.
  Handled `(grid ...)` structure scopes no longer emit
  `ignored_structure_construct` warnings.
- `via_dfm_fixed_copper` (`error`, `warn` or `ignore`; default `warn`)
  separates via DFM findings that exist entirely in fixed input copper from
  new-copper findings. Under the default, fixed-input findings are reported in
  `fixed_input_violations` and do not block route success; new or mixed copper
  stays in `violations`. The policy, counts and kinds are echoed in
  requested/effective options and the `fixed_input_via_dfm` diagnostic.
- MCP `drc` now returns input `diagnostics` in the same shape as `inspect` and
  `route`, `fixed_copper` conversion counts and a compact `effective_options`
  object with DRC scope, drill coverage and `via_dfm_checked`; `output` writes
  exactly the returned JSON. `inspect` also returns `fixed_copper`.
- Opt-in router-guided placement micro-adjustment through
  `--router.placement.*` and MCP `placement_*` route options. The search
  refines only the existing placement: locked DSN placements, KiCad-locked
  footprints and `fixed_components` never move, automatic mode protects parts
  above `max_movable_pins` (default 40), moves are bounded by `radius_um` and
  translations only unless rotations are requested, and the original routing
  is kept unless the final full route strictly improves the lexicographic
  objective (unrouted connections, router DRC, Euclidean wirelength plus 2 mm
  per via, displacement). It writes a trial report and adjusted DSN/PCB
  copies, supports `quick`/`full` candidate evaluation with a search time
  budget, and cannot be combined with checkpointing. `inspect` now returns
  `component_refs` and
  `locked_components` to help choose fixed or movable lists.
- Added `bench/pcbworld/prepare_d_star.py` to derive the D2*, D3-A*, D3-B*
  and D3-C* validation splits with key mechanical/interface components fixed
  (plus one anchor per net for synthetic D2), and extended `run.py` with
  `--placement`, `--router-arg` and placement metrics. The harness scores the
  router's adjusted `.kicad_pcb` when it writes one, so placement adjustments
  are validated with stock KiCad DRC and the paper reward.
- Recorded D* placement-search validation on the 247 derived boards: D2*
  128/128, D3-A* 99/99, D3-B* 10/10 and D3-C* 9/10 Clean Pass with unchanged
  split potentials; mean KiCad wirelength fell from 342.029 to 341.440 mm
  (D2*), 121.914 to 121.319 mm (D3-A*), 435.123 to 434.411 mm (D3-B*) and
  1122.047 to 1116.655 mm (D3-C*). Fixed/locked components never moved and at
  most two components moved per board. D3-C* 0496 kept its original 77/83
  fallback result and no split gained DRC or connectivity regressions.

### Changed

- Connections that touch a dense component (at least eight unique pins) are
  now routed before unrelated point-to-point nets, shortest direct pin
  distance first, while priority net classes still lead. This keeps long
  detours from consuming a dense component's escape and bus lanes before its
  own links are routed.
- Obstacle maps now use each net class's selected via radius instead of the
  board-wide largest radius, so a class with a smaller spanning via keeps its
  true via keepout in both CPU and GPU maps.
- Pad-escape neckdown recovery now routes raw grid paths and skips the
  optimizer, so the widening pass can restore nominal widths segment by
  segment and recovery does not consume cells that a later escape needs.
- A failed connection now tries several strict local rip-up neighbourhoods:
  the nets crossed by its soft path, and the connections whose routes pass
  closest to its pins. Each trial routes the failed connection first, restores
  the ripped connections, and is committed only when every connection
  succeeds, instead of ripping unrelated copper and deferring the repair.
- Recorded D3-C results for the fixed 10-board `hard.test` subset (9/10 Clean
  Pass) and added a protocol-aware consolidated PCBWorld comparison covering
  PCBWorld `@5`/`@1` and full 292-board D3-C results, PCBRouteAgent, Koppar,
  DeepPCB, ProtoFlow, TraceMaker and fluxpcb, plus a separate list of
  non-PCBWorld benchmarks. D2/D3-A/D3-B remain at 100% Clean Pass with
  unchanged split potentials and routability; their mean wirelength, via and
  time values reflect the new ordering and clearance import.
- DRC JSON reports now contain `violations` and `fixed_input_violations`;
  CLI and MCP `drc` results add diagnostics, fixed-copper counts and DRC
  effective options. Only blocking `violations` make route success or CLI
  DRC exit nonzero.

### Fixed

- Supplemental `.kicad_pcb` footprint (`(clearance ...)`) and per-pad local
  clearances are now imported per component pin and enforced as conservative
  clearance floors in obstacle maps and DRC, including the GPU rasterizer.
  Rounded Specctra pad polygons keep a 10 um via-placement margin so vias also
  clear the exact KiCad round-rectangle corner.
- Fixed or protected input vias that touch same-net pads or conflict only with
  other fixed input vias no longer block an otherwise clean route under the
  default policy; marking them `(type protect)` is no longer required.
- MCP `drc` no longer drops `fixed_copper_exported_as_keepout`,
  `ignored_structure_construct` or `via_drill_unknown` input diagnostics.

## [0.2.4] - 2026-12-28

### Added

- `angle_restriction` is now a board-level routing rule exposed in the CLI,
  MCP `route`, `rurouting-job/1`, requested/effective options and results.
  New router copper defaults to `45_degree`; `90_degree` and `any_angle` are
  explicit alternatives. The restriction is enforced while routing and
  optimizing instead of only by a best-effort post-pass. Fixed input copper
  outside the selected rule is reported as `fixed_non_octilinear_copper` and
  is never rewritten; connections left unrouted under the rule report
  `angle_restriction_unrouted`.
- Via DFM policy is now exposed and enforced: `via_in_pad` and
  `via_touching_pad` default to false, `hole_to_hole_clearance_um` and
  `hole_clearance_um` default to 250 um, and DSN inputs can supply
  `via_drills_um` or `default_via_drill_um`. KiCad project net classes supply
  `via_drill` without an extra mapping; KiCad JSON via definitions carry
  `drill` when present. Via placement blocks same-net SMD pad entry/touching
  and overlapping drill holes, and DRC reports `via_in_pad`,
  `via_touching_pad`, `hole_to_hole` and `hole_clearance` violations. Missing
  drill data emits `via_drill_unknown` and `via_dfm_checked: false` instead
  of silently reporting a clean hole check.
- A regression fixture (`tests/fixtures/via_dfm.dsn`) covers a same-net SMD
  pad with two nearby same-net power vias, drill-mapping diagnostics and
  hole-to-hole DRC.
- Completed routes that still leave connections unrouted now get one automatic
  pad-escape retry: affected net classes route at 90% width (never below the
  narrowest class width), then every segment that remains legal at the nominal
  width is widened back. This restores trapped-pad boards, including the D3-A
  `0024_memsarray_mems_modules` board, without enabling via-in-pad. Reduced
  traces are reported by CLI output and the `escape_width_neckdown` diagnostic.

### Changed

- Async-job `progress` now carries both current-pass `routed` and retained
  `best_routed` counts, preserves the last counters across phase-only
  DRC/output events, and fills terminal progress from the final result.
- Live-best checkpoints are offered inside a negotiation round as soon as a
  pass improves the retained best routed count. A nonzero
  `checkpoint_interval_ms` is a real minimum interval across passes, and the
  terminal sidecar always records the final round/pass instead of reusing
  stale checkpoint metadata.
- Refreshed the PCBWorld-Bench record with a full 237-board rerun on the
  v0.2.4 codebase using the official KiCad 9.0.8 AppImage: all three splits
  keep 100% Clean Pass with zero DRC records. The new automatic pad-escape
  neckdown retry resolves the formerly trapped D3-A board without enabling
  via-in-pad, and the default 45-degree rule raises mean wirelength.

### Fixed

- Multiline copper `gr_text` keepouts now bound the longest line instead of
  counting line breaks as extra characters, and quoted S-expression strings
  decode `\n`, `\r` and `\t`. This stops a large multiline label from mashing
  unrelated pads into a false obstacle.
- A time-budget or cooperative stop inside a pass now records the retained
  best-pass state before returning, so `routing.rounds[-1].best_routed` no
  longer trails `end_routed` or the reported routed count.
- Terminal checkpoint sidecars written without a mid-run checkpoint now
  include the final round and pass; interval-throttled and on-best writes
  share the same minimum-interval enforcement.

## [0.2.3] - 2026-12-28

### Added

- Graceful early stop for async HTTP jobs: `POST /jobs/<id>/stop` requests a
  cooperative stop distinct from hard cancellation, terminates queued jobs
  without running, retains the best snapshot at the next safe boundary, runs
  final DRC, writes `output`/`drc_output`, and returns `status: "partial"` with
  `stop_reason: "user_stop"`. `GET /jobs/<id>` exposes `stop_requested` and
  `stop_reason`; cancel takes priority over stop and stop takes priority over
  the time-budget deadline.
- Live best-snapshot checkpoints for long runs: `checkpoint_on_best`,
  `checkpoint_interval_ms`, `checkpoint_drc`, `checkpoint_output` and
  `checkpoint_drc_output` are available in the CLI, MCP `route`,
  `rurouting-job/1` and requested/effective options. Checkpoints write the
  strict global-best snapshot atomically, include a `<output>.status.json`
  sidecar, and update `GET /jobs/<id>` with checkpoint metadata.
  `POST /jobs/<id>/cancel` keeps its no-output hard-cancel semantics.

### Changed

- Refreshed the PCBWorld-Bench record with a full 237-board rerun on the
  v0.2.3 codebase: Clean Pass, DRC, routability and potential are unchanged,
  four boards updated geometry after post-v0.2.0 routing fixes, and mean times
  are recorded from the rerun container's CPU obstacle-map fallback.

### Fixed

- Octilinear style cleanup now runs on every serialized snapshot, including
  time-budget partial and gracefully stopped results, instead of only
  `completed` routes; hard cancellation still skips cleanup and writes no
  output. New `octilinear_cleanup`, `octilinear_skipped_cancelled` and
  `octilinear_skipped_disabled` diagnostics report the pass.
- The completed-only optimizer now reports `optimizer_skipped_partial` and
  `effective_options.optimizer_applied: false` when a partial or stopped
  snapshot is returned, instead of silently showing zero optimizer work.
- The local PCBWorld-Bench scorer now derives the pad-group total from all
  pad nets (including single-pad nets), and the outline repair helper skips
  non-shape `Edge.Cuts` markers such as `PCB_TARGET`.

## [0.2.2] - 2026-12-27

### Added

- Configurable within-round routing guards: `max_ripups`,
  `pass_no_progress_limit`, `pass_no_ripup_limit`,
  `pass_no_improvement_limit`, `cycle_detection` and `keep_best_pass`;
  `max_passes=0` now removes the pass ceiling. Cycle identity includes the
  remaining rip-up budget, and `routing.rounds` reports each round's
  `end_routed`, `best_routed`, `passes`, `stopped_by` reason and `elapsed_ms`.
- MCP server `info` logging now emits bounded routing heartbeats on round
  changes and at a configurable `log_progress_interval_ms`; `debug` includes
  one line per changed pass and a round-end summary, and `trace`/`debug` no
  longer duplicate phase-change lines. Server startup logs the effective
  `log_level`.
- Route policy knobs that were previously hardcoded now have CLI, MCP and
  `rurouting-job/1` options with unchanged defaults: `via_cost`,
  `foreign_net_penalty`, `history_step`, `history_band_pitches`,
  `reachability_budget_cells`, `optimizer_via_penalty_pitches`,
  `optimizer_detour_threshold_percent`, `optimizer_no_via_retry`,
  `adaptive_grid_pitch_divisor`, `adaptive_grid_pitch_min_um`,
  `adaptive_grid_pitch_max_um`, `grid_refinement_factor`,
  `sequential_retry_enabled`, `refinement_threads`,
  `fanout_min_distance_cells`, `fanout_max_distance_cells`,
  `teardrop_width_ratio`, `teardrop_length_ratio`, the teardrop min/max
  bounds, `octilinear_max_iterations`, `gpu_adapter`, `gpu_backend`,
  `gpu_max_elements` and `gpu_max_tiles`.
- Route results now expose `grid_pitch_reason`, optimizer candidate/cost
  statistics, fanout and teardrop candidate/skipped counts,
  `sequential_retry_attempts`, a GPU
  adapter/backend/device/driver status with an exact
  `gpu_fallback_reason`, and a memory-estimate byte breakdown. Diagnostics
  add bounded optimizer, fanout and teardrop summaries.
- `rurouting-server/1` accepts `max_retained_jobs` (default 256), and
  `/health` reports retained/retained-cap job counts, config-size limits,
  log settings and the last GPU selection or fallback reason.

### Fixed

- Raw EasyEDA Pro-style DSN files that emit fixed footprint copper as
  net-less, width-bearing keepout paths now produce a
  `fixed_copper_exported_as_keepout` diagnostic from `inspect` and `route`
  instead of silently treating that copper as a forbidden area.
- A DSN without an explicit resolution value now reports
  `default_resolution_used` instead of silently assuming 100 units.
- Async job retention pruning now keeps exactly `max_retained_jobs` entries
  instead of one fewer.

## [0.2.1] - 2026-12-27

### Added

- `stagnation_round_limit` router/MCP/job option (default 2; 0 disables the
  consecutive non-improving-round early stop), `negotiation_stopped` routing
  statistics and a structured diagnostic when stagnation stops negotiation.
- `max_grid_cells_per_layer` and `max_grid_refinements` route/CLI/MCP/job
  options, plus `grid_refinement_attempts` and `grid_refinement_skipped`
  routing statistics so attempted, accepted and skipped refinement levels are
  reported separately.
- MCP server route logging to stderr controlled by `log_level`: `info` reports
  bounded job acceptance, start, phase changes and terminal results, `debug`
  adds per-round/per-pass progress and `trace` logs every progress event.
  Synchronous `/mcp` route calls and asynchronous `/jobs` jobs share the same
  thresholds and labels.

### Fixed

- Automatic grid refinement now selects the finest feasible whole-micrometre
  pitch below the current pitch when the nominal halved or quartered pitch
  exceeds the per-layer cell cap, instead of skipping the level.
- Explicit `grid_pitch_um` now disables only automatic finer-grid refinement;
  the same-grid sequential retry still runs when a multithreaded attempt
  leaves connections unrouted.
- `rurouting-job/1` files now accept the documented `ignore_net_classes` and
  `priority_net_classes` options instead of rejecting them as unknown fields.

## [0.2.0] - 2026-12-27

### Added

- A bilingual performance note explaining the mechanisms behind the local
  PCBWorld-Bench results, the role of grid resolution and negotiation, and the
  boundary between algorithmic causes and measurement differences.
- MCP job contract: optional strict `rurouting-server/1` configuration merged
  with CLI overrides, bounded `rurouting-job/1` files that resolve relative
  paths from the job file, shared queue/thread/memory admission limits,
  requested/effective options with clamp diagnostics, wall-clock
  `time_budget_ms` partial snapshots, cooperative progress and cancellation,
  async HTTP `/jobs` endpoints and a JSON `/health` capability report.
- MCP `inspect` now reports explicit `placements`, `footprint_images`,
  `physical_pads`, `pad_layer_shapes`, `via_definitions` and `placed_vias`
  counts plus input diagnostics; `route` adds `status`, `success`,
  `requested_options`, `effective_options` and `diagnostics`. Initialization
  instructions and tool descriptions document the safe workflow, success
  criteria, path semantics and execution limits.

### Changed

- GPU obstacle-map rasterization is now part of the default build and the
  runtime default; CPU is the fallback when the feature, a suitable adapter or
  GPU limits are unavailable. The cold/warm size thresholds were removed, so
  every eligible map is attempted on the GPU. Only Vulkan/DX12 adapters are
  selected; macOS and other platforms without one fall back to the CPU.
- The fixed PCBWorld-Bench table and peer row now record the complete
  237-board run with the default GPU release build. Clean Pass, DRC,
  routability and potential scores are unchanged; mean wall time includes the
  one-time GPU initialization cost on small boards.
- Documentation is now split by task. The README is the landing page; `usage`
  covers install, inputs, CLI and MCP; `benchmarks` covers results, scoring
  and data preparation; `router` covers design and algorithm. The other
  development pages keep their own scope, and `HANDOFF.md` points there
  instead of copying their content.
- The repository license is now GPL-3.0-only. Published releases up to and
  including v0.1.1 remain available under MIT OR Apache-2.0.
- Release archives and the GHCR image now include `LICENSE`.
- Release archives now expand into a leading `rurouting-<target>/` directory
  and include the README pair, documentation tree, project records, release
  Containerfile and benchmark harness.

### Fixed

- EasyEDA Pro DSN compatibility: duplicate boundary representations are
  normalized before inside/outside classification, `wire_keepout` shapes are
  parsed as keepouts, `(type protect)` is preserved for existing copper in SES
  output, and net-class `(circuit (use_via ...))` selections choose the via
  padstack.

## [0.1.1] - 2026-12-26

### Added

- `bench/pcbworld/` reproduces the PCBWorld-Bench D2, D3-A and D3-B splits
  with PCBWorld's own SES converter, stock KiCad 9 DRC and an independent
  implementation of the paper-era `drc_dense_promoted` potential. It includes
  English and Chinese instructions and a helper for the PCBench boards whose
  duplicated `Edge.Cuts` segments stock KiCad rejects.
- README results for all three benchmark splits, the published Table 3 peer
  comparison and the scoring caveats.

### Changed

- Fine-pitch routing: when the adaptive grid leaves connections unrouted, the
  router tries two finer grids, each snapped down to a whole micrometre.
  Speculative parallel conflicts are re-searched sequentially, and an
  unfinished multithreaded run is retried with one worker before refinement.
  `--router.autorouter.negotiation_rounds` now defaults to 4 instead of 2.

### Fixed

- Fine-pitch PCBench boards that used to end with a few DRC-clean but
  unrouted connections now complete. The local D2/D3-A/D3-B run reaches
  128/128, 99/99 and 10/10 Clean Pass with zero error-level KiCad DRC
  violations. These are local numbers produced by the stock KiCad 9 flow, not
  an official PCBWorld Engine leaderboard submission.

## [0.1.0] - 2026-12-26

### Added

- Initial project scaffold derived from
  [rust-agents-template](https://github.com/NIyueeE/rust-agents-template):
  strict lint policy, layered git hooks, CI, release automation and docs.
- Headless CLI with the Freerouting batch entry points (`-de`, `-do`, `-drc`,
  `-mp`, `-mt`, `-inc` and the `--router.*` options). The GUI and REST API are
  intentionally absent.
- Specctra DSN reader for structure, placement, library, network and wiring,
  including net classes, vias, keepouts, planes and existing copper.
- Integer board geometry and a per-net-class clearance-aware routing grid.
- Deterministic A* maze router with 45-degree directions, via transitions,
  `fromto` and MST connection planning, rip-up/reroute passes and path
  straightening.
- Negotiated-congestion routing rounds: an incomplete round deposits grid
  history cost along each failed connection's Manhattan corridor and reorders
  failed connections first for the next round; the best round is kept and two
  stagnant rounds end the loop early.
- Priority net-class routing (`--router.autorouter.priority_net_classes`) and a
  deterministic per-search A* step limit
  (`--router.autorouter.max_steps`, default 10,000,000).
- Design-rule checker with a JSON report and a Specctra SES writer.
- Clearance matrix over trace, SMD, pin, via, area and boundary classes, with
  DSN typed rules and `class_class` scope support.
- Plane connectivity: pads, traces and vias touching a plane are detected with
  a per-net union-find, non-connected components are routed to the plane, and
  `--router.plane_as_obstacle` can block foreign nets from plane copper.
- Post-route optimizer: re-route connections with vias or long detours,
  attempt no-via routes, and stop on the configured improvement threshold.
- Deterministic speculative multithreading: distinct-net batches share an
  immutable obstacle snapshot and merge in connection-index order with
  conflict validation.
- MCP server over stdio and HTTP (`POST /mcp`, alias `/v1/mcp`) with `route`,
  `drc` and `inspect` tools, plus the shared engine configuration layer and
  `serde_json` for protocol/JSON parsing.
- MCP 2025-06-18 hardening: strict JSON-RPC/initialization/parameter
  validation, batch rejection, tools-only capability advertisement, JSON
  Schema 2020-12 input/output contracts, tool annotations, `structuredContent`
  results, Origin/CORS validation, optional `RURUTING_MCP_TOKEN` Bearer auth,
  bounded header/body/concurrency limits and explicit HTTP status/error
  handling.
- Input compatibility: `KiCad` JSON boards as primary input, and `+`-joined
  Specctra `.rules`, `KiCad` `.kicad_dru`, `.kicad_pro` and `.kicad_pcb`
  supplemental rules; `.kicad_pro` supplies copper-to-edge and minimum width
  floors, `.kicad_dru` translates clearance/creepage constraints.
- Optional fanout stage for high-pin-count components and optional widened
  teardrop stubs at pad-to-trace junctions, both validated against foreign
  copper.
- Self-authored DSN/KiCad fixtures and end-to-end CLI tests for one- and
  two-layer routing, DRC, SES output, supplemental inputs, negotiated routing,
  GPU-option fallback and MCP stdio/HTTP.
- Optional GPU obstacle-map rasterization behind the `gpu` Cargo feature:
  `wgpu` 31.0.1 + pollster 1.0.3 with exact signed 64-bit WGSL compute on
  Vulkan/DX12 (Windows/Linux), CPU/rayon fallback, CLI
  `--router.gpu.enabled`, MCP `gpu_enabled`, and `gpu_maps` statistics.
- Optional octilinear style cleanup (`--router.octilinear_style.enabled`,
  MCP `octilinear_style_enabled`): rewrites final traces into
  clearance-checked horizontal/vertical/45-degree segments where a clear
  one- or two-segment join exists, updates obstacle maps after each accepted
  trace, and reports `style_traces`. It can lengthen traces or add bends and
  is disabled by default.
- DSN placement locks `(lock_type position)` are parsed into the placement
  model and preserved in SES placement output as groundwork for future
  non-fixed component adjustment.

### Changed

- The template's hello-world binary became the `rurouting` CLI. The image
  smoke test calls the `rurouting hello` subcommand.
- The grid pitch adapts to the smallest clearance (quarter clearance, clamped
  to 25-100 um) and is coarsened when a layer would exceed four million cells.
- `-mp`/`--router.autorouter.max_passes` bounds passes per negotiation round;
  the default pipeline negotiates up to two rounds before keeping the best
  result.
- A* neighbor checks decode obstacle values once and skip history lookups
  before the first negotiation round; `Shape::violates` rejects disjoint
  bounding boxes first, target lookups use binary search, and the initial grid
  is planned without rasterizing obstacles when fanout is disabled.
- A* now uses a reusable monotone `radix-heap` queue with packed 64-bit
  `(f, g)` keys, packed generation/g state, fast boundary checks, compact
  single-target heuristics and via links grouped by definition; equal-key pop
  order is deterministic insertion order.
- Path obstacle rasterization scans a row-wise corridor around each segment
  instead of the full bounding box, per-class maps are built in parallel with
  `rayon`, worker search buffers are reused, and the optimizer first pass plus
  fanout reuse routing obstacle maps. On the benchmark suite this cuts dense
  board time by roughly 28-79% while preserving routed/DRC counts; default
  runtime dependencies are now `radix-heap`, `rayon` and `serde_json`, plus
  optional `wgpu`/`pollster` behind the `gpu` feature.
- Routing algorithm pass: A* searches now run a bounded (2048-cell) reverse
  reachability BFS from the target component and fail immediately when the
  component is exhausted without a source; negotiation rounds end early when
  a pass neither ripped up copper nor deferred a parallel conflict candidate,
  or when the deterministic route/pending state repeats; and adaptive-pitch
  runs with cheap coarse failures retry once at half pitch, keeping the finer
  result only when it routes more connections. CLI/MCP stats expose
  `grid_refinements`. The 233-fixture local corpus had no routed/DRC/exit
  regressions, 57 -> 24 timeouts at 20 s and 33 newly completed fixtures;
  `DAC2020_bm06` improved 52/57 -> 57/57, while default-thread `PCBench quad`
  fell 5.8 s -> 2.2 s and `Issue035` 19.0 s -> 9.7 s.
- `just verify` now runs both the default test suite and `cargo test --locked
  --features gpu`; CI and release preflight therefore exercise the optional
  GPU feature and its CPU fallback.
- README reports local PCBWorld-Bench D2/D3-A/D3-B results alongside the
  published PCBWorld paper Table 3 peer values.
- The optional GPU rasterizer reproduces the CPU obstacle-map values bit for
  bit (planes still applied on the CPU), falls back on unsupported adapters,
  limits or out-of-range coordinates, and scales its cold/warm startup
  threshold by CPU workers. On the RTX 2060 validation host,
  `Issue027-zMRETestFixture.dsn` single-thread wall time dropped from about
  3.4-3.6 s to 2.4-2.6 s with identical SES output; small boards and default
  high-core-count runs remain on CPU.
- MCP HTTP is stateless JSON-only (no SSE streams or sessions; `GET`/`DELETE`
  on the endpoint return 405) and uses `/mcp` as the primary endpoint. The
  server advertises only the `tools` capability, so unsupported
  `resources/list` and `prompts/list` requests return method not found.
- Tool calls reject unknown properties and out-of-range values as JSON-RPC
  `-32602`; tool execution failures remain `isError: true` results. Successful
  results include pretty JSON text plus schema-conforming `structuredContent`.
- The README pair, project structure table and new router architecture pages
  describe the implemented pipeline and its current limitations.

### Fixed

- KiCad-exported DSN pin-local `(rotate ...)` scopes, quoted component
  references followed by `-pin` suffixes, and image keepouts are now parsed;
  `.kicad_pcb` supplements map copper `gr_text` to conservative keepouts and
  canonical KiCad layer names to DSN aliases, while `.kicad_pro` honors an
  explicit zero copper-to-edge clearance. This fixes missing pads, image
  keepouts and copper-text DRC issues seen on PCBWorld/EasyEDA Pro boards.
- DSN files with `(string_quote ")` parse correctly.
- Nets that only declare `fromto` connections still assign pads to the net.
- Polygon clearance checks include the closing edge, and pads can override
  board-edge clearance without overriding real copper conflicts.
