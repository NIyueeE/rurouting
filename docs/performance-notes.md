# Performance notes

> English | [简体中文](performance-notes.zh.md)

This page explains the mechanisms behind the local numbers in
[Benchmarks and performance](benchmarks.md). It is an analysis page, not a
second results table.

## What the result covers

The local run uses the same defaults for all 247 boards across four splits. It
reaches 100% Clean Pass on D2, D3-A, D3-B and the fixed 10-board D3-C
`hard.test` subset with zero error-level KiCad DRC records. The main
comparison is:

| Split | Best published CP | Best published Pot. (non-reference) | Local CP | Local Pot. |
|-------|-------------------|-------------------------------------|----------|------------|
| D2 | 1.00 | 16.24 | 1.00 | 17.25 |
| D3-A | 0.94 | 22.71 | 1.00 | 23.73 |
| D3-B | 0.78 | 61.06 | 1.00 | 66.05 |
| D3-C (10-board subset) | 0.40 | 141.80 | 1.00 | 160.05 |

The local row combines the current 0.4.0 measurements: D2/D3-A/D3-B are
field-identical to the v0.2.5 baseline, and D3-C is the 10/10 0.4.0 run with
the nested facing-row fan (see [Benchmarks and performance](benchmarks.md) for
the per-run tables). The 0.4.0 container runs used CPU obstacle-map
rasterization because the GPU adapter was unavailable; the earlier v0.2.5 run
used the container's NVIDIA GeForce RTX 2060, and the v0.2.3 record fell back
to CPU, so the time columns are not directly comparable. The D2/D3-A/D3-B
published rows come from PCBWorld v5 Table 3 (`@5`); the D3-C row uses
PCBRouteAgent's local `@1` evaluation on the 10-board subset (best paper-era
CP/Pot.; self-reported TraceMaker and fluxpcb reach 0.90 and 0.80 CP
respectively, and the reference layouts score 0.90 CP). D3-C here is not
PCBWorld's full 292-board D3-C split. The local potential uses the paper-era
`drc_dense_promoted` reward and the independent scorer in
`bench/pcbworld/score.py`.

