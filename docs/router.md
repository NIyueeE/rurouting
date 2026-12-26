# Router architecture

> English | [简体中文](router.zh.md)

`rurouting` is a headless Specctra DSN autorouter. It follows the Freerouting
pipeline (`DSN -> board and rule model -> autorouter -> DRC -> SES`) while
keeping the implementation small, deterministic and free of GUI or server
code.

## Pipeline

1. `src/sexpr.rs` tokenizes the S-expression grammar, including the DSN
   `string_quote` setting.
2. `src/dsn.rs` turns the parsed scopes into the board model in
   `src/model.rs`: layers, outline, pads, nets, net classes, vias, keepouts,
   planes and existing wiring.
3. `src/grid.rs` builds one clearance-aware obstacle map per net class,
   optionally rasterized on the GPU by `src/gpu.rs`/`src/gpu.wgsl` when the
   `gpu` feature is enabled.
4. `src/router.rs` decomposes nets into two-pin connections and routes them
   with A*, including vias, rip-up and path straightening.
5. `src/drc.rs` checks clearances with a sweep line over each layer.
6. `src/ses.rs` writes the routed session.

Coordinates are exact integers: a DSN coordinate is multiplied by the file
resolution, so a `(resolution um 10)` coordinate `100` becomes `1000` board
units. `src/geom.rs` uses integer arithmetic for point, segment, polygon and
shape distances.

## DSN support

| Scope | Supported |
|-------|-----------|
| `structure` | layers, boundary paths, via names, width/clearance rules, keepouts, planes |
| `placement` | components, placements, rotation, front/back, `lock_type position`, `place_control` flip style |
| `library` | images, pins (including pin-local rotation) and image keepouts; padstacks with circle, rect, polygon and path shapes |
| `network` | nets with pins and `fromto`, net classes with width/clearance rules |
| `wiring` | existing wires and vias |

Typed rules such as `(clearance 50 (type smd_smd))` and `class_class` scopes
populate a clearance matrix over trace, SMD, pin, via, area and boundary
classes; the router and DRC query it by item class. Planes participate in
connectivity (a pad or via touching a plane is connected) and can be marked
as obstacles for foreign nets with `--router.plane_as_obstacle`.

KiCad-exported DSNs commonly put a pin-local `(rotate ...)` scope before the
pin name and quote component references that contain spaces, producing pin
references such as `"From Stimlator"-1`; both forms are parsed, as are image
keepouts (mounting holes and connector shield areas) instantiated per
placement. Supplemental `.kicad_pcb` files map canonical `F.Cu`/`B.Cu`/`InN.Cu`
layers onto DSN aliases and turn top-level copper `gr_text` graphics into
conservative rectangular keepouts. A `.kicad_pro` `min_copper_edge_clearance`
of `0` is honored as an explicit zero override of the default 250 um edge rule.

## Input formats

| Input | Role |
|-------|------|
| `.dsn` | primary Specctra design |
| `.json` | primary `KiCad` JSON board (the schema used by Freerouting) |
| `.rules` | supplemental Specctra width/clearance/class/padstack rules |
| `.kicad_dru` | supplemental `KiCad` clearance/creepage rules |
| `.kicad_pro` | minimum track/connection width and copper-to-edge clearance (including explicit zero) |
| `.kicad_pcb` | setup trace minima, zone clearance floors and copper `gr_text` keepouts |

Supplemental files are joined with `+` after the primary input, for example
`-de board.dsn+board.rules+board.kicad_dru+board.kicad_pro+board.kicad_pcb`.
An initial `.ses` session is not accepted as input.

## Routing algorithm

Connections come from explicit `fromto` pairs, or from a minimum spanning tree
over the pads of a net when no `fromto` is present. A union-find over each
net's pads, existing traces, existing vias and planes removes connections that
already exist. For a net with a plane, components not touching the plane are
routed to the plane; layers whose `(type ...)` is not `signal` are only used
for via landings, not for horizontal traces.

