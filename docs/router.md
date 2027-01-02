# Router architecture

> English | [简体中文](router.zh.md)

`rurouting` is a headless Specctra DSN autorouter. It follows the Freerouting
pipeline (`DSN -> board and rule model -> autorouter -> DRC -> SES`) while
keeping the implementation small, deterministic and free of GUI or server
code.

For installation, input formats, the CLI and the MCP server, see
[Usage](usage.md). For benchmark results and local performance data, see
[Benchmarks and performance](benchmarks.md).

## Pipeline

1. `src/sexpr.rs` tokenizes the S-expression grammar, including the DSN
   `string_quote` setting. Quoted strings preserve their UTF-8 bytes (Latin-1
   fallback only for invalid byte sequences), matching unquoted atoms and the
   SES writer, so non-ASCII quoted names round-trip unchanged.
2. `src/dsn.rs` turns the parsed scopes into the board model in
   `src/model.rs`: layers, outline, pads, nets, net classes, vias, keepouts,
   planes and existing wiring.
3. `src/grid.rs` builds one clearance-aware obstacle map per net class,
   rasterized on the GPU by `src/gpu.rs`/`src/gpu.wgsl` when the default `gpu`
   feature is enabled and a suitable adapter is available, with CPU fallback;
   `src/dfm.rs` shares resolved via drill and pad/hole rules with routing and
   DRC.
4. `src/router.rs` decomposes nets into two-pin connections and routes them
   with A*, including vias, rip-up and path straightening; the opt-in driver
   in `src/portfolio.rs` can race a fixed list of option variants sequentially
   around that pipeline. `src/bga.rs` detects BGA-like SMD pad lattices from
   pad geometry for the escape/fanout stage, and `src/diff_pair.rs` parses
   explicit `rurouting-diff-pairs/1` metadata, validates it against the board,
   measures pair gap/coupling and runs the legal meander equalization pass.
5. `src/placement.rs` optionally refines the existing placement with
   router-guided small moves before the final route.
6. `src/drc.rs` checks clearances with a sweep line over each layer.
7. `src/ses.rs` writes the routed session.

`src/intent.rs` parses the optional `routing-intent.json` sidecar (schema
`easyeda-routing-intent/1`): `pourNets` are deferred to a copper pour and
`fixedObstacleNets` are fixed physical obstacles with no connection target.
Both are removed from automatic routing targets and `unrouted` results, while
their pads stay in every obstacle map and in real DRC. The sentinel net
`__ROUTING_NO_NET_OBSTACLES__` is always treated as a fixed obstacle.

Coordinates are exact integers: a DSN coordinate is multiplied by the file
resolution, so a `(resolution um 10)` coordinate `100` becomes `1000` board
units. `src/geom.rs` uses integer arithmetic for point, segment, polygon and
shape distances.

## Routing algorithm

Connections come from explicit `fromto` pairs, or from a minimum spanning tree
over the pads of a net when no `fromto` is present. A union-find over each
net's pads, existing traces, existing vias and planes removes connections that
already exist. For a net with a plane, components not touching the plane are
routed to the plane; layers whose `(type ...)` is not `signal` are only used
for via landings, not for horizontal traces.

`routing-intent.json` (`pourNets`, `fixedObstacleNets`) and
`ignore_net_classes` both remove nets from this connection list, so those nets
never appear in `routing.unrouted` or failed-connection results. They are not
removed from the obstacle maps: their copper still blocks foreign traces and
still participates in DRC.

For every net class, `src/grid.rs` rasterizes board edges, keepouts, pads,
existing traces, existing vias and the outline into a map. A cell stores `0`
for free space, `1 + net` for copper of a known net, and a hard marker for
blocked space. A board-edge clearance cell is never made passable by a pad: a
pad halo that reaches the band promotes those cells to a hard block, so new
copper cannot route through the edge clearance even when a pad itself sits
inside it. Pins already inside the band therefore remain unreachable until the
input is fixed (or the connection stays unrouted). A real copper conflict
cannot be overridden either. Obstacle inflation is
`clearance + trace_width / 2`; keepouts, existing copper, planes and board
edges add one grid pitch to account for the segment between two cell centers,
while pads whose center is already covered by a foreign pad's full-pitch halo
add only half a grid pitch; other pads keep the full pitch. On a coarsened
grid a full-pitch pad margin can close the narrow legal escape corridor along
a fine-pitch pad row and turn the pad's own cells into hard blocks where
adjacent halos meet; diagonal steps remain guarded by the side-cell
passability checks. Path shapes
are rasterized by scanning a row-wise corridor around each segment instead of
its full bounding box, and per-class maps are built in parallel on the worker
pool when multiple classes and workers are available.

Before a hard search, a connection's source and target pin cells are filtered
to cells that are passable for that net. A pad whose every pin cell lies
inside a foreign clearance halo is therefore left unrouted (or recovered later
by the pad-escape neckdown) instead of starting or ending copper on an illegal
cell. Soft search used for rip-up probing still explores from the unfiltered
pin cells; any final copper is re-routed through the passable-cell check. A
via transition is allowed only when the destination layer's trace map is
passable at that cell, so a trace leaving the via cannot start inside a pad
halo that is smaller than the trace's own clearance.

The same maps and passable-pin filter power a pin-escape preflight
(`pin_escape` in profiles and route results). It counts connections whose
source or target pin has no passable cell at the selected class width,
clearance and grid pitch, grouped by net class and component with a few
examples. At that grid those connections cannot be started by more search
time, so they are reported separately from routable connections the router
left unrouted. Finer-grid refinement and the pad-escape neckdown may still
make some pin cells passable; a profile summary is computed at the planned
grid, while a route result's summary is computed on the grid that produced
the returned route. The summary lists distinct `unreachable_pin_refs`; when
`pad_escape_width_um` is configured, the profile also reruns the passable-pin
filter at that reduced class width and reports `pad_escape` counts and
`recoverable_connections`.

The A* search uses eight grid directions by default
(`angle_restriction: 45_degree`), a via transition for every layer reachable
through a via definition, an octile heuristic and a via cost.
`angle_restriction` is enforced while constructing and optimizing paths:
`90_degree` filters diagonal moves out of the forward and reverse search and
uses axis-aligned path simplification, `45_degree` uses octilinear
simplification, and `any_angle` keeps the arbitrary-angle line-of-sight
shortcut path. Fixed input traces outside the active rule are counted and
reported as `fixed_non_octilinear_copper` but are never rewritten. Its open
set is a reusable monotone radix heap with packed 64-bit
`(f, g)` keys; the consistent octile heuristic and non-negative edge/history
costs keep keys monotone. Search state packs generation and g into one `u64`
per state plus a parent array, and those buffers are reused between
connections. Via links are grouped by via definition so passability is checked
once per definition at each cell, and equal-key heap entries pop in insertion
order. Each search counts popped states and stops at
`--router.autorouter.max_steps` (default 10,000,000; `0` disables the limit).
The router is deterministic: nets and pins are sorted and parallel batches
merge in connection-index order.

Multi-pin nets are decomposed by a minimum spanning tree over their copper
groups. When a connection of such a net is routed in a main round, the A*
source set also contains the pad cells of every pin already connected to the
connection's `from` pin through committed routes of the same net, so a branch
attaches to the nearest connected pin pad instead of always returning to its
MST parent pad. Each route records the pin its copper actually starts from,
and component tracking follows that real endpoint, so a later rip-up or
optimizer re-route cannot strand a branch on removed copper. The extension is
skipped for guided dense-bus links, for boards whose crossing dense bus has at
least eight crossing links (the structured lane planner owns that channel),
and in the last-mile window and dense-bus repairs, which keep the proven
pin-to-pin routing. Two-pin nets, explicit `fromto` pairs and plane targets are
unchanged.

By default that extension uses pin pads only. The opt-in `copper_attach`
(`--router.attach.copper`) also offers passable grid cells inside routed
same-net trace copper and via shapes of the component as A* sources. The anchor
stays an endpoint pin of the owning route that is already in the component, and
each attached route records the owning route index and join cell. Dependency
tracking then keeps the copper connected: rip-up expands its set to every
transitive copper dependent, last-mile window repair includes dependents in its
window, and the optimizer skips any route with a copper-attached dependent (the
check is repeated at acceptance because a child can attach mid-pass). The
`octilinear_style` cleanup skips parent routes, the neckdown recovery runs
without copper attach, and boards with any `bus_group` or `bus_crossing` link
keep pad-only attach so dense-bus lane planning and windows stay untouched. A
final output gate drops any branch whose owner copper no longer covers its join
cell rather than emitting stranded copper. See
[Benchmarks and performance](benchmarks.md) for the opt-in measurements.

Via selection is per net class: a class's `(circuit (use_via ...))` padstack is
used when it spans the transition layers, and the first spanning definition is
the fallback when no class selection exists. Existing DSN copper marked
`(type protect)` retains that marker through routing and SES output; newly
routed copper is unprotected.

An optional fixed-copper net map (`fixed_copper_nets` / `fixed_copper_map`)
resolves net-less fixed copper before the obstacle maps are built. A mapped
width-bearing `keepout` path is removed from keepout handling and becomes
protected net-owned wiring on each of its layers; mapped named net-less
`wire`/`via` entries receive the target net and the protect marker. Mapping is
keyed by structure name and leaves unmapped keepouts alone. Unknown keys,
missing target nets, non-width keepouts, conflicting named wiring and keys
that match more than one item produce explicit diagnostics and conversion
counts per net, so a path is never silently reassigned. EasyEDA-style
`(grid ...)` structure scopes have no geometry and are ignored without
warnings.

Via DFM is applied to the same obstacle maps. With `via_in_pad: false` (the
default), cells whose centers fall inside a same-net SMD pad are blocked for
vias; with `via_touching_pad: false`, via copper is also kept from touching
same-net SMD pad copper. When drill diameters are known, every placed or
routed via marks a hole keepout whose radius is the existing hole radius plus
`hole_to_hole_clearance_um` plus the largest candidate hole radius, so
same-net vias cannot stack or overlap. Candidate routes are also checked
pairwise for within-route hole spacing. Drill data comes from an explicit
`via_drills_um` padstack mapping, `default_via_drill_um`, KiCad JSON via
`drill`, or KiCad project net-class `via_drill` values; DSN padstacks
otherwise lack drill information and report `via_drill_unknown` with
`via_dfm_checked: false`. DRC applies the same rules to fixed input vias.
Findings contained entirely in fixed input copper are separated from
new-copper findings by `via_dfm_fixed_copper` (default `warn`): they land in
`fixed_input_violations` and never block route success, while `error` keeps
them in `violations` and `ignore` omits them. Any pair involving newly routed
copper stays a blocking `violations` entry.