D3-C now reaches 10/10 Clean Pass: the 0.4.0 default run routes
`0496_kitspace_f-91w` at 83/83 with clean DRC under the 45-degree rule
(914.49 s on CPU obstacle maps), closing the last gap. The earlier failures
also pass under the same defaults: `0473_data-manager_data-manager` routes all
92 connections in 309.2 s with local pad/footprint clearances and the
pad-escape neckdown retry (193 reduced-width traces, zero DRC errors), and
`0571_Brushless_ESC_Brushless_ESC` routes all 162 connections in 21.7 s with
zero DRC errors after per-pin local clearances and the round-rect via margin.
`0599` passed in 315.6 s after the pad-escape neckdown retry left five
reduced-width traces. No default was relaxed for these results; the per-board
breakdown is in
[Benchmarks and performance](benchmarks.md#d3-c-10-board-subset-results).

## Why completion comes first

Clean Pass needs two things: every connection routed and no error-level DRC
violation. The paper-era reward has an unconnected penalty, a DRC penalty and a
completion bonus; its wirelength and via terms are zero. Optimizing copper
length or via count at the cost of one open connection therefore makes the
benchmark result worse, not better.

rurouting keeps the round with the most routed connections, then runs the
optimizer as a secondary stage. The optimizer can shorten copper and remove
vias, but it does not decide the benchmark score. That ordering is the main
reason the local Potential is high: the router is judged on closing nets and
staying DRC-clean, which is what this metric rewards.

## The board model is described in enough detail

The router does not use a simplified board. It builds a net-class-aware
obstacle map from the real pad shapes, trace widths, typed clearances, planes,
existing copper and keepouts. The DSN and KiCad readers also handle details
that commonly appear in real exports:

- KiCad pin-local `(rotate ...)` scopes and quoted references with `-pin`
  suffixes;
- image keepouts for mounting holes and connector shields;
- copper `gr_text` keepouts, with multiline text bounded by its longest line,
  and canonical KiCad copper-layer names;
- explicit zero copper-to-edge clearance from `.kicad_pro`.

All of these change what a legal route is. A router that drops a keepout, a
pad layer or a rule can produce a route that looks complete but fails DRC, or
can miss an escape that is actually available. These compatibility paths are
generic input handling; there is no board-specific routing rule.

See [Usage](usage.md#input-formats) for the supported syntax and
[Router architecture](router.md) for the routing model.

## Negotiation keeps working on the last connections

A single left-to-right pass can block itself on dense boards: an early net
takes the only gap that a later net needs. The router therefore keeps a
history cost on contested grid cells, rips up blocking copper and tries again.
The next round starts with failed connections first, while still respecting
priority net classes.

The default round cap is four. Some boards that route all but one or two
connections after the first pass only close on a later round. Increasing the
cap to 4 and adding the finer grids closed the last routable D3-A and D3-B
connections; the v0.2.4 automatic pad-escape retry resolves the remaining
trapped-pad D3-A board. No board-specific rule was added and DRC rules were
not loosened; the only source-board change was the duplicate-outline repair
that leaves the physical geometry unchanged.

The round loop also stops on a repeated route state or a pass that neither
ripped copper nor deferred a conflict. This keeps a hard board from spending
its whole budget on a state cycle. Reverse reachability pruning shortens
searches that cannot reach their target, without changing the set of legal
paths. The precheck is exact up to its 100,000-cell budget: when the target's
reverse component fits in that budget and reaches no source, the search is
rejected before A* expands the open component. Searches that exceed the
budget and plane targets keep the previous fallback, so every routed path is
unchanged. Failed rescue and optimizer searches are a large
share of A* work on hard boards, and the wider budget cut base-split A* nodes
by 32% on `0496`, 42% on the nine non-wide-bus D3-C boards, 22% on D3-A and
D3-B and 2% on D2; recorded wall times are in
[Benchmarks and performance](benchmarks.md).

Failed sets can also repeat or alternate across rounds. With
`stagnation_round_limit` at its default of 2, a plateau already stops after two
non-improving rounds; when that guard is disabled or raised, the same failed
set can consume the whole round cap. The detector tracks the sorted
failed-connection set after each round and counts repeated or alternating
matches while the best routed count does not improve. On the SMD demo,
`stagnation_round_limit=0` with ten rounds repeated the same 4/6 result for ten
rounds (39 passes, 18.5M A* nodes); the default detector stops at round 3 (11
passes, 5.1M nodes) with the same routed connections and DRC. CONGFLOCK
similarly drops from ten rounds/40 passes (282k nodes) to three rounds/12
passes (91k nodes) at 5/10 and the same nine fixed-input DRC findings. Because
stagnation is evaluated first and a default limit of 2 fires at the same round,
default runs keep the `"stagnation"` stop and unchanged results; the detector
only shortens configured spin loops, and `oscillation_detection=false` restores
all ten rounds.

The local window repair can also waste work when the failed connection keeps
failing: the promoted window order then repeats, so the remaining window rounds
repeat identical deterministic searches. Stopping a window round on a repeated
order leaves copper unchanged and cuts A* work on the failure fixtures: the SMD
demo drops from 7.23M to 5.12M nodes (4/6, 0 DRC), CONGFLOCK from 182k to 91k
nodes (5/10, same nine fixed-input findings), `bm06` from 63.45M to 49.45M
nodes (82/89, 0 DRC) and `Issue558` from 157.07M to 153.56M nodes (94/94, 18
passes, 0 DRC). Boards that route in the round loop or need no window attempt
are unchanged (`SMDBreakouts` 64/64, `bm07` 86/86 and `bga_fp` 38/38 keep
identical nodes). Alternate window configurations (wider/narrower windows,
foreign-first, reverse-length, corridor-rank and bounded exact order enumeration)
were evaluated as an opt-in: they recovered no additional connections on the
SMD demo, CONGFLOCK, `bm06` or `Issue558` while adding A* nodes (for example
19.29M vs 5.12M on the SMD demo and 73.49M vs 49.45M on `bm06`), so
`window_repair_alternates` stays default false.

## Optimizer parallelism and GPU map policy

Stage profiling on the current router showed that the post-route optimizer, not
obstacle-map rasterization, dominates wall time: on D2 boards it is about 78%
of routing wall time (optimizer 3.37M A* nodes vs 0.63M in rounds), on
`0599` 73%, on `0520` 93% and on `0083` 48%. The optimizer now evaluates up
to four distinct-net candidates in the worker pool against a batch-start map
snapshot and accepts candidates sequentially in connection-index order with
the existing cost and conflict checks, retrying a conflicting candidate
sequentially. Output is byte-identical on 245 of 247 base boards; the two
remaining boards differ by at most 0.21% wirelength with the same vias and
clean DRC. Measured optimizer-stage time falls 1.3-1.9x, and total split wall
time 1.27x on D2, 1.19x on D3-A, 1.08x on D3-B and 1.33x on a D3-C sample;
`0496` is unchanged.

GPU obstacle-map rasterization computes byte-identical maps to the CPU path,
but on this RTX 2060 it is not a speedup for small or medium maps: across a
43-board paired sample the map stage cost 32.09 s on GPU versus 26.87 s on CPU
(GPU slower on 39/43 boards), mainly from per-process `wgpu` initialization
(about 0.18-0.26 s typical, up to 2.85 s under load) and map construction that
is slower than CPU/rayon above roughly 20-30M layer-cells per build. The
default `auto` GPU policy therefore keeps the first eight map builds of a
route on the CPU and attempts the GPU only for later rebuilds whose size is in
the 1M-20M layer-cell window. Single-build boards no longer pay GPU
initialization (D2 128/128 byte-identical, mean wall 1.53 s versus 1.97 s with
unconditional GPU), D3-C's nine boards match CPU (9.19 s versus 9.24 s, down
from 12.99 s), and repair-heavy boards that rebuild maps dozens of times keep
the GPU win (for example `0004` 21.02 -> 16.63 s and `0024` 14.69 -> 13.72 s).
`--router.gpu.policy always` restores the old unconditional attempt, and
`off` forces CPU.

## GPU hybrid search

Stage 2 GPU search is measured in
[benchmarks](benchmarks.md#gpu-hybrid-search); this section explains the
mechanism and why the mode split matters. Once a search passes the CPU prefix
(`gpu_search_min_nodes`, default 400000 pops), the exact reverse cost-to-go
field replaces the rest of that search's A* work. In prune mode (default) the
field only supplies the optimal bound `C` and per-state cost-to-go; the
continuing CPU A* keeps its heap, octile heuristic, parent pointers and
relaxation order and prunes pops/relaxations with `g + dist[state] > C`, so
the route is identical to the CPU search and the saved work is the tail of each
expensive search (captured hot searches: identical paths/costs 24/24 on
`0599`, `0626`, `0473` and `0496`; projected search wall at the 400000-node
trigger 2.75x, 2.14x, 1.21x and 3.27x). In path mode the full path is extracted
in a fixed direction/via order, which is optimal per search but can change
tie-broken negotiation passes: on the paired runs it lowered wirelength on
`0473` and `0083`, left `0626` byte-identical, changed `0599`'s negotiation
structure (3 passes instead of 2) with +9% wirelength and 107 -> 143 vias, and
on `0496` left 5 connections unrouted (78/83 vs 83/83). Prune mode removes that
tie-break effect: full-board prune runs reproduced flag-off SES and DRC JSON
byte-for-byte on `0626`, `0473`, `0599`, `0083` and `0496`, the last with the
same 83/83 routed, 38 passes, pitch-140 refinement and optimizer cost (nodes
901.44M -> ~603M, wall 724-725 s vs 747.9 s; 40-41 fallbacks from
`budget`:32-33 and `lane_guide`:8; budget-boundary counters differ slightly
across runs with identical routing). On `0599` prune was faster than flag-off in the paired run.
Small boards can still be slower from one-time engine initialization (for
example `board_00000` solo 1.18 -> 1.63 s); an anomalous 14.4 s run under
concurrent GPU load did not reproduce, so `gpu_search.ms` and wall times are
diagnostic under load.

The search is now default-on through `gpu_search_policy=auto`. The gate enables
the field only on boards with at least 2,500,000 grid layer-cells or 40
connections, which bounds the one-time engine/shader initialization and the
single-engine serialization cost to boards large or dense enough to amortize
them. It matches the measured benefit: all 128 D2 boards pass (minimum 2.594M
layer-cells; D2 saves 48.5% of nodes), all nine D3-C boards and `0496` pass
(D3-C `0473`/`0400`/`0423` pass via their 79-92 connections despite smaller
grids), and D3-A `0083`/`0024`/`0071` pass by size. The six excluded D3-A
boards (`0035`, `0051`, `0077`, `0085`, `0086`, `0091`) together saved 1.66M of
697.5M nodes (0.24%) at the cost of eight attempts and engine initialization.
The gate therefore covers 157 of the 247 boards (140 with attempts), i.e.
695.9M of the 697.5M saved nodes; always-on prune runs were 247/247
SES-byte-identical to off with total A* nodes 1906.7M -> 1209.1M (-36.6%), and
the auto-default run was 247/247 SES-identical too with base nodes 607.68M vs
1005.26M off (-39.55%) and 247-board total 1210.22M vs 1906.70M off (-36.5%,
+0.09% vs always). The extra 2.47M nodes vs always come from evaluating the
gate per route attempt/grid: coarse or retry grids below the threshold are
skipped, so `0024` and D3-B `0004` offload only their refined grid and report
`auto_skipped` alongside enabled attempts in merged stats; their SES stays
identical. A
clean alternating 25-board CPU sample also measured a net CPU reduction
(202.69 -> 171.54 CPU-seconds, D2 -16.7% despite one GPU-wait wall outlier),
and a D2 12-board threshold sweep showed 400k best for CPU time (43.13 ->
32.74 s; 1M 37.78 s, 2M 41.55 s, 4M 42.61 s), so `auto` keeps
`gpu_search_min_nodes=400000`. `always` and the legacy `search_enabled=true`
remain for A/B runs, and `off`/`search_enabled=false` restore the flag-off
path exactly. Host-load-dependent wall times are recorded in
[benchmarks](benchmarks.md#gpu-hybrid-search); the deterministic evidence is
SES/DRC identity and CPU node counts.

Wall time depends on the CPU prefix, how many searches cross the threshold and
concurrency. The shared per-selection engine mutex serializes GPU attempts from
parallel optimizer/route batches; each attempt includes upload time on cache
misses, and the first attempt includes one-time engine/shader initialization
(about 0.2-0.5 s typical, more under load; `gpu_search.ms` includes those
waits). Under explicit `always` (or the legacy `search_enabled=true`), small boards
can therefore be slower than CPU A*; `auto` skips them before initialization.
In path-mode samples `board_00000` took 1.74 -> 4.44 s (2 fields),
`0001_maytal` 2.06 -> 2.84 s and `board_00003` 1.30 -> 1.36 s with identical
SES, while `0024_memsarray` improved 14.57 -> 13.05 s (5 fields) and
`0004_MOD` 19.41 -> 18.47 s (11 fields); `min_nodes=0` offloads many searches
and is much slower on real boards (e.g. `0024` 46.2 s / 291 fields). The GPU
work budget allows four frontier entries per remaining CPU step; `0599` hit
`budget` three times in path mode (CPU A* then resumed with its original
budget). Upload counts (28 for 39 searches on `0599`, 32 for 49 on `0083`) show
the class-map cache hitting on unchanged snapshot id/version and re-uploading
when a cloned repair/trial map gets a new snapshot id. Prune mode keeps the
field (4 bytes per layer-cell) in the active `Searcher` while it prunes, so
parallel workers can hold one field each; the preflight
`memory_estimate_bytes.gpu_search` includes that per-worker cost, the work
buffers, up to three class map snapshots, history and an auxiliary margin.
Engine buffers remain resident for the process; one-time pipeline/shader memory
is not in the estimate. The default is therefore `prune` under `auto`:
prune preserves CPU routing exactly, and `path` mode remains experimental
under every policy.

## Multi-pin branches attach to the nearest connected pad

A multi-pin net is decomposed into two-pin spanning-tree connections, but the
tree shape was decided before routing: every edge had to reach its declared
parent pad even when another pin of the same net was already connected much
closer. Main-round A* searches now add the pad cells of every pin in the
connection's current connected component to the source set, so the new branch
starts at the nearest connected pin pad and forms a T-junction on the routed
tree. Each route records the pin its copper actually started from and
component tracking follows that real endpoint, so a later foreign rip-up or
optimizer re-route cannot strand a branch on removed copper.

The extension stays away from topologies the structured planner owns: guided
dense-bus links, the last-mile window and dense-bus repairs, and boards whose
crossing dense bus has at least eight crossing links keep pin-only routing.
On the 247-board base splits this shortens copper and removes vias without
losing a Clean Pass: D2 stays effectively flat (342.029 -> 342.157 mm,
3.766 -> 3.727 vias), D3-A moves 121.806 -> 121.011 mm and 2.949 -> 2.687
vias, D3-B moves 430.600 -> 425.832 mm and 16.5 -> 15.5 vias, and D3-C moves
1173.994 -> 1147.995 mm and 83.3 -> 78.8 vias; `0496` keeps its 83/83 dense-bus
path under the wide-crossing-bus rule. Search nodes fall on D2 (-16.5%) and
rise modestly on the other splits; recorded wall times and the D* placement
rows are in [Benchmarks and performance](benchmarks.md).

## Copper-cell mid-trace attach stays opt-in

Pad-level multi-pin attach joins branches only at permanent pin pads. A
mid-trace T-junction can be shorter still, so the opt-in `copper_attach`
(`--router.attach.copper`) also offers passable cells inside routed same-net
trace and via copper of the connection's component. Unlike pads, routed copper
is not permanent: a parent route can be ripped, optimized away or re-simplified.
Each attached route therefore records a `copper_dep` (owning route index and
join cell), its anchor remains an endpoint pin already in the component, and
every route-set mutation carries the dependency: rip-up expands to transitive
dependents and refuses to hit a protected route, window repair includes
dependents (dropping roots whose closure would move protected copper), the
optimizer skips any route with a copper-attached child at candidate selection
and acceptance, `octilinear_style` cleanup skips parent traces, neckdown
recovery runs with copper attach off, and boards with any dense-bus link keep
pad-only attach. A final output gate drops a branch whose owner copper no longer
covers its join cell; release runs never emit stranded copper, and debug builds
assert the same invariant at every commit point.

The first evaluation keeps the feature opt-in. On D3-B (10 boards) it keeps
10/10 Clean Pass with zero DRC/unconnected regressions and lowers mean
wirelength 425.832 -> 424.959 mm (-0.20%), but raises mean vias 15.5 -> 16.1 and
A* nodes 1.0% (76.74M vs 75.98M); per-board wirelength ranges from -7.24 to
+13.53 mm. On the failure fixtures it is neutral on the SMD demo, costs four
extra passes and 40% more nodes on CONGFLOCK at the same routed count and DRC,
and adds one pass and 3.1% nodes on Issue558 at the same 94/94 and zero DRC.
With the flag off, routed counts, passes, nodes and DRC are identical to main on
all three fixtures. The mixed wirelength/via result and fixture overhead are why
the default stays off until the full base-247 and D* validation supports
promotion; exact rows are in [Benchmarks and performance](benchmarks.md).

## Coarse G-Cell guidance is an opt-in variant

Global coarse planning was added as an experiment, not as a new default. A new
`src/gcell.rs` planner builds an adaptive coarse grid, estimates conservative
per-layer capacity from the initial obstacle maps, runs deterministic
PathFinder-style negotiation over coarse cells and gives each connection one
soft corridor; the detailed A* pays a finite cost for entering coarse cells
outside that corridor (half in the near ring). The option stays off, and a
validation-only gate is deliberate: the current router already completes every
recorded base board, while a global plan changes the order in which detailed
routes claim cells and can therefore change rip-up trajectories.

Measurements on the merged main tree (`ecc8cc7`) show both sides of the
trade-off. With the default corridor factor 0.5, `0473` keeps 92/92 in one pass
while falling from 15.40M to 14.48M A* nodes and from weighted cost 15.02M to
13.44M (wirelength 1271.12 -> 1151.79 mm, vias 100 -> 90), and `0083` keeps
17/17 and 11 passes while falling from 84.54M to 74.33M nodes and from 6.164M
to 5.258M weighted cost (542.09 -> 436.79 mm). `0599` trades a small cost gain
(17.97M -> 17.73M; wirelength 1517.29 -> 1514.71 mm, vias 109 -> 127) for a
jump from 2 to 6 passes and from 44.85M to 92.30M nodes; `0626` is nearly flat
in nodes (32.48M -> 33.42M) with a 1.7% cost increase, and `0099` (14
connections on a power-layer board) is clearly worse (weighted 1.68M -> 2.17M,
nodes 0.26M -> 0.67M, wirelength 149.24 -> 195.05 mm). The pattern matches the
mechanism: corridors mostly help large boards where long trunks dominate, but
when a guided first pass leaves a few connections blocked, the round loop
spends extra passes re-routing them, and on small boards a coarse 1 mm plan can
be worse than no plan.

The tuning sweep explains the defaults. An off-corridor factor of 1.0 (the
design's nominal value: one full coarse-cell traversal per off-corridor entry)
produced 5 passes on `0473` (40.87M nodes) and 3 on `0599`; lowering it to 0.5
restored a single pass on `0473` and slightly improved `0599` cost, while
0.25/0.35 did not remove `0599`'s extra passes. Layer-agnostic corridors, which
were expected to remove implicit layer bias on two-layer boards, instead raised
`0473` from 5 to 12 passes and from 40.9M to 182.1M nodes at factor 1.0, so the
default keeps layer-specific corridors. Skipping short corridors
(`min_corridor_cells=4`) reduced weighted cost further on `0473` but pushed it
to 15 passes; limiting corridors to the first round
(`max_guided_rounds=1`) gave `0599` 7 passes/108.1M nodes without improving the
other boards; bus gating was a no-op on boards without dense-bus links. On the
D3-B harness A/B the candidate reaches 10/10 Clean Pass with no regressions
(mean wirelength 428.66 mm, +0.7%; mean vias 16.9 vs 15.5). That run also
exposed an optimizer defect: a multi-pin attach candidate that reduced to a
single fine cell was accepted at zero cost and replaced a routed connection's
copper with an empty path; rejecting single-cell candidates in optimizer passes
fixed `0003_sensorboard_DiffIR`. G-Cell is therefore not enabled
by default and is intended to be raced against baseline by the portfolio
driver or compared per board; [Benchmarks and performance](benchmarks.md)
records the per-board table and the D3-B harness result.

The structural and cost gates were added after the full base-247 gated run.
They keep `0496`/`0033` (wide crossing dense bus), small/easy boards (all D2,
97/99 D3-A including `0099`) and slow or non-converged coarse plans (`0599`,
`0626`) on baseline routing, leaving 21 of 247 boards guided. With gates,
247/247 boards stay Clean Pass with zero DRC/unconnected; mean wirelength
moves 289.522 -> 288.975 mm (-0.19%), vias 6.826 -> 6.943 (+1.72%), A* nodes
7.72M -> 7.86M (+1.76%) and total wall time +4.1% on a loaded host. The wins
remain real (`0083` -19.5% WL, `0400` -12.3%, `0473` -3.8%, `0423` -4.1%,
`0003` -4.7%, `0005` -11%), but the aggregate trade is not a clear win and a
few boards still regress sharply (`0520` 13.71M -> 71.65M nodes and 1 -> 8
passes, `0448` vias 74 -> 101, `0546` vias 13 -> 23, plus `0571` WL +5% and
D3-B `0004`/`0006`/`0009`). G-Cell stays off by default; the portfolio auto
policy is the safe way to harvest the wins because it keeps the baseline
champion unless the guided candidate scores better.

## Dense buses need layer planning

A dense component pair can fan out through a channel that is only a couple of
grid rows tall. On `0496`, the 27-pin LCD connector row and the QFN-64 top
pads face each other across roughly 2 mm, and most of the connector bus has
to cross that gap or wrap around the QFN to reach its pins. Routing each
connection greedily on the pad layer fills the gap and can strand short
connections that only need a straight local link.

The router now detects such a bus before the first round: when two components
with at least eight pins each have crossing connections between their facing
rows, the crossing graph is two-coloured. One colour stays on the pad layer
and the other prefers the opposite signal layer as a trunk. A link between
two dense components is a wrap only when an endpoint sits on the far half of
its component, away from the other component; links that fan out beside a
package on the near half stay on the pad layer. Long links to non-dense parts
of the board (6 mm or more) also prefer the opposite layer. Connections with a
planned layer preference are routed before the remaining dense-component
links, so the bus claims its lanes before local power and signal stubs fill
them. The A* cost carries a small per-step penalty for the non-preferred
layer, so via costs still keep short local links on the pad layer. Boards
without a crossing dense bus keep their previous layers and order: in the
247-board regression (which also includes the local window repair below) D2
and D3-B are field-identical, four D3-A boards change wirelength/vias with
Clean Pass unchanged, and `0496` rises from 77/83 to 81/83.

A local window repair then recovers one more blocked link: when an attempt
still leaves connections unrouted, the router removes the nearest foreign
routes around each failed connection's corridor (up to eight within 2 mm) and
re-negotiates that window for up to three rounds, committing only a window
that routes completely. The repair is reported separately, so a board that
only routes cleanly because of it is still refined at finer pitches.

When those stages still leave at most two connections open on a board with a
crossing dense bus, a structured dense-bus repair re-plans the bus as ordered
lanes with planned entry vias and wrap fans. When four facing-row back links
share the narrow channel between the two dense rows, they are packed as a
nested fan: the outer source via drops onto its lane row, the innermost source
via moves into the target row at the previous source column, and the middle
lanes dip under the source-via row and the previous dip before settling on
their lane. The outer lanes turn down left of the lanes inside them, which
keeps the corridor beside the package free for the side-pin escapes. The bus
claims its lanes first: foreign routes that still clear the new bus keep their
exact copper, the displaced ones are routed around it, and any that still fail
are recovered with the committed bus links protected before a final
unprotected re-negotiation. The repair only commits when the board ends with
fewer open connections. On `0496` it closes `/LCD_COM3` and `/LCD_SEG7`; the
nested fan removes the source-via fence that sealed the left corridor, so the
recovery closes `/P3`, `/Net-(C1-Pad1)` and the displaced
`/Net-(P4-Pad1)`. The board routes 83/83 with clean DRC in 914 s on the
default harness (631.113 mm, 90 vias, 526 tracks).

The `0496` reference layout uses 0.35 mm centre spacing (0.15 mm copper) at
several pinch points. That gap is inside KiCad's 5 um `max_error` tolerance
but below the router's nominal 0.1524 mm clearance, so the strict planner
needs a slightly wider fan and more vias than the reference. The netlist is
routable under the default 45-degree and via rules; the nested fan closes the
last gap without changing any clearance, via or DFM rule.

## Fine pitch is a resolution problem

Multi-pin SMD packages can leave a corridor between pads that is narrower than
one coarse grid cell. When that happens, the problem is not a bad rip-up
order; there is no legal cell to route through. Adding passes alone will not
help.

rurouting starts at an adaptive pitch and, when connections remain open,
retries with half and then quarter pitch. Each finer pitch is snapped down to
a whole micrometre, duplicate effective pitches are skipped, and the
four-million-cell-per-layer cap still applies. The result with more routed
connections wins. This is the mechanism that closes the dense fine-pitch
boards in the local set.

The fine-grid retry also runs after lower-level failures in the same generic
way as the first pass. It does not add per-board rules or hard-code package
names.

## What the new defaults change

The default 45-degree rule and the dense-component routing order change the
geometry of new traces. Relative to the v0.2.3 record (325.0/117.0/418.0 mm;
3.70/3.11/17.7 vias), the current means are 342.0/121.9/435.1 mm and
3.77/2.89/16.4 vias on D2/D3-A/D3-B. The paper-era reward has no wirelength or
via term, so potential and routability are unchanged, and the automatic
pad-escape retry below keeps Clean Pass at 100%.

The strict via DFM defaults would leave one D3-A board unroutable without a
pad escape. In `0024_memsarray_mems_modules`, the MIC1 signal pads are enclosed
by a DGND guard ring with 0.35-0.4 mm direct gaps; the widest diagonal corner
opening is about 0.566 mm, only a few micrometres above the 0.5588 mm required
for a 0.254 mm guide trace with 0.1524 mm clearance on each side. The normal
grid's cell inflation closes that margin. The automatic pad-escape retry
reroutes affected net classes at 90% width, then widens every segment that
remains legal at nominal width; the board reaches 10/10 with zero DRC records
while `via_in_pad` and `via_touching_pad` stay false. The retry is reported as
`escape_width_neckdown` and is not a board-specific exception.

The Phase 3 default stack keeps every Clean Pass and moves the cost where the
measurements support it. Across the full base validation (D2/D3-A/D3-B/D3-C
non-0496) A* nodes fall from 1005.25M to 597.66M (-40.5%), `0496` from
901.44M to 586.98M (-34.9%, 586,978,017 nodes) and the full D* splits from
2332.13M to 1166.53M (-50.0%). The deterministic geometry changes only on the
portfolio-auto G-Cell winners, and independent SES verification passes on
every changed board. Portfolio auto adds baseline analysis and, on eligible
hard boards, a second candidate; GPU auto skips small boards before engine
initialization and prunes long searches on eligible boards. Node counts are
deterministic; wall-time deltas in the integrated runs are load-confounded, so
the timing evidence remains the clean 25-board GPU sample (CPU -15.4%) and
scored `0496` (775 s vs 1025 s). Diff-pair quality on the ADC board depends
on the routing context (coupling 0% under merged defaults vs 22.8% pre-merge,
although the skew target is still met via meander) because the follower guide
is soft; coupled dual-net negotiation is not implemented.

## Parallel search does not decide the result

The default multi-threaded pass evaluates distinct-net batches against one
obstacle snapshot. When a candidate conflicts with copper accepted earlier in
the batch, the router re-searches it sequentially on the settled maps before
it falls back to a soft rip-up search. If a multi-threaded grid still leaves
connections open, the same grid is retried with one worker and the better
routed count is kept.

This matters because a faster search that loses one connection is a worse
benchmark result. The code treats speculative parallelism as a speed tool, not
as a change to the output objective.

## Portfolio racing keeps the baseline fallback

`--router.portfolio.enabled` (default true) runs a deterministic race over the
configured variant list. With the default auto policy the baseline runs the
configured options with G-Cell guidance disabled, and the `gcell` candidate is
launched only when structural baseline evidence says the board is hard and
safe; the champion is chosen by `(routed descending, repair_recovered
ascending, route_cost ascending, variant_index ascending)`, never by wall time.
Both candidates run the full single-route pipeline (retry, refinement,
neckdown, optimizer) and the baseline always runs first, so a completed
baseline is the fallback every other variant must beat; only completed
variants are eligible. On the [auto validation
slice](benchmarks.md#portfolio-auto-policy-full-base-evidence) the race was
clean everywhere: 10/10 D3-B, the first four D3-C boards and the five-board
D3-A hard subset, with baseline kept on `0448` and `0049`; a 28-board D2
sample skipped G-Cell on every board and emitted SES byte-identical to the
flag-off baseline.

The auto gate is deliberately structural: reported A* node counts fall when
GPU hybrid search prunes expansions without changing routes, so the decision
uses connections, pads, fine-grid area, passes and dense-bus crossing links.
Auto skips D2 entirely (128 boards where always mode raised mean KiCad
wirelength 1.1% and wall time 56% while weighted cost improved on 89 boards),
over-worked medium boards (`0004`, `0008`), wide many-connection boards
(`0546`, `0571`, `0599`, `0626`), high-pin-count boards (`0520`, 265 pads) and
excessive-pass large boards (`0496`, 38 passes on 3.96M cells). A small board
with at least 15 baseline passes is not easy; auto lifts only the G-Cell
small-board gate for that candidate while keeping the wide-bus and coarse-plan
cost gates, which recovers `0048` (-5.85% weighted cost), `0050` (-1.19%) and
`0051` (-16.20%, 21.0 -> 11.8 s) while the winner rule keeps baseline on
`0049` (+13.27% G-Cell candidate). `0024` (11 passes, +17 s, no gain) stays
skipped.

The selection objective is the router's weighted cost, not Euclidean
wirelength: `route_cost` is Manhattan trace length plus a grid-pitch-scaled
via penalty, the same quantity the optimizer minimizes. That is why a G-Cell
win can show a wirelength gain at the cost of more vias or fewer vias with
slightly higher wirelength: D3-B `0005` cuts weighted cost 10.27% (227.2 ->
201.8 mm) while raising vias 10 -> 13, `0010` cuts vias 13 -> 5 with only
2.37 mm less wirelength, and always-mode D2 wins often traded wirelength
(mean +1.1%) for fewer vias (-6.3%). `route_cost` assumes every variant uses
the same base grid pitch.

Auto keeps the extra work bounded: on full D3-B the race averaged 7.60 s
versus 6.72 s for flag-off (+13%) while always mode averaged 12.79 s (+90%);
on D3-C, always mode averaged 43.38 s versus 10.57 s (+310%) because `0520`
and `0599` took 44 s and 238 s, while auto selects only `0400`, `0423`, `0448`
and `0473`. The D3-A hard subset adds the G-Cell candidate on `0048`, `0049`,
`0050`, `0051` and `0083` (for example `0083` adds its 27.6 s G-Cell route to
the 34.0 s baseline), and `0496` is never rerun. The full auto 246-board run
and refreshed D* rows run after merge.

The D3-B `0003_sensorboard_DiffIR` case is the reason the documentation keeps
a caveat: before G-Cell's optimizer single-cell guard, the G-Cell candidate
reported 32/32 routed at a lower weighted cost while its emitted SES had one
physically disconnected net, so the race selected it and lost Clean Pass even
though baseline was clean. The guard rejects single-cell optimizer candidates
and the re-run returned 0003 clean at 191.670 mm. Selection still uses only
the router's reported `routed`, `repair_recovered` and `route_cost` and does
not rerun connectivity or DRC on the SES; enabled runs should keep post-route
verification, and such defects belong in the variant's routing code. Auto is
the default because it keeps the hard-board wins with bounded extra work and
keeps the baseline fallback on regressions; always mode remains available via
`portfolio_auto=false`, and G-Cell remains opt-in as a standalone planner
because its ungated outcomes are mixed.
## The measurement boundary

The local comparison is not an official PCBWorld Engine leaderboard run.
Three details differ from the published protocol and are kept in view:

- The D3-A set includes 99 boards. Three PCBench boards with duplicate
  `Edge.Cuts` segments use geometry-preserving repaired copies; the official
  PCBWorld Engine uses its patched KiCad 9.0.8.
- The scorer uses the stock KiCad 9.0.8 AppImage DRC and the paper-era reward
  formula. It does not load the GPL Engine or use its patched DRC reporting.
- The local router is deterministic and was run once per board. Stochastic
  baselines in the paper report an @5 selection. Local times are process wall
  time on a 20-logical-CPU container, not an engine measurement.

These differences can move Potential by a small amount. That is why this page
separates algorithmic causes from measurement causes, and why the reported
claim stays "local reproduction". The local D2 runtime is also slower than the
fastest published D2 baselines; this is a completion and quality result, not a
speed claim across the board.

## What would strengthen the claim

The next step is to run the same router and the rule-based baselines through
the official PCBWorld Engine, on the official 99 D3-A, 128 D2 and 10 D3-B
sets, with the official DRC and reward path. A stronger comparison would also
rerun at least Freerouting, KRT and one RL checkpoint on this host and report
per-board failures, CP, Potential, Routability, wirelength, via count and time
together. The local harness and the caveats are already in
[Benchmarks and performance](benchmarks.md).