For every net class, `src/grid.rs` rasterizes board edges, keepouts, pads,
existing traces, existing vias and the outline into a map. A cell stores `0`
for free space, `1 + net` for copper of a known net, and a hard marker for
blocked space. A board-edge clearance cell can be overridden by a pad, so pins
placed near the outline remain reachable; a real copper conflict cannot be
overridden. Obstacle inflation is `clearance + trace_width / 2` and adds one
grid pitch to account for the segment between two cell centers. Path shapes
are rasterized by scanning a row-wise corridor around each segment instead of
its full bounding box, and per-class maps are built in parallel on the worker
pool when multiple classes and workers are available.

The A* search uses eight grid directions (45-degree routing), a via transition
for every layer reachable through a via definition, an octile heuristic and a
via cost. Its open set is a reusable monotone radix heap with packed 64-bit
`(f, g)` keys; the consistent octile heuristic and non-negative edge/history
costs keep keys monotone. Search state packs generation and g into one `u64`
per state plus a parent array, and those buffers are reused between
connections. Via links are grouped by via definition so passability is checked
once per definition at each cell, and equal-key heap entries pop in insertion
order. Each search counts popped states and stops at
`--router.autorouter.max_steps` (default 10,000,000; `0` disables the limit).
The router is deterministic: nets and pins are sorted and parallel batches
merge in connection-index order.

Before a search (except plane-target searches), a bounded reverse reachability
BFS starts from the target states and mirrors the forward orthogonal,
diagonal-side and via passability rules. If it exhausts the target component
without reaching a source, the search returns `None` without popping an A*
state; if it reaches its 2048-cell budget, it assumes the target may be
reachable and falls back to A*. It therefore never prunes a budget-exceeded or
plane-target search, while trapped pads and keepout pockets fail in a few
hundred cell visits instead of millions of A* expansions.

A failed connection falls back to a soft search that may cross foreign nets at
a high cost. The crossed nets are ripped up, the maps are rebuilt, and the
pass loop retries them. `--router.autorouter.max_passes` bounds the passes in
one negotiation round. Routed paths are straightened with a line-of-sight pass
over the obstacle map, then collinear points are removed.

After a round leaves connections unrouted, the router deposits an integer
history cost on the grid cells along the Manhattan corridor between each failed
connection's pins and starts another round from a fresh obstacle map. The next
round orders failed connections first, keeping priority net classes ahead of
other classes and then sorting by failure count, direct pin distance and
index. The A* step cost includes the history cost of the entered cell, so
later routes prefer to avoid repeatedly contested corridors. The router keeps
the round with the most routed connections; two consecutive rounds without an
improvement stop the loop early. `--router.autorouter.negotiation_rounds` sets
the round cap (default 4; `1` disables negotiation).
`--router.autorouter.priority_net_classes` lists net class names, matched
case-insensitively, that are routed before other classes in every round.

Within a negotiation round, a pass that leaves pending connections ends the
round when it removed no copper through rip-up and deferred no speculative
candidate because of a conflict with copper accepted earlier in its parallel
batch; with no removed copper, further passes can only add obstacles, while a
conflict-deferred candidate must re-search against the updated batch map. The
pass loop also hashes the deterministic routed trace/via geometry plus the
sorted pending set after each pass and ends the round when a hash repeats,
preventing rip-up/reroute oscillation from consuming every pass attempt. The
next negotiation round still starts from a fresh map with corridor history and
failed-first order.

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
This keeps speculative batch conflicts from turning into a quality loss.

With `--router.fanout.enabled`, SMD pads of components with at least
`--router.fanout.min_pins` unique pins receive a short stub to a via on the
first free ring cell (2-16 grid cells away). With
`--router.teardrops.enabled`, routed trace endpoints touching a same-net pad
receive a widened stub (twice the trace width, up to twice the width in
length); a stub is accepted only after an exact clearance check against
foreign copper.