Before a search (except plane-target searches), a bounded reverse reachability
BFS starts from the target states and mirrors the forward orthogonal,
diagonal-side and via passability rules. If it exhausts the target component
without reaching a source, the search returns `None` without popping an A*
state; if it reaches its 100,000-cell budget, it assumes the target may be
reachable and falls back to A*. It therefore never prunes a budget-exceeded
or plane-target search, while unreachable targets whose component fits in the
budget are rejected before A* expands the open component; trapped pads and
keepout pockets fail in a few hundred cell visits instead of millions of A*
expansions. Because the precheck only rejects searches that would have failed,
it never changes a routed path.

A failed connection falls back to a soft search that may cross foreign nets at
a high cost. The router then tests several rip-up neighbourhoods: the nets
crossed by the soft path, and the connections whose routes pass closest to the
failed pins. For each candidate it removes those routes, routes the failed
connection first, restores the ripped connections, and commits the trial only
when every connection succeeds; otherwise it tries the next neighbourhood.
`--router.autorouter.max_passes` bounds the passes in one negotiation round.
Routed paths are straightened with a line-of-sight pass over the obstacle map
using the active angle restriction, then collinear points are removed.

Before the first round, connections are ordered by priority net class, then
by whether they touch a dense component (at least eight unique pins), then by
direct pin distance. Connections with a planned layer preference (the
dense-bus links described below) come before the other dense-component
links, so the bus claims its lanes before local power and signal stubs fill
them. Connections attached to dense components are therefore routed before
unrelated point-to-point nets and cannot lose their escape and bus lanes to
long detours first. After a round leaves connections unrouted,
the router deposits an integer history cost on the grid cells along the
Manhattan corridor between each failed connection's pins and starts another
round from a fresh obstacle map. The next round orders failed connections
first, keeping priority net classes ahead of other classes and then sorting by
failure count, direct pin distance and index. The A* step cost includes the history cost of the entered cell, so
later routes prefer to avoid repeatedly contested corridors. The router keeps
the round with the most routed connections; consecutive rounds without an
improvement stop the loop early after
`--router.autorouter.stagnation_round_limit` rounds (default 2; `0` disables
that early stop; the round cap, time budget and oscillation detection below
remain in control).
`--router.autorouter.negotiation_rounds` sets the round cap (default 4; `1`
disables negotiation). When stagnation stops the loop, `negotiation_stopped`
reports `"stagnation"` with the rounds used and best routed count.
`--router.autorouter.oscillation_detection` (default true) independently
tracks the sorted failed-connection set of every round. When non-improving
rounds repeat the same failed set or alternate between two failed sets for
`--router.autorouter.oscillation_round_limit` matches (default 2; `0`
disables the early stop), negotiation stops early with
`negotiation_stopped: "oscillation"`, a structured `oscillation` object
(`pattern` `repeated` or `alternating`, `round`, `matches`,
`failed_connections`, `rounds_without_improvement`) and a
`negotiation_oscillated` diagnostic. A round that improves the best routed
count resets the pattern, and the stagnation check runs first, so the default
`stagnation_round_limit` of 2 keeps the existing `"stagnation"` stop and
default routing results unchanged. The detector only shortens runs whose
failed set keeps repeating without progress, for example when stagnation is
disabled or set high; set `oscillation_detection` to false or
`oscillation_round_limit` to 0 to disable it.
`--router.autorouter.priority_net_classes` lists net class names, matched
case-insensitively, that are routed before other classes in every round.

`--router.autorouter.present_congestion=true` enables an opt-in, approximate
PathFinder-style present-congestion price for the detailed A*. Each obstacle
map then carries a per-layer, per-cell routed-copper load (`u16`): a routed
trace or via increments the cells of the trace-side clearance footprint used
for the blocked trace map (clearance plus half the class width and the
conservative one-pitch margin); vias use the same trace-side footprint, while
static board copper is not counted. The load surface is allocated only while the option is on (two bytes
per layer-cell per net class; the routing memory estimate includes it).
Present cost is charged only in soft/rip-up searches and only on
foreign-occupied cells (`blocked` value neither `0` nor the searching net), so
own-net copper and open cells stay free; hard search keeps legal-only routing
and never charges present cost. Each foreign cell adds
`present_congestion_weight * min(load, 16)` to the step cost, and a via
transition charges the same for its departing cell. The load is fixed for the
duration of one search, so the octile heuristic stays consistent and the
monotone `(f, g)` heap invariant holds, with saturating non-negative
arithmetic. This is an approximate present-cost negotiation in soft/rip-up
paths, not full per-resource PathFinder: foreign cells are never shared
temporarily and the router never relies on final legalization.

After a round leaves connections unrouted, the corridor history deposit is
joined by overuse feedback: failed-connection corridor cells that carry
foreign routed copper on the connection's class map receive
`present_congestion_history_step` once per cell per round in sorted
deterministic order; own-net copper, hard blocks and board-edge cells are
skipped. Failed-first ordering and best-round/legal-result retention are
unchanged. `present_congestion_weight=0` keeps the feedback while disabling
the present price; `present_congestion_history_step=0` keeps the price with
the original corridor history only. Defaults are off, weight 8 and history
step 0: overuse feedback is disabled unless a positive history step is set,
because it caused the only 247-board geometry change (`0626`) and dominated
the pre-gate dense-bus regression. The GPU hybrid search falls back to the CPU
search while present cost is active
(`soft && present_weight > 0 && !map.present.is_empty()`); coarse G-Cell
guidance stacks with present cost or falls back by the same predicate.

Present congestion is automatically gated off on boards with a structured
crossing dense bus: `present_congestion_dense_bus_gate` matches any connection
assigned to a dense-bus group, a superset of the wide-crossing-bus attach
gate. A gated run uses flag-off maps, search costs and feedback, reports
`present_congestion: false` and `present_congestion_gated: true` (and
`effective_options.present_congestion: false` with the same gated flag), and is
byte-identical to flag-off; on `0496` the flag-on run now reproduces 83/83
Clean Pass with the exact baseline SES, node count and geometry, where the
pre-gate feature regressed to 79/83. The option remains experimental and
default-off: the only 247-board geometry change with the default configuration
is `0473` (+0.2 mm wirelength), and no failure fixture improves. See
[benchmarks](benchmarks.md) and the limitations below.

Before the first round, the router also plans layers for dense-component
buses. Two components with at least eight pins that face each other form a
bus: the connections between their facing rows are ordered along the row, and
two of them cross when they reverse that order. When at least one crossing
exists, the crossing graph is two-coloured so one colour stays on the pad
layer while the other prefers the opposite signal layer as a trunk. A link
between two dense components whose endpoint sits on the far half of its
component from the other component is a wrap and prefers the opposite layer;
a link whose endpoints both sit on the near half (the side facing the other
component) stays on the pad layer, so links that fan out beside a package are
not sent around the back. Long links from a dense component to a non-dense
part of the board (6 mm or more) also prefer the opposite layer. The search
adds 2 to each pad-layer step of a back-preferred connection and 1 to each
back-layer step of a front-preferred connection; via costs still apply, so
short local links stay on the pad layer. Boards without a crossing dense bus
keep the default layer behaviour and routing order.

When a completed round loop still leaves connections unrouted, the router
tries one local window negotiation before optimizing. For each unrouted
connection it ranks foreign routes by distance to the connection's pin
corridor, takes the nearest eight within 2 mm, removes them and re-routes the
window: the failed connection first, then the rest by pin distance, with the
A* search and the existing local rip-up allowed; a connection that fails again
is promoted to the front of the next window round (at most three). A window
round whose promoted order repeats an order already tried in that window stops
early, because identical orders repeat identical deterministic searches. The
window is committed only when every connection in it routes, so the best route
state is never regressed. On `0496` this recovers one more dense-bus link
(81/83).
Boards that route everything in the round loop never enter the repair.

When the round loop and the local window repair still leave at most two
connections open on a board with a crossing dense bus, the router runs a
structured dense-bus repair. It plans ordered lane guides for the group's
pad-layer front links, opposite-layer trunk links and wraps, including
staggered entry-via slots, nested wrap fans and a nested fan for four
facing-row back links, and routes the group in lane order with strict layer
locks, trying both colourings of the crossing pair and several phase orders. A guided link pays a per-cell penalty for leaving its
lane, and the geometric shortcut pass is skipped for guided links so a
shortcut cannot cut across a lane routed later. The repair first re-routes the
group alone; if that cannot close, it re-routes the whole board with the bus
claiming its lanes first and the rest of the board settled around it. Foreign
routes that still clear the new bus keep their exact paths, and the displaced
ones are routed around it. Any that still fail are handed to a recovery pass:
first a local window repair and a soft-path retry keep the committed bus links
as hard obstacles, then an unprotected re-negotiation may move a bus link as
well. A window commits once every member of the group routes, and the whole
repair is rolled back unless the board ends with fewer open connections than
before it started. It is reported as `dense_bus_recovered` and keeps the
finer-grid refinement path. When four facing-row back links share the narrow
channel between two dense rows, the lane planner packs them as a nested fan:
the outer source via drops onto its lane row, the innermost source via moves
into the target row at the previous source column, and the middle lanes dip
under the source-via row and the previous dip before settling on their lane.
The outer lanes turn down left of the lanes inside them. This removes the
source-via fence that used to seal the corridor beside the package, leaving
room for the side-pin escapes and the opposite-side routes. On `0496` the
window repair closes `/LCD_COM3` and `/LCD_SEG7`; the nested fan then lets the
recovery close `/P3`, `/Net-(C1-Pad1)` and the displaced
`/Net-(P4-Pad1)`, and the board ends at 83/83 with clean DRC. The final
layout routes `/Net-(C1-Pad1)` directly under the QFN on B.Cu, while `/P3`
and `/Net-(P4-Pad1)` use the left corridor with vias and `/LCD_SEG13` stays
on its deep source via.