The grid pitch is adaptive: by default it is one quarter of the smallest
clearance, clamped to 25-100 um. A grid with more than four million cells per
layer is coarsened automatically.

When no explicit `--router.grid_pitch_um` is given and all negotiation rounds
leave connections unrouted, `route_board` retries at up to two finer levels
(half and quarter of the adaptive pitch, each snapped down to a whole
micrometre, still auto-coarsened to at most four million cells per layer and
skipping a level whose effective pitch repeats the previous one). A finer
result replaces the current best only when it routes more connections. All
attempts' A* nodes, passes and GPU map counts are summed, the winning grid
geometry is reported, and `grid_refinements` counts the retries that improved
the route. Explicit grid pitch disables these retries.

With `--router.octilinear_style.enabled` (MCP `octilinear_style_enabled`), a
post-optimizer pass rewrites each final route trace into octilinear segments
(horizontal, vertical or 45-degree) wherever a clear one- or two-segment join
exists. A deterministic greedy scan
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
statistics expose `style_traces`.

`(lock_type position)` is parsed into the placement model and written back by
the SES writer; other lock types are ignored. This records which components
are immovable and is the precondition for a future opt-in placement-adjust
pass: translate only unlocked components by small grid offsets, reject
pad-overlap, outline and keepout conflicts before routing, reroute the board
and accept only a move that improves routed count, DRC and weighted route cost
after a displacement penalty. Such a pass would also need to carry the moved
pads and placement through routing, DRC and SES/MCP output. No placement
adjustment is performed yet.

## GPU obstacle rasterization

The `gpu` Cargo feature (off by default) adds an optional `wgpu` 31 + WGSL
compute path for clearance-aware obstacle maps. Build it with
`cargo build --release --features gpu` and opt in per run with
`--router.gpu.enabled=true` (or MCP `gpu_enabled`). Default builds have no GPU
dependencies and keep the CPU/rayon path.

The GPU path enumerates Vulkan and DX12 adapters, ignores CPU/software
adapters, requires `SHADER_INT64` and enough storage-buffer capacity, prefers
discrete GPUs and prefers Vulkan among equally ranked devices. Linux therefore
needs the NVIDIA driver and Vulkan ICD plus the Vulkan loader (`libvulkan1`);
slim containers also need the GLVND runtime (`libegl1`) for the NVIDIA ICD to
load. Windows uses the
NVIDIA Vulkan driver; the DX12 backend is selected only when that adapter
exposes `SHADER_INT64` (otherwise execution falls back to CPU).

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
±2^29 board-unit safe range, a map target exceeds 40M layer-cells or 4M tiles,
an inflation is negative, or device startup is not expected to amortize. The
startup threshold is lower once a device is initialized and scales with
`sqrt(min(classes, CPU workers))`, so small boards and high-core-count runs
stay on the faster CPU/rayon path. Requesting the GPU path without rasterization
prints a CLI note and reports zero GPU maps. CLI output adds
`gpu: N obstacle map(s) rasterized`; MCP route results include `gpu_maps`.

Only base map rasterization runs on the GPU; A*, rip-up/reroute, optimization,
DRC and SES writing remain exact CPU code. The feature needs no CUDA toolkit
and does not support multiple GPUs. It is compile-checked for
`x86_64-pc-windows-msvc` and `x86_64-unknown-linux-musl`; runtime validation
used Linux Vulkan on the RTX 2060 host.

## Design-rule checking

`src/drc.rs` checks different-net pads, traces and vias on each layer with
exact shape distances. A sweep line keeps the candidate set small. It also
checks copper against the board outline using the configured copper-to-edge
clearance. The result is a JSON document with the layer, nets, item types,
position and required clearance.

Pads that intentionally sit on or near the board outline are reported as edge
clearance violations, as they are in a full DRC. Pass
`--router.copper_to_edge_clearance_um=0` to disable the edge check.

## SES output