When the baseline configuration above cannot close a window, the router tries
deterministic alternate window configurations for connections still open after
the baseline window repair and, when it ran, the dense-bus repair:
`--router.autorouter.window_repair_alternates` (default false; opt-in) enables
a wider 4 mm window of up to 12 foreign routes, a narrower 1 mm window of up to 6,
foreign-first, reverse-length and corridor-rank orderings, and a bounded exact
enumeration of at most 12 orderings for windows of at most four connections.
All alternate trials of one routing attempt share a deterministic budget of 20
trials divided fairly across configurations; they respect the time budget and
cancellation between trials, use no new solver dependency, and commit through
the same all-or-nothing window gate. On the SMD demo, CONGFLOCK, Issue558 and
`bm06` failure fixtures the variants recovered no additional connections while
adding A* work, so they stay opt-in; boards closed by the baseline repair do not
run alternates, and boards that route everything in the round loop enter no
repair at all.
`routing.window_repair_recovered` and `routing.dense_bus_recovered` report
recovered connections, `routing.window_repair_alternate_recovered` isolates
the alternate contribution, and `routing.window_repair_variants` lists each
configuration with its attempts and recoveries.

The step-cost model uses 10 for an orthogonal step and 14 for a diagonal step.
A via adds `via_cost` (default 80), crossing a foreign net in a soft search
adds `foreign_net_penalty` (default 200), and a failed connection deposits
`history_step` (default 10) across a corridor half-width of
`history_band_pitches` (default 8) grid pitches. Reverse-reachability pruning
stops at `reachability_budget_cells` (default 100000; 0 disables pruning). All
of these are route options and are echoed in requested/effective options.

Within a negotiation round, the pass loop is controlled by named guards.
`--router.autorouter.max_passes` (default 10; `0` removes the ceiling) bounds
passes per round, and `--router.autorouter.max_ripups` (default 200; `0`
removes the cap) bounds rip-up events. `pass_no_progress_limit` (default 1)
ends the round after that many consecutive passes without a newly routed
connection; `pass_no_ripup_limit` (default 1) ends it after passes that neither
ripped up copper nor deferred a parallel-batch conflict. Setting either to 0
disables that heuristic. `pass_no_improvement_limit` (default 0) ends the
round after passes whose routed count does not beat the round's best. With
the pass ceiling removed and the heuristics disabled, the only in-round stops
are completion, a true full-state cycle, the time budget and cancellation.
Cycle detection is enabled by default and compares routes, the sorted pending
set and, when `max_ripups` is finite, the remaining rip-up budget; set
`cycle_detection` to false to disable it. Each round reports its
`end_routed`, `best_routed`, `passes` and `stopped_by` reason through
`routing.rounds`. `keep_best_pass` (default false) returns a round's best pass
instead of its final pass, even if a later rip-up regressed, and the optimizer
uses that retained state. The next negotiation round still starts from a fresh
map with corridor history and failed-first order.

The post-route optimizer runs after the routing passes. A connection with vias
or a route more than 50% longer than its pin-to-pin Manhattan distance is
re-routed against the full map, and a second no-via attempt is made when the
current route has vias. A weighted cost (Manhattan route length plus ten grid
pitches per via) decides whether to accept the candidate. The optimizer stops
when a pass improves the total cost by less than
`--router.optimizer.improvement_threshold` percent or after
`--router.optimizer.max_passes`. The optimizer reuses the winning round's
final obstacle maps for its first pass and rebuilds maps only when a later pass
needs clean copper.

The via penalty is `--router.optimizer.via_penalty_pitches` (default 10) grid
pitches, and the detour cutoff is
`--router.optimizer.detour_threshold_percent` (default 50) percent over the
direct pin distance; `--router.optimizer.no_via_retry` (default true) controls
the extra no-via attempt. `optimizer_candidates`, `optimizer_cost_before` and
`optimizer_cost_after` report the optimization scope and result. The
optimizer runs only when routing ends `completed`: a time-budget partial,
graceful-stop or cancelled snapshot skips it, and route results report
`optimizer_skipped_partial` with `effective_options.optimizer_applied: false`
when optimization was requested but skipped.

With `--router.max_threads` above one (or `0`, the default, for all available
cores), a `rayon` worker pool sized to the worker count evaluates batches of
pending connections with distinct nets against an immutable map snapshot.
Results merge in connection-index order; a candidate that conflicts with copper
accepted earlier in the batch is deferred, then re-searched sequentially
against the settled maps before falling back to the soft (foreign-net) search.
Worker search buffers are reused across batches and rounds, and the same pool
builds per-class obstacle maps in parallel. For a fixed thread count and input
the output is deterministic.

If a multithreaded routing round still leaves connections unrouted, the same
grid is retried once with one worker and the result with more routed
connections is kept; the finer-grid levels below also run single-threaded.
`--router.autorouter.sequential_retry_enabled` (default true) controls that
retry, and `--router.autorouter.refinement_threads` (default 1; 0 uses all
cores) controls refinement workers. This keeps speculative batch conflicts
from turning into a quality loss.

With `--router.fanout.enabled`, SMD pads of components with at least
`--router.fanout.min_pins` unique pins receive a short stub to a via on the
first free ring cell; `fanout_min_distance_cells` and
`fanout_max_distance_cells` bound that window (defaults 2 and 16).
`fanout_candidates` and `fanout_skipped` report considered and skipped pads.

**BGA escape/fanout.** `--router.bga_escape <auto|on|off>` (default `off`,
opt-in)
runs a geometry-only escape planner before the round loop. `src/bga.rs`
groups single-layer SMD pads by component and accepts a group only when the
pads form a regular lattice: at least `bga_escape_min_pads` pads (default
16), at least three rows and three columns whose gaps are uniform integer
multiples of a common square-ish pitch (x/y pitch within 1.5x), at least one
interior pad (so two-row packages and perimeter-only QFN rings are rejected),
at least 25% lattice occupancy and at most a 20% gap deviation; component,
image and net names are never inspected. Each detected array carries its row
and column pitches, centre and per-pad ring index (0 = outermost). `on` forces
the planner for every dense single-layer pad group without the regularity
checks; `off` disables it.

The planner processes arrays in component order and pads by
`(ring, angle, pin)`, so outer-ring pads are served first and each ring sweeps
radially. For a pad, the via offset window is `fanout_min_distance_cells` ..
`max(fanout_max_distance_cells, 1.5 array pitches + 2 cells)` (so an
outer-ring via can clear a nearby keepout band), sorted by
cosine alignment with the radial outward direction and then by distance, so
outer vias land outside the array and inner vias fill the nearest open
interstitial dog-bone sites. A candidate is accepted only after the selected
via definition spans the pad layer and another signal layer, `via_passable`
succeeds on every via layer, the angle policy allows the stub and
`line_clear` confirms the pad-layer stub against the exact class map. Each
accepted trace and via is added to the maps immediately, so later pads and the
main router see the committed escape copper; DFM via-in-pad, pad-touching and
hole-spacing blocks are already rasterized in those maps. Generic `fanout`
skips every pad of a detected array so the two stages never double-escape a
pad. `routing.bga_escape` (and the CLI `bga_escape:` line) reports the mode,
array count, component references, candidates, vias and skipped pads; it is
null when the stage did not run. The stage is a local per-pad escape/fanout
plan: it does not assign signals to layers, plan a joint via field and lane
scheme, or reorder the main connector routing beyond the existing dense-first
ordering.