`src/ses.rs` writes the placement, the used via padstacks and one
`network_out` net entry with `wire` paths and `via` entries. Coordinates and
widths are in board units, using the resolution of the input file.

## CLI

The CLI mirrors the headless Freerouting entry points that matter for
batch routing:

```text
rurouting -de design.dsn+board.kicad_pro -do design.ses [-drc report.json] [options]
```

The full option list is in the [README](../README.md#cli).
`--router.gpu.enabled <true|false>` enables the optional GPU rasterizer when
the binary was built with the `gpu` feature (default false). With adaptation
enabled, successful finer-grid retries print
`refinement: N finer-grid retry(s) improved the route`; an explicit
`--router.grid_pitch_um` disables the automatic retries. With
`--router.octilinear_style.enabled=true`, a changed result prints
`style: N trace(s) rewritten with octilinear segments`. The GUI and REST API
switches are accepted only with `false`; enabling them is an error.

## MCP server

`rurouting mcp` speaks newline-delimited JSON-RPC 2.0 over stdio.
`rurouting mcp --http <address>` serves a stateless, JSON-only MCP 2025-06-18
Streamable HTTP endpoint at `POST /mcp` (alias `POST /v1/mcp`), plus
`GET /health` and `GET /.well-known/agent.json`. Supported methods are
`initialize`, `ping`, `tools/list` and `tools/call`; notifications are accepted
without a response, client responses are ignored, and JSON-RPC batches are
rejected as required by protocol revision 2025-06-18. `initialize` validates
`protocolVersion`, `capabilities` and `clientInfo`, returns `2025-06-18`
(falling back to that version when another is requested) and advertises only
the `tools` capability. The HTTP transport is stateless: it issues no
`Mcp-Session-Id`, offers no SSE stream, and returns `405 Method Not Allowed`
for `GET` or `DELETE` on the MCP endpoint.

POST requests must use `Content-Type: application/json`; `Accept` must allow
JSON when present. `MCP-Protocol-Version` is validated against `2025-06-18`
when supplied. HTTP errors use standard status codes (`400` parse/invalid
request or unsupported protocol version, `401` bearer auth, `403` disallowed
Origin, `405` unsupported method, `406` incompatible Accept, `411` missing
Content-Length, `413` body too large, `415` unsupported media type, `431`
headers too large, `501` Transfer-Encoding); JSON payload parse errors and
invalid JSON-RPC requests carry a JSON-RPC error body, while HTTP framing
errors use a small JSON error object. Accepted notifications and client
responses return `202 Accepted` with no body. Requests are limited to 64 KiB of headers, 32 MiB
of body and 32 concurrent connections with 30 s socket timeouts. `Origin`
headers are restricted to loopback hosts (`localhost`, `127.0.0.1`, `[::1]`);
CORS echoes only the validated origin and never sends `*`. When
`RURUTING_MCP_TOKEN` is set, MCP endpoint requests require
`Authorization: Bearer <token>` (constant-time comparison; preflight `OPTIONS`
remains unauthenticated); binding a non-loopback address without a token logs
a warning. `/health` and the agent card remain public metadata.

The three tools declare JSON Schema 2020-12 `inputSchema`/`outputSchema`
contracts, titles, descriptions and behavior annotations. Input schemas forbid
unknown properties, require exactly one of `design`/`design_text`, and encode
type/range constraints. Successful `tools/call` results include a pretty JSON
text block for backward compatibility and a `structuredContent` object that
matches the output schema; invalid arguments return protocol error `-32602`,
while design parsing, I/O and routing failures return `isError: true` tool
results.

- `route`: load a DSN/KiCad file or inline `design_text`, route with optional
  overrides, write `output`/`drc_output` if given, and return board/routing
  statistics (including `gpu_maps`, `grid_refinements` and `style_traces`),
  unrouted connections, the DRC report, written paths and optionally the SES
  text.
- `drc`: run clearance checking on an existing design, optionally write the
  report to `output`, and return the JSON report.
- `inspect`: parse a design and return layers, nets, classes, planes and
  counts.

## Performance

The implementation uses integer geometry, precomputed per-class obstacle maps,
reused A* buffers, a sweep-line DRC and the release profile from the template
(thin LTO, one codegen unit, abort on panic, stripped symbols). Obstacle maps
are rasterized with row-wise segment corridors, reused by the optimizer and
fanout stage, and built per class on the `rayon` worker pool. A* uses a
reusable monotone `radix-heap` queue with packed 64-bit keys, packed search
state and grouped via links. The initial round skips history-cost lookups.
Default builds add only `radix-heap` and `rayon`; JSON parsing uses
`serde_json`. The optional `gpu` feature adds `wgpu` 31.0.1 and `pollster`
1.0.3, with no CUDA toolkit. `smallvec`/`arrayvec`, `rustc-hash`/`foldhash`/
`ahash`, indexed priority-queue crates and `mimalloc`/jemalloc were evaluated
but not added: after buffer and map reuse, per-search small allocations and
hash lookups are not hot, and C allocators complicate static musl and
cross-platform builds.

Representative release-build wall-clock results on this 20-logical-CPU
container (default uses available parallelism; single-thread uses
`--router.max_threads=1`):

| Fixture | Baseline 1 thread | Optimized 1 thread | Baseline default | Optimized default |
|---------|-------------------|--------------------|------------------|-------------------|
| `Issue026-J2_reference.dsn` | 0.29 s | 0.18 s | 0.34 s | 0.20 s |
| `Issue508-DAC2020_bm09.dsn` | 6.03 s | 2.43 s | 6.38 s | 1.80 s |
| `Issue027-zMRETestFixture.dsn` | 9.00 s | 3.65 s | 10.10 s | 2.15 s |
| `PCBench-SMDBreakouts-smd-breakout-quad.dsn` | 9.85 s | 7.08 s | 7.46 s | 5.13 s |

`Issue026-J2_reference.dsn` (2 layers, 24 nets, 65 pads, 33 connections)
routes 33/33 connections with 0 DRC violations in about 180 ms with one worker
and about 200 ms with the default pool (about 727,000 A* nodes, 942 x 511 grid
at a 50 um pitch). These are spot measurements, not a formal benchmark suite;
`just check` keeps the correctness gates green.

On the container's NVIDIA GeForce RTX 2060 (driver 620.70.06, Vulkan 1.4.357),
the optional `gpu` feature with `--router.gpu.enabled=true` and
`--router.max_threads=1` reduced `Issue027-zMRETestFixture.dsn` wall time from
about 3.4-3.6 s to 2.4-2.6 s (roughly 25% lower; 10 obstacle maps rasterized
on the GPU) with byte-identical SES output. Its map build fell from
about 1.55 s on one CPU thread to about 0.30 s warm, plus 0.18-0.31 s one-time
device and pipeline initialization. That cold startup cannot beat the 20-core
CPU path for this board, and small boards gain nothing, so the built-in
cold/warm thresholds kept `Issue508-DAC2020_bm09.dsn`,
`PCBench-SMDBreakouts-smd-breakout-quad.dsn` and the default 20-thread
`Issue027` run on CPU with unchanged timing. The GPU path targets CPU-limited
or single-thread map building, very class/shape-heavy boards and long-lived
processes (such as MCP) after initialization; A* and DRC still run on the CPU.

In a local single-threaded corpus run over 167 DSN fixtures (15 s timeout),
all 55 baseline exit-0 fixtures kept the same exit status, routed count and
DRC count. Among the 18 fixtures that left connections unrouted in the
one-round baseline, two negotiated rounds fully route the four `DAC2020_bm07`
variants (29/30 -> 30/30), `SMDBreakouts-smd-breakout-quad` (58/64 -> 64/64)
and `Issue035-ReadPlaceScope` (218/225 -> 225/225; its DRC report still has
the same 28 pre-existing violations), and improve
`Issue508-SMD-routing-issue-demo` (3/6 -> 4/6). Boards that cannot improve pay
for the extra round: `DAC2020_bm06` goes from about 4.8 s to 9.1 s and
`Issue558-dev-board` from 4.1 s to 9.4 s in the same container. The optimized
build was rechecked against those 55 and 18 fixtures with identical exit
status, routed count and DRC count; repeated runs with fixed thread count
produce identical SES output.

A follow-up algorithm pass measured against commit `8bcf306` on the same
container (one representative run; default is the 20-thread pool):

| Fixture | Baseline 1T | New 1T | Baseline default | New default | Routed baseline -> new |
|---------|-------------|--------|------------------|-------------|------------------------|
| `Issue027-zMRETestFixture.dsn` | 3.6 s | 3.6 s | 2.1 s | 2.2 s | 188/188 -> 188/188 |
| `PCBench-SMDBreakouts-smd-breakout-quad.dsn` | 7.0 s | 2.0 s | 5.8 s | 2.2 s | 64/64 -> 64/64 |
| `Issue508-DAC2020_bm07.dsn` | 1.4 s | 0.6 s | 0.3 s | 0.3 s | 30/30 -> 30/30 |
| `Issue508-DAC2020_bm06.dsn` | 6.1 s | 0.8 s | 6.7 s | 0.9 s | 52/57 -> 57/57 |
| `Issue558-dev-board.dsn` | 6.4 s | 2.0 s | 6.9 s | 6.9 s | 53/59 (1T), 53/59 -> 59/59 (default) |
| `Issue035-ReadPlaceScope.dsn` | 7.3 s | 7.1 s | 19.0 s | 9.7 s | 225/225 (1T), 219/225 (default) |
| `Issue034-Green14SegLED.dsn` | 18.9 s | 18.8 s | 9.2 s | 9.1 s | 113/113 -> 113/113 |

The single-thread `Issue027` and `Issue034` runs, and the optimizer-heavy
`Issue035`, are dominated by exact optimizer/A* work that the reachability and
negotiation changes do not remove. In a local 233-fixture corpus run of the
pruning/cycle build (single-thread, 20 s timeout), no fixture that completed in the baseline
changed exit code, routed count or DRC count; 33 baseline-timeout fixtures
completed within 20 s (baseline timeouts 57 -> 24 over the same run) and total
wall time on the 176 fixtures completed by both fell about 21.5%. On the 100
fixtures still unrouted or timed out after that pruning/cycle pass, the final
refinement/conflict-guard build had zero regressions, completed 28 baseline
timeouts, and improved all four `DAC2020_bm06` variants from 52/57 to 57/57. A
20-fixture default-thread comparison also had zero regressions, including the
`bm06` and `Issue558` completion gains above.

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

The MCP layer follows the MCP 2025-06-18
[lifecycle](https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle),
[transport](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports)
and [tools](https://modelcontextprotocol.io/specification/2025-06-18/server/tools)
specifications and the schema/structured-result conventions of the official
Rust SDK (`rmcp`) and MCP security guidance: JSON Schema 2020-12 tool
contracts, structured results with text fallback, loopback Origin checks and
optional bearer authentication.

## Limitations

- No geometric push-and-shove: conflicts are resolved by rip-up/reroute and
  the optimizer re-routes or straightens candidates. Fanout uses a heuristic
  ring search rather than full BGA escape logic, and teardrops are widened
  straight stubs rather than tapered polygons.
- No initial `.ses` session input. `.kicad_dru` evaluates `NetName`/`NetClass`
  conditions and applies other condition terms conservatively; `.kicad_pcb`
  reads setup minima, zone clearance floors and top-level copper `gr_text`
  keepouts but not thermal relief, antipad topology, copper zones or footprint
  text. The `.json` reader expects the Freerouting `KiCad` JSON schema, not a
  `.kicad_pcb` file renamed to `.json`.
- Existing wiring is treated as fixed copper; the router does not optimize
  pre-existing traces.
- Placement is fixed during routing. Locked component positions survive
  parsing and SES output, but no automatic component micro-adjustment is
  implemented.
- Octilinear style cleanup is opt-in and geometric only: it rewrites a trace
  only where a one- or two-segment octilinear shortcut is clear, can increase
  length or bend count, and does not change routing decisions or via count.
- Keepout clearances are simplified to the keepout shape plus half a trace
  width.
- Negotiated congestion is a coarse grid-cell history heuristic, not a full
  PathFinder per-resource occupancy negotiation, so dense boards can still
  leave connections unrouted. A per-search `max_steps` limit can also make a
  large search give up early. Reverse reachability pruning has a 2048-cell
  budget and no cross-connection cache; larger disconnected components still
  fall back to A*. Adaptive grid refinement uses up to two finer levels only
  for the adaptive default pitch and replaces the current result only when a
  level routes more connections; physically inaccessible pads still need an
  explicit finer `--router.grid_pitch_um`, fanout or necked-width support (for
  example the SMD demo stays at 4/6 and CONGFLOCK at 5/10 at default settings,
  while `Issue558` reaches 94/94 after two refinement levels but takes about a
  minute single-threaded on the validation container).
- GPU acceleration is an opt-in `gpu` feature, not part of the default build
  or default-release command, and requires a Vulkan/DX12 adapter with
  `SHADER_INT64`; GPU rasterization covers obstacle maps only. A*, rip-up,
  optimizer, DRC and SES are CPU code, planes are applied on the CPU after GPU
  rasterization, and small boards or high-core-count cold runs deliberately
  stay on CPU because device initialization costs more than it saves. There is
  no CUDA/OpenCL backend or multi-GPU split.
- MCP HTTP is stateless and JSON-only: no SSE streams, sessions/resumability,
  server-initiated requests, OAuth/OIDC or built-in TLS. Use a TLS reverse
  proxy for remote exposure and set `RURUTING_MCP_TOKEN`; only protocol
  revision 2025-06-18 is supported (other requested versions negotiate to it).

## Validation

`just check` runs the strict lint, docs-alignment, dependency and test gates
on the default CPU build. The repository tests cover S-expression parsing,
geometry, DSN parsing, the grid, routing on one and two layers, negotiated
rounds, priority classes and step limits, bounded reachability pruning,
no-ripup/cycle pass termination, two-level adaptive refinement, DRC, SES output,
octilinear style cleanup, locked placement round-trips, rotated/quoted DSN
pin parsing, image keepouts, copper-text keepouts and project edge overrides,
the CLI, MCP JSON-RPC validation, tool schemas and structured results, stdio
and HTTP behavior, `KiCad` JSON boards, supplemental
`.rules`/`.kicad_dru`/`.kicad_pro`/`.kicad_pcb` files, fanout and teardrops.
`cargo test --features gpu` additionally runs the GPU-vs-CPU map equivalence
test when a suitable adapter exists, and the CLI test accepts
`--router.gpu.enabled` in both feature configurations. The reference fixtures
are used only for local validation and are not committed.

The separate harness under `bench/pcbworld/` covers the three PCBWorld-Bench
splits with the official SES converter, KiCad 9 DRC and the paper-era
`drc_dense_promoted` reward. The local 2026-12-26 run routed all 237 boards
(D2 128, D3-A 99, D3-B 10) with zero error-level KiCad DRC violations; the
summary and full Table 3 comparison are in `README.md`.

## Licensing and reference

[Freerouting](https://github.com/freerouting/freerouting) (GPLv3) is the
reference implementation for the pipeline, board and rule model and routing
stages. This is an independent Rust implementation; Freerouting source code
and fixtures are not vendored. The local `reference/freerouting` checkout is
ignored by git.