**Differential pairs.** `src/diff_pair.rs` parses explicit
`rurouting-diff-pairs/1` metadata (never inferred from net names; see
[Usage](usage.md#differential-pair-metadata)) and resolves it against the
board before routing. Width may narrow the pair traces (keeping obstacle maps
conservative) but must stay between the board default width and each net class
width; the declared gap may not exceed the pairwise class clearance, so the
ordinary exact clearance map remains the hard legality gate. Pair members are
assigned their pair trace width and, when routing is enabled, a coupling link
with the pair's target centre spacing `(width_a + width_b) / 2 + gap`.

Leader `a` connections sort before follower `b` connections, and
`next_distinct_batch` keeps a leader and its follower out of the same
speculative parallel batch. When the follower is routed, the leader's already
committed traces form a plan-view `LaneGuide` with `offset` equal to the pair
centre spacing and weight `DIFF_PAIR_GUIDE_WEIGHT` (4): the follower is free
on the grid row at the target distance and pays 4 step-cost units per grid
pitch it deviates, subtracted from no legality rule. Dense-bus lane/via guides
take precedence; an unrouted leader simply leaves the follower unguided. The
guide is not used in pin-only window/dense-bus repairs, and no exact gap check
rejects candidates inside the A*: the exact map enforces clearance, and the
post-route report measures the realized geometry.

After the optimizer and octilinear cleanup, the meander post-pass runs on the
shorter net when the initial length skew exceeds `target_skew` (0 means as
close as the geometry allows; a zero target accepts one board unit). It scans
up to four traces and six longest axis/45-degree segments per trace, tries
increasing bump amplitudes with 45-degree legs (90-degree legs under
`--angle_restriction 90_degree`) and candidate counts, and validates every
candidate polyline against the exact clearance engine
(`drc::shape_is_clear`), the board-edge clearance and outline containment,
capping exact checks at 240 candidates. A legal candidate with residual skew
at or below the target is accepted; otherwise the best residual bump is kept
and reported as `best_effort`, and no legal geometry reports `infeasible`.
`routing.diff_pairs` reports per pair: declared width/gap, class clearance,
effective gap, target pitch, lengths, skew before/after, target and
`skew_ok`, exact same-layer minimum edge gap and `gap_ok`, coupling ratio
(sampled pair length within a 2-pitch band of the partner), meander status,
bumps, added length and rejected candidates. The fields are null when no pair
metadata is supplied. With
`--router.teardrops.enabled`, routed trace endpoints touching a same-net pad
receive a widened stub whose width and length are trace width times
`teardrop_width_ratio` and `teardrop_length_ratio` (defaults 2 and 2), with
optional `teardrop_*_um` minimum/maximum bounds; a stub is accepted only after
an exact clearance check against foreign copper. `teardrops_skipped` reports
rejected candidates.

The grid pitch is adaptive: by default it is the smallest clearance divided by
`adaptive_grid_pitch_divisor` (default 4), clamped between
`adaptive_grid_pitch_min_um` and `adaptive_grid_pitch_max_um` (defaults 25 and
100 um); with no positive clearance the upper bound is used as a fallback. A
grid with more than
`--router.max_grid_cells_per_layer` cells per layer (default four million) is
coarsened automatically. `grid_pitch_reason` reports `explicit`, `adaptive`,
`coarsened`, `fallback` or `refinement`.

When no explicit `--router.grid_pitch_um` is given and all negotiation rounds
leave connections unrouted, `route_board` retries at up to
`--router.autorouter.max_grid_refinements` finer levels (default two);
`grid_refinement_factor` sets the per-level pitch factor (default 2). Each
nominal target is snapped down to a whole
micrometre, and when that nominal target exceeds the cell cap the router
searches upward to the finest whole-micrometre pitch below the current pitch
that still fits `max_grid_cells_per_layer`, so a feasible intermediate level is
not silently skipped; a level whose effective pitch repeats the previous one is
skipped. A finer result replaces the current best only when it routes more
connections. All attempts' A* nodes, passes and GPU map counts are summed, the
winning grid geometry is reported, `grid_refinements` counts accepted levels,
`grid_refinement_attempts` counts levels actually routed and
`grid_refinement_skipped` counts levels with no feasible finer pitch. Explicit
grid pitch disables these finer-grid retries; the same-grid sequential retry
still runs when a multithreaded attempt leaves connections unrouted.

If a completed route, including its refinement levels, still leaves
connections unrouted, the router makes one automatic pad-escape retry. By
default it reroutes the board with the widths of the affected net classes
reduced to 90% (floored by the narrowest class width in the board);
`pad_escape_width_um` sets an absolute escape width instead and may go below
the narrowest class and board default widths for controlled local escapes. It
then widens each trace segment back to the nominal class width wherever the
grid cell remains legal at that width. Only segments that cannot use the
nominal width, such as trapped SMD pad escapes or other locally tight spots,
keep the reduced escape width, so the reduction stays local to the escape.
The retry uses the current angle restriction, via DFM and grid-refinement
options; it skips fanout, teardrops, octilinear style cleanup and the
optimizer, and keeps raw grid points so every segment can be checked cell by
cell. It never enables via-in-pad. The result replaces the previous route only
when it routes more connections; a stop, cancellation or time budget during the
retry determines the final status instead of silently keeping the earlier
snapshot. CLI output adds a `neckdown: N trace(s) keep a reduced pad-escape
width` line and MCP adds an `escape_width_neckdown` diagnostic; the traces
themselves carry their reduced escape widths.

The same-grid sequential retry, finer-grid refinement levels and pad-escape
retry run only after the negotiation rounds finish. If `time_budget_ms`
expires inside those rounds, the router returns the best snapshot before
those fallback stages and reports a `fallback_skipped_time_budget` diagnostic;
raise the budget if they should run. When the pin-escape preflight found
unreachable connections, that diagnostic also reports their count, which the
same-grid negotiation stages cannot reduce; the skipped same-grid retry,
finer-grid refinement and pad-escape neckdown may still recover some.

The default `45_degree` rule above already constructs strictly octilinear new
copper, including partial and stopped snapshots. With
`--router.octilinear_style.enabled` (MCP `octilinear_style_enabled`), an
additional post-route pass rewrites each serialized final route trace into
octilinear segments (horizontal, vertical or 45-degree) wherever a clear one-
or two-segment join exists. It covers completed, time-budget partial and
graceful-stop snapshots; hard cancellation still skips cleanup and writes no
output. `octilinear_max_iterations` bounds simplification passes per trace
(default 3). A deterministic greedy scan
from each corner tries the farthest later polyline point and the candidate
corners for diagonal+straight, straight+diagonal and L-shaped joins, chooses
the lowest octilinear step cost and checks both segments with the grid's
clearance-aware line check. A segment with no clear octilinear join keeps its
original geometry, so the pass never forces an extra staircase. Each accepted
trace is immediately added to every class obstacle map alongside the old
copper, keeping clearance checks conservative for traces rewritten later; the
pass reuses the winning/optimizer map and adds no map build. It can lengthen
traces and, when a 45-degree join needs another corner, add bends, so it is
off by default. The CLI reports
`style: N trace(s) rewritten with octilinear segments` and both CLI and MCP
statistics expose `style_traces`; route results also emit an
`octilinear_cleanup` diagnostic (or `octilinear_skipped_cancelled` on hard
cancellation and `octilinear_skipped_disabled` when the option is off).

Global-best checkpoints use a separate callback fired only when the run's
strict routed-count best improves. The callback is offered from inside a
negotiation round as soon as a pass improves the retained best, as well as at
round boundaries; a regressed pass is never offered to the sink. The optional
MCP/CLI writer serializes that retained copper atomically, can run checkpoint
DRC, applies `checkpoint_interval_ms` as a minimum interval across passes
(including on-best writes), and writes a `<output>.status.json` sidecar;
final or graceful-stop output replaces the last checkpoint and records the
final result round/pass in the sidecar.

`(lock_type position)` is parsed into the placement model, written back by
the SES writer and enforced as a hard fixed part by the opt-in placement
micro-adjustment search (see [Placement micro-adjustment
search](#placement-micro-adjustment-search)); other lock types are ignored.
Placement search is disabled by default and never moves locked or fixed
components.

## Coarse G-Cell corridor guidance

Coarse G-Cell guidance is an opt-in experimental global planner that steers the
detailed A* search with soft corridors. It is disabled by default; options live
under `--router.gcell.*` and MCP `gcell_*` arguments (see [Usage](usage.md)).
When enabled, each `route_board_once` attempt plans once, after the initial
obstacle maps, pin states and initial connection order exist and before the
first negotiation round:

- **Structural and cost gates.** Before any coarse work, planning is skipped
  on boards with at least 8 crossing dense-bus links (`gcell_gate_wide_bus`,
  default true; the same wide-bus model that keeps multi-pin attach pin-only
  on `0496`/`0033`) and on small/easy boards where the connection count is
  below `gcell_min_connections` (default 24) and the fine obstacle grid has
  fewer than `gcell_min_grid_cells` cells (default 3,000,000). Large sparse
  boards such as `0083` and small boards above the connection threshold
  (`0003`, `0005`) still plan. After negotiation, guides are dropped when the
  plan needed more than `gcell_max_plan_iterations` (default 2) iterations, did
  not converge, or exhausted its expansion budget (`0` disables the cost gate).
  Dropped guides leave the detailed rounds baseline; `routing.gcell.skipped_reason`
  and the CLI `gcell: skipped (...)` line report `wide crossing dense bus`,
  `small board with few connections`, `coarse plan ...` or
  `coarse expansion budget exhausted`.
- **Coarse grid and capacity.** The grid covers the board bounding box with an
  adaptive 0.5 mm / 1.0 mm pitch (`gcell_target_cells`, default 20000). The
  pitch grows by 1.5x while the coarse cell count exceeds `gcell_max_cells`
  (default 65536) or a single coarse cell is narrower than the widest active
  net-class track pitch. Per-layer coarse capacity is estimated from the
  initial fine obstacle map of the widest active class as
  `floor(free_cells * p^2 / (G * L))`, scaled by
  `gcell_capacity_scale_permille`, with at least one reference lane in every
  passable cell. Every passable pin state becomes a terminal state and raises
  its cell capacity, so large pads and dense pin rows do not starve endpoints.
  Each mapped connection demands one unit; mixed-width demand weighting is not
  implemented. Plane targets map from the plane shape on their layer.
- **Coarse negotiation.** Deterministic single-threaded A* runs with
  8-direction moves on signal layers, the class via topology (`use_via`),
  10/14 move costs, a bend cost (default 2), a via cost (default 20) and an
  octile heuristic to the target bounding box. Present congestion
  (`gcell_present_weight`, default 60) and history (`gcell_history_weight`,
  default 40) drive up to `gcell_max_iterations` (default 4) PathFinder-style
  sweeps in fixed connection order; the best assignment by
  `(overflow, unrouted, base_cost, iteration)` wins. Deterministic expansion
  budgets (`gcell_max_expansions`, per-connection cap) bound planning;
  exhaustion keeps the best completed snapshot and reports `budget_exhausted`.
- **Corridor handoff.** A coarse path becomes a corridor cell set with layer
  bits plus a `gcell_corridor_dilation` (default 1) near ring. Connections
  whose coarse path spans fewer than `gcell_min_corridor_cells` cells are
  skipped, as are dense-bus/layer-biased links unless `gcell_guide_bus_links`
  is true. The detailed `Searcher` charges a finite per-coarse-cell-entry
  penalty when it enters a cell outside the corridor: off-corridor
  `clamp(round(10 * alpha * G / p_fine), 20, 2000)` (`gcell_off_penalty_factor`,
  default 0.5) and half for the near ring. `gcell_layer_agnostic` (default
  false) matches corridor cells by layer mask; set it to true to match plan-view
  corridor cells on every layer and avoid biasing detailed layer choice. The charge applies to horizontal and
  via relaxations, is non-negative and never changes passability, angle rules,
  via slots or DRC.
- **Precedence and suppression.** Existing lane/via guides win over coarse
  corridors. Guidance is suppressed in soft/rip-up re-routes, window and
  dense-bus repairs (unless `gcell_repair_guidance` is set), the optimizer,
  pad-escape neckdown and placement quick probes; parallel batches reuse the
  per-connection guides. `gcell_max_guided_rounds` (default 0 = every round)
  limits corridor use to the first N negotiation rounds.
- **Diagnostics and gating.** `routing.gcell` (MCP), the `gcell:` CLI line and
  `RouteStats.gcell` report the grid, mapped/corridor/skipped counts,
  iterations, overflow, convergence, budget state and emitted penalties. With
  `gcell_enabled=false` the planner is not called and routing output - SES
  traces, vias, DRC, nodes, passes and all existing statistics and option
  fields - is identical to a build without G-Cell; only the additive
  `routing.gcell: null` and `gcell_*` option echo fields are new. Gating is
  validation-only: the feature stays off by default and is intended for
  explicit A/B runs or as a portfolio variant, because a corridor can change
  detailed rip-up trajectories and is not guaranteed non-regressing on every
  board.

## GPU obstacle rasterization

The `gpu` Cargo feature is enabled by default and adds a `wgpu` 31 + WGSL
compute path for clearance-aware obstacle maps. The default build uses an
`auto` GPU map policy: the first `gpu_min_builds` (default 8) map builds of a
route run on the CPU, and later rebuilds attempt the GPU only when the map has
between `gpu_auto_min_elements` and `gpu_auto_max_elements` layer-cells
(defaults 1000000 and 20000000, with the upper bound also capped by
`gpu_max_elements`). This keeps single-build boards from paying per-process GPU
initialization and limits GPU work to rebuild-heavy boards in the
measured-favorable size window. Build counts accumulate across every map build
of the top-level route, including repair trials, optimizer rebuilds, sequential
retry, refinement and pad-escape neckdown. `--router.gpu.policy always` (MCP
`gpu_policy: always`) restores the unconditional attempt for A/B comparison;
`off` or `--router.gpu.enabled=false` (MCP `gpu_enabled: false`) never uses the
GPU. `cargo build --release --no-default-features` produces a CPU-only binary
without `wgpu`/`pollster`.

The GPU path enumerates Vulkan and DX12 adapters, ignores CPU/software
adapters, requires `SHADER_INT64` and enough storage-buffer capacity, prefers
discrete GPUs and prefers Vulkan among equally ranked devices. Linux therefore
needs the NVIDIA driver and Vulkan ICD plus the Vulkan loader (`libvulkan1`);
slim containers also need the GLVND runtime (`libegl1`) for the NVIDIA ICD to
load. Windows uses the
NVIDIA Vulkan driver; the DX12 backend is selected only when that adapter
exposes `SHADER_INT64` (otherwise execution falls back to CPU). macOS and
other platforms without a Vulkan or DX12 adapter selection also fall back to
the CPU in the default GPU-enabled build.
`--router.gpu.adapter` (default `auto`) restricts selection to adapter-name
substrings, and `--router.gpu.backend` selects `auto`, `vulkan` or `dx12`.

The CPU encoder and GPU kernels share the same inflation and phase semantics.
The CPU turns each outline edge, circle, polygon, path segment and per-layer
operation into 8x8-cell tiles; `src/gpu.wgsl` tests cell centers with exact
signed 64-bit integer predicates, including a 128-bit product comparison for
point-to-segment distances, and merges edge, hard-block, pad and existing-copper
marks with atomics in the original phase order. No floating-point geometry is
used. Planes with preserve semantics are applied on the CPU after download, and
the resulting blocked and via-blocked values match the CPU rasterizer cell for
cell. A feature-gated unit test builds a synthetic multi-layer, multi-class
board with circles, polygons, paths, keepouts, pads, traces, vias and planes
and compares every cell for both `plane_as_obstacle` modes.

The GPU path falls back to CPU when the feature is absent, no hardware adapter
with `SHADER_INT64` is found, limits are exceeded, coordinates leave the
±2^29 board-unit safe range, a map target exceeds `gpu_max_elements` (default
40M layer-cells) or `gpu_max_tiles` (default 4M tiles), or an inflation is
negative. Under the `auto` policy, early builds and maps outside
`gpu_auto_min_elements..gpu_auto_max_elements` are kept on the CPU by design;
these are policy skips, not fallbacks. `--router.gpu.min_builds 0` and
`--router.gpu.auto_min_elements`/`--router.gpu.auto_max_elements` override the
policy window for experiments, and `always` bypasses the window entirely (the
hard limits above still apply). Requesting the GPU path without rasterization
prints a CLI note with the policy or fallback reason and reports zero GPU maps.
CLI output adds `gpu: N obstacle map(s) rasterized`; MCP route results include
`gpu_maps`, and `effective_options` reports `gpu_enabled`, the effective
`gpu_policy`, `gpu_min_builds`, the auto window fields, `gpu_used`,
`gpu_attempted`, the selected adapter/backend/device/driver, a
`gpu_fallback_reason` for a failed GPU attempt, and `gpu_policy_skips` /
`gpu_policy_reason` for builds kept on the CPU by the auto policy. `gpu_used`
means at least one map build rasterized on the GPU (including intermediate
repair/round rebuilds), while `routing.gpu_maps` and the CLI `gpu:` count the
maps retained in the reported result. Diagnostics
record each actual fallback (`gpu_fallback`), the adapter on success
(`gpu_adapter`) and intentional CPU use (`gpu_policy_skipped`); `GET /health`
reports the last actual GPU attempt or failure plus
`retained_jobs`/`max_retained_jobs` and config-size limits. The signed
±2^29 board-unit range remains a fixed safety invariant.

By default base map rasterization and the gated GPU hybrid search below run on
the GPU; A*, rip-up/reroute, optimization, DRC and SES writing remain exact CPU
code. The GPU hybrid search moves only the A* cost-field computation to the GPU
and prunes the continuing CPU A* with the exact field bound, keeping the CPU
search as the exact fallback and validator. The feature needs no CUDA toolkit;
one adapter is selected per route and work is not split across multiple GPUs.
It is compile-checked for
`x86_64-pc-windows-msvc` and `x86_64-unknown-linux-musl`; runtime validation
used Linux Vulkan on the RTX 2060 host.

## GPU hybrid search

GPU hybrid search is the default-on Stage 2 path for expensive A* searches,
gated by `--router.gpu.search_policy` (MCP `gpu_search_policy`): `auto`
(default), `always` or `off`. `auto` enables the GPU field only on boards with
at least 2,500,000 grid layer-cells (`grid.cells() * layers`) or 40
connections, so small boards skip it before engine initialization; `always`
attempts every search above `gpu_search_min_nodes`; `off` disables it. The
master switch `--router.gpu.search_enabled` (MCP `gpu_search_enabled`) defaults
to true: `false` forces off, and an explicit `true` without a search policy
keeps the legacy meaning `always`; contradictory explicit pairs
(`search_enabled=false` with `auto`/`always`, or `search_enabled=true` with
`off`) are rejected by CLI/MCP validation. The search also requires a build
with the `gpu` feature and GPU map rasterization enabled (`gpu_enabled=true`, a
policy other than `off`). A search first runs normal CPU A* and can switch to
the GPU field once it has expanded `gpu_search_min_nodes` nodes (default
400000). The threshold counts CPU pops, so short searches, and failed searches
that reachability pruning already decides on the CPU, finish without touching
the GPU; on an `auto`-skipped board no `wgpu` search resources are initialized.
The first attempt pays one-time engine and shader initialization, which is why
`auto` gates small boards; `gpu_search_min_nodes` (0 exercises small boards
and tests) tunes when searches offload, and the benchmark sweep keeps it at
400000 because higher thresholds lose most of the node savings.
`--router.gpu.search_mode` (MCP `gpu_search_mode`) selects `prune` (default)
or `path` (experimental). With `auto`, every board that does not pass the gate
is skipped; explicit `always` (including the legacy `search_enabled=true`)
reproduces the pre-policy behavior. Path mode stays experimental under every
policy.

### Prune mode (default)

`src/gpu_search.rs` computes an exact reverse cost-to-go field of the search
graph on the same `wgpu` device used for obstacle-map rasterization
(`src/gpu_search.wgsl`). The field models the CPU graph's hard/soft
passability, 10/14 step costs, the 45/90-degree diagonal rule and corner-cut
rule, via links, layer penalty, history cost, foreign-net penalty and
`forbid_vias`, and the exact source and target sets (including attach sources
and blocked sources in soft mode). The hand-off returns the field plus the
optimal cost bound `C = min dist[source]`; when the target component is
exhausted without reaching any source, the bound is unreachable and the
hand-off returns `NotFound`, which matches CPU A* failing the search. The
continuing CPU A* keeps its heap, octile heuristic, parent pointers and
relaxation order, and prunes any pop or relaxation with
`g + dist[state] > C` (an unreached state is pruned). Every state on an
optimal path has `g + dist <= C`, so pruning never removes an optimal route,
and because tie order is the CPU's, the resulting route matches the unpruned
CPU search. This removes the tie-break-driven route changes of path
extraction. The bound is host-checked against the read-back field before
pruning; a mismatch or readback failure falls back to CPU A*. A global step or
time budget still bounds the pruned CPU A*; pruning can finish within
`max_steps` where unpruned CPU A* would run out of steps because it enqueues
fewer states, so `max_steps`-limited flag-on and flag-off routes can differ
at the boundary.

### Path mode (experimental)

`gpu_search_mode=path` extracts a complete path from the field in a fixed
direction/via order and re-validates every transition against the CPU rules
(`path_cost`) before accepting it. The path is optimal for that search, but
the fixed tie order can differ from CPU A*; measured paired runs changed
negotiation passes and route cost (see
[benchmarks](benchmarks.md#gpu-hybrid-search)).

Every unsupported or inconclusive case falls back to the CPU A* loop, which
keeps its heap and state and continues normally: plane targets
(`plane_targets`), lane and via guides (`lane_guide`, `via_guide`), coarse
G-Cell guidance (`coarse_guidance`, detected from `Searcher::coarse`), PathFinder present-congestion costs
(`present_congestion`, detected from `Searcher::present_congestion_active`), zero-cost vias (`zero_cost_via`), empty or oversized
grids (`empty_grid`, `too_large` above 16M layer-cells, `too_many_layers`
above 31), shape mismatches (`map_shape`, `history_shape`), missing or
unsupported devices (`device_unavailable`, `engine_init_failed`), a frontier
overflow (`overflow`), a field that does not converge (`unresolved`), a cost
that reaches the saturation sentinel (`cost_overflow`), exceeded GPU work
budget (`budget`), a path or bound that fails validation (`path_invalid`),
device/readback failures (`device_error`) and cancellation (`cancelled`).
Each search records its first fallback reason once in `gpu_search.reasons`; a
search that falls back and later succeeds on the CPU still reports `fallbacks`
and that reason. When GPU search is effectively disabled,
`enabled` is false and `reasons` explains why with one of:
`gpu_feature_missing` (built without `gpu`), `gpu_disabled`
(`gpu_enabled=false`), `gpu_policy_off` (`gpu_policy=off`) or `auto_skipped`
(the `auto` board gate excluded it); `gpu_search_disabled` remains as a
defensive fallback. An `auto` skip is reported in `reasons` but is not a
fallback and does not increment `fallbacks`. The reason priority is feature,
then `gpu_enabled`, then GPU map policy, then the `auto` gate. The gate is
evaluated per route attempt/grid: when a route tries several refinement or
retry grid levels, coarse levels below the threshold are skipped
(`auto_skipped`) while larger levels attempt the field, so merged
`routing.gpu_search` stats can report `auto_skipped` in `reasons` together
with `enabled=true` and attempts (for example `0024` and D3-B `0004`);
routing and SES are unaffected and the skipped levels simply do less GPU
work. With G-Cell enabled, most guided searches fall back
(`coarse_guidance`) while unguided searches can still prune; with
`present_congestion` enabled, soft searches fall back (`present_congestion`)
while hard searches still prune. On `0473` with G-Cell, present congestion and
GPU search all enabled, 102 of 164 attempts fell back and 53 pruned, with SES
identical to the CPU run; on `0546` with present congestion, 6 of 669 attempts
fell back and 655 pruned.

`routing.gpu_search` reports `enabled`, `policy`, `searches`, `fields`,
`pruned`, `routes`, `uploads`, `fallbacks`, `ms` and per-reason `reasons`
counts. `enabled` is true only when the resolved policy created a search
runtime (an eligible `auto` board, or `always`, with the `gpu` feature and GPU
map rasterization enabled); `policy` is the resolved policy (`auto`, `always`
or `off`). `fields` counts completed exact fields (a route bound in prune mode, an
extracted path or proven unreachable in path mode); `pruned` counts prune-mode
hand-offs whose bound was given to CPU A* (a hand-off count: the search can
still end without a route under a step or time budget); `routes` counts paths
returned by path extraction or an overlap shortcut; `uploads` counts map
snapshot and history uploads. `routing.nodes` and `search_steps` still count
CPU pops only (pruned pops are counted before the prune check), so GPU field
work appears in `gpu_search`, not `nodes`. `max_steps` caps CPU pops; GPU work
is separately bounded by four times the remaining CPU step budget
(`remaining_steps * 4` frontier entries), because a frontier entry and a CPU
pop are different units. Exceeding it falls back with reason `budget`, and CPU
A* continues with its original remaining step budget. The CLI prints one
`gpu search: enabled=..., policy=..., mode=..., N attempt(s), F field(s),
P prune(s), R path(s), U upload(s), B fallback(s), T ms reasons [...]` line
when GPU search has attempts, is effectively enabled under a non-`auto`
policy, or records an unavailable reason. The default `auto` policy stays
quiet when it skipped the board or made no attempt, so default runs of small
boards print no GPU search line.

The search engine is process-wide per device selection (`backend` +
`adapter`), created lazily on the first GPU attempt and reused by later
attempts, refinement levels and sequential retries. It keeps the compiled
pipelines, a cache of up to three class map snapshots keyed by `MapSet`
snapshot id/version, and work buffers sized for the largest state space seen
(up to 16M layer-cells, resident for the process). A GPU attempt holds the
engine mutex while it dispatches and reads back the field, so concurrent
workers and concurrent routes on one server serialize their GPU fields; CPU
A* before and after the attempt is not blocked. Map-snapshot and history
uploads are counted in `uploads` and skipped while the snapshot id/version and
history values are unchanged; `MapSet::clone` (repair, trial and soft-retry
maps) assigns a new snapshot id, so those maps re-upload.
`memory_estimate_bytes` includes a `gpu_search` breakdown for the work
buffers, up to three class map snapshots, history, the prune field held per
active worker in prune mode (4 bytes per layer-cell per worker) and an
auxiliary margin when GPU search is enabled and the GPU stays eligible (for
`auto`, the board must pass the size/density gate); it is a preflight
estimate, not an enforced limit, and excludes one-time pipeline/shader memory. `gpu_search.ms` is wall-clock time in GPU attempts; it
includes one-time engine initialization and shader compilation on the first
attempt and any wait on the engine mutex, so it is diagnostic rather than
deterministic work.

## Design-rule checking

`src/drc.rs` checks different-net pads, traces and vias on each layer with
exact shape distances. A sweep line keeps the candidate set small. It also
checks copper against the board outline using the configured copper-to-edge
clearance, and checks the configured via DFM rules: same-net SMD via-in-pad
and touching-pad violations, every via pair's hole-to-hole spacing (including
same-net pairs) and via-hole to foreign-copper clearance. Fixed-input via DFM
findings are reported separately according to `via_dfm_fixed_copper`; both
blocking `violations` and `fixed_input_violations` use the same JSON entry
shape. Fixed-input findings that involve a net class listed in
`ignore_net_classes` are reported in `ignored_class_violations`; new-copper
findings against ignored copper remain blocking. The result is a JSON
document with the layer, nets, item types,
position and required clearance, pad `component`/`pin` references and
`same_footprint`/`placement_fixable` classification flags for pad pairs,
`class`/`class2` net-class names, plus
diagnostics, fixed-copper counts and the DRC effective options when returned
by the CLI or MCP tool. Blocking violations split into
`new_copper_violations` and `fixed_input_clearance_violations`; fixed-input
pad-pair findings further split into `same_footprint_violations` and
`placement_fixable_violations`, so a route that adds no new copper DRC is not
conflated with the fixed input's own placement defects. The hard-gate and
profile issue messages also report remaining "other" findings (for example
board-edge clearance) so the intra-footprint and placement-fixable counts
reconcile with the total.

Routing-intent physical nets (`pourNets`, `fixedObstacleNets`, and always
`__ROUTING_NO_NET_OBSTACLES__`) override that ignored-class scoping: their
fixed-input findings stay in real blocking `violations` even when their class
is also listed in `ignore_net_classes`. Ignored classes without an intent role
still move to `ignored_class_violations`.

Pad-pair clearance honors a class-local typed rule such as
`(clearance 0.2 (type smd_smd))` for same-class SMD-SMD pads; different net
classes keep their class-to-class clearance. A positive clearance is a
minimum: a gap exactly equal to the required clearance is legal, while shape
overlap or touching at zero clearance is still a violation. This keeps
datasheet-pitch pads that sit exactly on a clearance floor from being reported
as errors; it is also why the geometry checks compare strict `<` for positive
clearance rather than `<=`.

Pads that intentionally sit on or near the board outline are reported as edge
clearance violations, as they are in a full DRC. Pass
`--router.copper_to_edge_clearance_um=0` to disable the edge check.

## SES output

`src/ses.rs` writes the placement, the used via padstacks and one
`network_out` net entry with `wire` paths and `via` entries. Existing protected
copper carries `(type protect)`; newly routed copper does not. Coordinates and
widths are in board units, using the resolution of the input file. The same
module also parses that grammar: `session`, `base_design`, placement
components and places (including `lock_type position`), both resolution
scopes, `parser`, `library_out` padstacks and `network_out` wires/vias with
quoted names and protect markers. SES units are converted to board units
physically from the declared resolution; identical resolutions scale by one.

## Independent SES verification

`src/verify.rs` implements the independent check behind CLI
`--verify_ses`/`--ses` and MCP `route.verify_ses`/`drc.ses`/`drc.ses_text`. It
is on by default for routed runs (`verify_ses=auto`): MCP `route` reports the
result and requires it to pass, `-drc`/`--ses_report` report and gate on clean
DRC, and a bare CLI `-do` route verifies silently and fails only when
verification itself fails. `--verify_ses false`/`never` disables it;
`true`/`always` forces routing and reporting and gates on clean DRC.
It reloads the original design from its source, re-parses the serialized SES
and reconstructs the placement-adjusted board by applying the SES placement
with the same pose/pad transform as placement search. The SES placement is
compared with the in-memory post-placement board, so placement-search moves
are legal when they round-trip and are reported as mismatches when they do
not; side flips are reported and not reconstructed.

Fixed and routed copper are separated by matching SES wires and vias
one-to-one to the reloaded board's existing copper by net, layer, width and
points (wires) or net, padstack and center (vias). An exact match including the
protect marker is tried first; a geometry-only match then detects protect
drift without double-counting. Matched entries stay in the board's fixed
copper and are excluded from the routed arrays, so the exact DRC engine sees
pre-existing copper once even when it is unprotected. Unmatched fixed copper is
reported as missing or changed, unmatched SES copper is passed to DRC as newly
routed copper, and protect markers, padstack shapes, resolution, `base_design`
and placement are checked as structured mismatches.

The verifier runs `drc::check_board_with_options` with the same resolved
`RouteConfig` as the route (copper-to-edge, DFM, via drill mapping,
fixed-copper map, ignored classes and routing intent) and scopes ignored
classes the same way. It then compares the full violation multisets for
`violations`, `fixed_input_violations` and `ignored_class_violations`, the
category counts, `items_checked` and `fixed_input_dfm_findings` with the
in-memory DRC report. The geometry engine is the shared exact `src/drc.rs`
implementation, not a second DRC engine; independence comes from reloading
the design and re-parsing the SES instead of reusing routing state. Standalone
`--ses` verification has no in-memory route to compare and reports the
structural and exact DRC checks only. The cost is the design reload, SES
re-parse, comparison and a second exact DRC pass, not routing: on the release
build standalone verification CPU is 0-13 ms across the D2, D3-A, D3-B, D3-C
`0473` and `0496` samples (about 13 ms for `0473` and 10 ms for the `0496` fan
SES); route-time auto-vs-never CPU deltas were within scheduler noise (-0.14 s
to +12 ms), and default verification never changes emitted SES bytes or
pure-route stdout/exit status. The report schema is `rurouting-ses-verification/1`; see
[Usage](usage.md#independent-ses-verification) for the CLI and MCP surface.

## Placement micro-adjustment search

`src/placement.rs` implements the opt-in search behind
`--router.placement.enabled`. It is a refinement of the *existing* placement,
not a global placer: it never changes sides, uses translations only unless
rotations are explicitly requested, caps every component's displacement from
its original position, and accepts at most one component move per greedy
round. The default two rounds therefore move at most two components.

The immovable set is resolved first: DSN placements with
`(lock_type position)`, KiCad footprints with `(locked yes)` imported from a
supplemental `.kicad_pcb`, and references listed in `fixed_components`.
Automatic mode additionally leaves components with more than
`max_movable_pins` pins in place (default 40) unless they are named in
`movable_components`; an explicit allowlist is the opt-in for large parts.
Components with no routed pads, no nets, or nets that already carry fixed
traces/vias are skipped. Locked and configured fixed references always win
over the movable list. The report lists fixed, locked, configured and movable
references, plus skipped references with their reasons.

Candidate poses are translations on the `step_um` lattice inside `radius_um`,
optionally combined with rotation offsets. They are ranked by the change in
net half-perimeter wirelength; components touching connections left unrouted
by the baseline route are tried first. Per component, at most two legal
candidates are retained, and a round shortlists at most `max_candidates` moves
across components. Legality is a hard gate before routing: pad bounding boxes
must stay inside the outer outline with the copper-to-edge clearance, and moved
pads must satisfy the clearance matrix and per-pad local clearances against
other pads, keepouts, fixed traces and fixed vias, plus same-net physical
non-overlap between different components. Pad-pair checks take the larger of the
modeled clearance and the net-class/default floor, so a DSN `smd_smd` exception
smaller than the net-class clearance cannot produce a KiCad-visible clearance
error. The modeled clearance uses the same class-local typed rule as DRC.
Footprint keepouts are not associated
with a movable component and remain fixed; a move that would overlap a keepout
is rejected by the legality gate, so components whose image keepout overlaps
their pads stay in place. Since existing copper is never moved,
components whose nets already own traces or vias are skipped.

The baseline is routed first with the full options. In `quick` mode (default),
candidate probes use one negotiation round, no refinement, no sequential
retry, no optimizer and at most four passes; after the greedy rounds the
selected placement is routed once with the full options. In `full` mode every
candidate uses the full options and the accepted candidate's route is reused.
Candidate probes suppress progress and snapshot callbacks while sharing the
job's deadline, cancellation and stop flags. Each candidate replaces the
current best only when its lexicographic score improves:
`(unrouted, DRC violations, cost, displacement)` for full evaluation and
`(unrouted, cost, displacement)` for quick probes, where `cost` is Euclidean
routed wirelength plus 2 mm per via. The via cost keeps a small wirelength
gain from paying for extra vias while still allowing a large improvement to
use one. Probe metrics use the same Euclidean length definition as KiCad's
track-length metric.
The final full route is compared against the baseline full route and the
original placement/routing is kept unless the objective strictly improves.
The original placement therefore cannot regress on unrouted connections,
router DRC or weighted routed cost. The candidate stage has an optional
`time_budget_ms`; the enclosing MCP job budget still applies, and an
interrupted final route falls back to the baseline. Checkpointing is rejected
with placement search because live SES snapshots are written against the
original placement.

`adjusted_dsn` and `adjusted_pcb` patch only moved placements in the original
text; unchanged placements and all other bytes are preserved. The DSN writer
updates the `(place ...)` coordinates/rotation in user units. The KiCad writer
updates each moved footprint's direct `(at x y rot)`; back-side DSN rotations
convert to KiCad footprint rotations as `180 - rotation`. The report records
the effective options, baseline/final metrics, moved components, every
route-evaluated trial, screening counts, displacement, timing and fallback
state.


## Portfolio racing (auto by default)

`src/portfolio.rs` implements the portfolio driver behind
`--router.portfolio.enabled` (default `true` with the `auto` policy). It wraps
a normal route in a deterministic, sequential race over a fixed ordered list of
`RouterOptions` variants. The registry currently holds `baseline` (configured
options with the opt-in G-Cell corridor planner disabled) and `gcell` (the same
options with G-Cell corridor guidance enabled); a later `PathFinder` variant is
registered by adding its enum arm and option transformation.
`--router.portfolio.variants` selects and orders the list and must start with
`baseline`; `--router.portfolio.max_variants` truncates it deterministically to
1-8 entries and records the truncation as `variants_truncated`. The baseline is
always index 0 and remains the fallback the other variants must beat.

### Auto policy

`--router.portfolio.enabled` accepts `true`, `false` or `auto`; `true` and
`auto` both enable racing, and `--router.portfolio.auto <true|false>` selects
the policy (`true` by default). With auto policy the baseline always runs
first, and the driver decides whether to launch a later `gcell` variant from
baseline evidence that is structural on purpose: connections, pads, fine-grid
area (`grid_width * grid_height`), passes and dense-bus crossing links. It does
not use reported A* node counts, because GPU hybrid search prunes searches and
changes that count without changing routes; the same boards are therefore
selected with GPU search off or on.

Auto skips the `gcell` variant and records the first reason in
`routing.portfolio.auto_skip_reason` (counting skips in `variants_skipped`) when
baseline evidence says the board is easy, unsafe or too costly:

- **wide crossing dense bus**: `dense_bus_crossing_links >= 8`, the same
  `WIDE_CROSSING_BUS_LINKS` threshold used by multi-pin attach and by the
  shared G-Cell structural gate.
- **small board with few connections**: `connections < 24` and fine-grid cells
  `< 3,000,000`, the shared G-Cell small-board gate, unless baseline needed at
  least 15 passes. Deep baseline negotiation proves a small board is hard
  rather than easy; for that candidate auto lifts the shared small-board
  thresholds (`min_connections = 0`, `min_grid_cells = 0`) while keeping the
  wide-bus and coarse-plan cost gates. Single-pass small
  boards stay on baseline because their weighted-cost deltas are tie-break
  noise and the second route barely pays for itself.
- **connections above 100**, **pad count at least 250** and **over-worked
  medium boards** (`connections >= 24`, `passes >= 10`, fine-grid cells
  `< 3,000,000`): full-base sweeps showed large via increases, extra passes or
  doubled wall time, or high-fanout boards where the coarse plan competes with
  fanout.
- **large board with excessive baseline passes**: `passes >= 20` on a grid of
  at least 3,000,000 cells (the 0496 shape). A second full route there costs
  minutes, so auto leaves it on baseline even if its crossing count changes.

Auto's skip gates do not override an explicit opt-in: when the configured
options already enable G-Cell (`gcell_enabled=true`), the G-Cell candidate
always runs after the baseline (standalone G-Cell without the race requires
`portfolio_enabled=false`).

`--router.portfolio.auto=false` with racing enabled is the **always** mode:
every selected variant runs and the champion is chosen by score. With racing
disabled (`--router.portfolio.enabled=false`) the single-route code path is
used and output is unchanged apart from the options echo. The resolved policy
is reported as `requested_options.portfolio_policy` (`off`, `auto` or
`always`), and `routing.portfolio.auto_mode` plus `auto_skip_reason` describe
the auto decision.

Each variant runs through the same single-route path as a standalone call,
including same-grid sequential retry, adaptive refinement, pad-escape neckdown
and the optimizer. Before each variant the thread-local GPU map-policy state is
reset, and after it the variant's `GpuStatus` is aggregated exactly like a
standalone route, so `auto`, `always` and `off` GPU policies and map-build
counters behave the same as when the variant runs alone. Variants run
sequentially on the calling thread: the configured thread budget is not
multiplied, only one obstacle-map set and worker-search pool are live at a
time, and no nested pools are created. The preflight memory estimate therefore
does not multiply maps or search buffers; it reserves one retained result per
extra selected variant for champion copper kept while the next candidate runs.

Non-winning candidates run under `RouteControl::for_probe()`: they share the
real deadline, cancellation and stop flags but emit no progress, round or
snapshot callbacks. The champion is chosen after all eligible candidates finish
by the score `(routed descending, repair_recovered ascending, route_cost
ascending, variant_index ascending)`, never by elapsed time. `route_cost` is
the sum of Manhattan trace lengths of the final copper (including fanout and
teardrop traces) plus the via count times the base grid pitch multiplied by
`optimizer_via_penalty_pitches`; the same base via penalty is used for every
variant, so a variant that changed the grid pitch would need cost normalisation
before direct comparison. `repair_recovered` counts connections recovered only
by last-mile window or dense-bus repair.

Only completed variants are eligible, and the baseline always runs first. If a
later variant is cut short by the deadline, graceful stop or cancellation, the
race stops, the best completed champion is returned, and the result reports the
stop status with `routing.portfolio.stop_reason` and `champion_completed:
true`; if the baseline itself is interrupted, its partial result and status are
preserved. This matches the single-route refinement and neckdown path, which
also returns the stop status while retaining the best completed state, and it
keeps hard cancellation no-output. Reaching `max_variants` with every selected
variant completed is a normal completed race. Selection is deterministic for a
fixed input, option set, thread count and non-binding budget; as with the
single-route partial path, which work finishes before a binding wall-clock
deadline can depend on machine speed.

Only the champion is reported through the real control: its round summaries are
replayed through the round-progress callback, one terminal routing progress
event is emitted, and one final `RouteSnapshot` of the champion copper is
offered to the checkpoint sink. Non-winners never write checkpoints or
progress, so checkpoints contain only the champion; on long boards the
checkpoint sink therefore receives no live-best snapshot until the whole race
ends. Selection uses routed connections, repair recoveries and weighted route
cost, not DRC: routing legality is unchanged (G-Cell guidance is a soft
penalty) and DRC remains a post-route check. Placement quick probes disable
portfolio racing; full placement routes with the option enabled race normally,
and checkpointing with placement remains rejected. Top-level route statistics
(`routed`, `nodes`, `passes`, `gpu_maps`, optimizer counters, `rounds`,
`gcell`) describe the champion; per-variant outcomes and summed work live in
`routing.portfolio`.
Per-variant `gpu_search_*` counters and `total_gpu_search_*` totals record GPU
hybrid-search work; the top-level `routing.gpu_search` object remains the
champion's, and `gpu_search_ms` is diagnostic only and never used for
selection.

Selection assumes each variant's router-reported result is physically
connected and DRC-clean: it compares the router's own `routed`,
`repair_recovered` and weighted `route_cost`, and does not rerun connectivity
or DRC on the emitted SES. A router defect that reports a connection routed
while emitting empty or disconnected copper is therefore invisible to the
comparison; fix such defects at their source and validate enabled runs with
post-route DRC/connectivity checks. The G-Cell optimizer single-cell guard is
an example: without it, the D3-B `0003_sensorboard_DiffIR` G-Cell candidate
reported 32/32 routed at a lower weighted cost but left one net disconnected.

## Prior art

The batch pipeline follows Freerouting. The negotiated-congestion loop with
per-cell history cost and failed-first ordering adapts the PathFinder-style
loop from [ecto/vcad#357](https://github.com/ecto/vcad/pull/357) and
McMurchie/Ebeling's PathFinder formulation (FPGA 1995); deterministic search
step caps and stagnation guards follow Freerouting's upstream work
([#1340](https://github.com/freerouting/freerouting/pull/1340),
[#1352](https://github.com/freerouting/freerouting/pull/1352),
[#1335](https://github.com/freerouting/freerouting/pull/1335)). The follow-up
algorithm pass adopts bounded reverse reachability pruning (classic
bidirectional maze-search pruning), deterministic route-state cycle detection
and no-ripup early termination (informed by Freerouting's rip-up costs,
rip-up memory and board-history stagnation logic in the local reference
checkout), and two adaptive finer-grid retries (multi-resolution grid routing)
but implements them directly in this integer grid model rather than porting
code. Gridless topological routers such as Topor and pcb-rnd use different
search structures and were reviewed but not ported.

[KRT's](https://github.com/drandyhaas/KiCadRoutingTools) finer-grid-rung,
history-congestion and last-mile notes, and
[OrthoRoute's](https://github.com/bbenchoff/OrthoRoute) adaptive parameter
study were also reviewed as design references for the two-level refinement,
the parallel-conflict re-search and the four-round negotiation cap. Those
ideas are implemented independently here; no external router source is
vendored.

Placement micro-adjustment follows prior work rather than introducing a new
placement algorithm. [TraceMaker's placement
closure](https://github.com/DingoOz/TraceMaker/blob/a094810f37f86bfaffc489b730796ae2a684fff9/docs/how-to/placement-closure.md)
routes first, then tries bounded moves of unlocked parts with the router as the
judge; [KiCadRoutingTools](https://github.com/drandyhaas/KiCadRoutingTools)
uses a route → diagnose → move → re-route loop with a maximum displacement and
locked parts; [kicad-tools](https://github.com/rjwalters/kicad-tools/blob/main/docs/guides/placement-optimization.md)
warms placement optimization from the current layout and has a route-check
acceptance path. [KiCad Autoplacer](https://github.com/ivarhak/Kicad-Autoplacer)
and commercial tools such as Eremex TopoR, Pulsonix, Allegro and Altium put
pre-placed/locked parts, keepouts and orientation constraints in the
placement problem. The router-in-the-loop search here uses a bounded local
move set, explicit fixed lists, a literal legalization gate and the existing
grid router as fitness; the trial log and D* datasets are our validation
protocol, since PCBWorld itself fixes placement and publishes no placement
baseline. The general idea also mirrors detailed/ECO placement and macro
legalization in VLSI, adapted to PCB clearances and a KiCad-native flow.

## Limitations

- No geometric push-and-shove: conflicts are resolved by rip-up/reroute and
  the optimizer re-routes or straightens candidates. Generic `fanout` uses a
  heuristic ring search; the optional geometry-based `bga_escape` stage adds
  radial outer-ring-first per-pad escape/fanout for detected BGA-like arrays,
  but there is still no joint BGA via-field/layer-assignment planner and no
  non-axis-aligned (rotated) array detection. Teardrops are widened straight
  stubs rather than tapered polygons.
- Differential pairs are not routed as one simultaneous coupled object. With
  explicit `rurouting-diff-pairs/1` metadata, pair width, leader-first
  ordering and a soft follower distance-band guide are enforced on top of the
  ordinary single-net A*, and the shorter net is equalized by a DRC-checked
  meander post-pass; the declared gap may not exceed the pairwise class
  clearance, the declared width may not exceed the class widths, and
  multi-pin or strongly asymmetric pairs may end with residual skew or a low
  coupling ratio that the report exposes rather than hides.
- No routing from an initial `.ses` session; `.ses` is accepted only as
  verification input. The verifier shares the exact `src/drc.rs` geometry
  engine and does not implement a second DRC. It expects `library_out` to match
  the design's via padstacks, reports placement side flips without
  reconstructing them, and in `--ses` mode treats a changed fixed-copper entry
  as copper the session adds to the original board (reported as a mismatch as
  well). Because it applies the route's resolved DFM defaults, dense via fields
  can produce via-hole clearance findings (for example the 0.4.0 `0496` SES at
  the default 250 um hole clearance) that KiCad's default DRC does not; that is
  a DFM policy difference, not SES drift. `.kicad_dru` evaluates `NetName`/`NetClass`
  conditions and applies other condition terms conservatively; `.kicad_pcb`
  reads setup minima, zone clearance floors and top-level copper `gr_text`
  keepouts but not thermal relief, antipad topology, copper zones or footprint
  text. The `.json` reader expects the Freerouting `KiCad` JSON schema, not a
  `.kicad_pcb` file renamed to `.json`.
- Existing wiring is treated as fixed copper; the router does not optimize
  pre-existing traces.
- Placement is fixed unless `--router.placement.enabled` is set. The opt-in
  search only refines the existing placement with bounded small moves, never
  moves locked or fixed parts, never flips sides and only rotates when
  requested; it is not a global auto-placer, does not associate footprint
  keepouts with moved parts, does not move existing copper, and cannot be
  combined with checkpointing. Its candidate probes are approximations in
  `quick` mode and the final full-route comparison guards against regression,
  but placement legalization is a geometric approximation of full DRC (for
  example it checks pad bboxes against the outline and keepout shapes with
  zero clearance, and does not check planes or every KiCad footprint rule).
- The default 45-degree rule is enforced during route construction and
  optimization. Octilinear style cleanup is an additional opt-in geometric
  pass: it rewrites a trace
  only where a one- or two-segment octilinear shortcut is clear, can increase
  length or bend count, and does not change routing decisions or via count.
- The `.kicad_pcb` reader imports setup minima, zone clearance floors, copper
  text keepouts/refill hints and footprint/pad local clearance overrides. Local
  clearances are stored per component pin and applied as conservative floors to
  every layer of a through-hole pin in both obstacle maps and DRC. Specctra
  padstacks describe rounded pads as chord polygons; the via map keeps a
  conservative 10 um geometry margin so placed vias also clear the exact
  round-rectangle corners checked by KiCad DRC.
- Via DFM hole checks only cover padstacks with resolved drill data; a DSN
  without `via_drills_um`, `default_via_drill_um` or connector-supplied drill
  data reports `via_drill_unknown` and cannot check hole spacing. Via-in-pad
  and touching-pad checks target SMD pads, not through-hole pad drills.
- Keepout clearances are simplified to the keepout shape plus half a trace
  width.
- Negotiated congestion is a coarse grid-cell history heuristic, not a full
  PathFinder per-resource occupancy negotiation, so dense boards can still
  leave connections unrouted. The opt-in `present_congestion` option adds a
  non-negative present-cost approximation for foreign cells in soft/rip-up
  searches (and optional corridor-based overuse history), but it does not allow
  temporary foreign-cell sharing, does not model per-resource capacity and
  keeps hard search legal-only. It is automatically gated off on boards with a
  crossing dense-bus group, so `0496` and other dense-bus boards run the
  baseline unchanged; before that gate `0496` regressed from 83/83 Clean Pass
  to 79/83 with four unconnected connections and four DRC errors. The option
  stays experimental and default-off, history feedback is off by default
  (`present_congestion_history_step=0`), and higher weights or history steps
  can trade wall time for congestion avoidance (see
  [benchmarks](benchmarks.md)). A per-search `max_steps` limit can also make a
  large search give up early. Reverse reachability pruning has a 100,000-cell
  budget and no cross-connection cache; larger disconnected components still
  fall back to A*. Adaptive grid refinement uses up to `max_grid_refinements`
  finer levels (default two) only for the adaptive default pitch and replaces
  the current result only when a level routes more connections; physically
  inaccessible pads still need an
  explicit finer `--router.grid_pitch_um`, fanout or necked-width support (for
  example the SMD demo stays at 4/6 and CONGFLOCK at 5/10 at default settings,
  while `Issue558` reaches 94/94 after two refinement levels but takes about a
  minute single-threaded on the validation container).
- GPU acceleration is part of the default build via the `gpu` feature and
  requires a Vulkan/DX12 adapter with
  `SHADER_INT64`; GPU rasterization covers obstacle maps only and by default
  follows the `auto` map policy (early builds and out-of-window maps stay on
  the CPU; `always` restores unconditional attempts). A*, rip-up, optimizer,
  DRC and SES are CPU code, planes are applied on the CPU after GPU
  rasterization, and CPU/rayon is the fallback when the feature, adapter or GPU
  limits are unavailable. There is no CUDA/OpenCL backend or multi-GPU split.
  GPU hybrid search defaults on through `--router.gpu.search_policy=auto`
  (`--router.gpu.search_enabled` is the master switch, default true). `auto`
  computes the exact reverse cost-to-go field only on boards with at least
  2,500,000 grid layer-cells or 40 connections; `always` attempts every search
  above `gpu_search_min_nodes` and `off` disables it. The default `prune` mode
  keeps the CPU A* path and tie order, while `path` extraction is experimental
  because its fixed tie order changed negotiation on `0599`/`0496`. `auto`
  skips small boards before the one-time engine initialization; under
  `always` small boards can pay that cost, a single engine mutex serializes
  concurrent GPU fields, and plane targets, guides, coarse G-Cell guidance and
  present congestion fall back to CPU.
- Coarse G-Cell guidance is opt-in and experimental. It adds only a finite
  corridor penalty: there is no coarse layer preference, via-capacity resource,
  mixed-width demand weighting, plan cache across retries or mid-run
  re-planning, and the coarse grid can be coarsened to 1.0-1.5 mm on boards
  with wide classes. Because it changes detailed round trajectories, an enabled
  variant can raise A* nodes or lose a connection on some boards; keep it off
  unless a per-board comparison or a portfolio race supports it.
- MCP HTTP is stateless and JSON-only: no SSE streams, sessions/resumability,
  server-initiated requests, OAuth/OIDC or built-in TLS. Use a TLS reverse
  proxy for remote exposure and set `RURUTING_MCP_TOKEN`; only protocol
  revision 2025-06-18 is supported (other requested versions negotiate to it).
- Portfolio racing defaults to auto mode and is sequential: variants do not run
  on separate cores, and only one map set/search pool is live at a time. Auto
  resolves G-Cell after the baseline and runs it only on structurally hard
  boards, but every selected variant runs a full route when not skipped, so
  always mode (`portfolio.auto=false`) doubles the work on every board and
  preflight memory reserves one retained result per selected variant. Selection
  uses routed connections, repair recoveries and weighted route cost only (no
  DRC term), `route_cost` assumes a shared base grid pitch, and
  progress/checkpoint callbacks are emitted only for the champion (one final
  snapshot, not live bests during the race). Selection assumes each variant's
  router-reported result is physically connected and DRC-clean; it does not
  rerun connectivity or DRC on the emitted SES. The registry currently ships
  `baseline` and `gcell`; PathFinder and copper-attach candidates are not
  registered because their measured results were mixed or regressive.
