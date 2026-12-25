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
3. `src/grid.rs` builds one clearance-aware obstacle map per net class.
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
| `placement` | components, placements, rotation, front/back, `place_control` flip style |
| `library` | images and pins, padstacks with circle, rect, polygon and path shapes |
| `network` | nets with pins and `fromto`, net classes with width/clearance rules |
| `wiring` | existing wires and vias |

Typed rules such as `(clearance 50 (type smd_smd))` and `class_class` scopes
populate a clearance matrix over trace, SMD, pin, via, area and boundary
classes; the router and DRC query it by item class. Planes participate in
connectivity (a pad or via touching a plane is connected) and can be marked
as obstacles for foreign nets with `--router.plane_as_obstacle`.

## Input formats

| Input | Role |
|-------|------|
| `.dsn` | primary Specctra design |
| `.json` | primary `KiCad` JSON board (the schema used by Freerouting) |
| `.rules` | supplemental Specctra width/clearance/class/padstack rules |
| `.kicad_dru` | supplemental `KiCad` clearance/creepage rules |
| `.kicad_pro` | minimum track/connection width and copper-to-edge clearance |
| `.kicad_pcb` | setup trace minima and zone clearance floors |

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
grid pitch to account for the segment between two cell centers.

The A* search uses eight grid directions (45-degree routing), a via transition
for every pair of layers covered by a via definition, an octile heuristic and
a via cost. Each search counts popped states and stops at
`--router.autorouter.max_steps` (default 10,000,000; `0` disables the limit).
Search buffers (`g`, parent and generation stamps) are reused between
connections. The router is deterministic: nets and pins are sorted and heap
ties break on the state index.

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
the round cap (default 2; `1` disables negotiation).
`--router.autorouter.priority_net_classes` lists net class names, matched
case-insensitively, that are routed before other classes in every round.

The post-route optimizer runs after the routing passes. A connection with vias
or a route more than 50% longer than its pin-to-pin Manhattan distance is
re-routed against the full map, and a second no-via attempt is made when the
current route has vias. A weighted cost (Manhattan route length plus ten grid
pitches per via) decides whether to accept the candidate. The optimizer stops
when a pass improves the total cost by less than
`--router.optimizer.improvement_threshold` percent or after
`--router.optimizer.max_passes`.

With `--router.max_threads` above one, the router builds batches of pending
connections with distinct nets and evaluates the speculative routes against an
immutable map snapshot in parallel. Results merge in connection-index order;
a candidate that conflicts with copper accepted earlier in the batch is
deferred. For a fixed thread count and input the output is deterministic.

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

The full option list is in the [README](../README.md#cli). The GUI and REST API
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
  statistics, unrouted connections, the DRC report, written paths and
  optionally the SES text.
- `drc`: run clearance checking on an existing design, optionally write the
  report to `output`, and return the JSON report.
- `inspect`: parse a design and return layers, nets, classes, planes and
  counts.

## Performance

The implementation uses integer geometry, precomputed per-class obstacle
maps, reused A* buffers, a sweep-line DRC and the release profile from the
template (thin LTO, one codegen unit, abort on panic, stripped symbols). Each
negotiation round builds fresh obstacle maps; when fanout is disabled the
initial grid alone is planned without rasterizing obstacles, avoiding a
duplicate map build, and the initial round skips history-cost lookups.

On the reference fixture `Issue026-J2_reference.dsn` (2 layers, 24 nets,
65 pads, 33 connections) the release build routes 33/33 connections, reports
0 DRC violations and takes about 300 ms in this container with one worker
thread (about 725,000 A* nodes, 942 x 511 grid at a 50 um pitch). On this
small board eight workers are comparable; the parallel batches are aimed at
larger boards. This is a single measurement, not a benchmark suite;
`just check` keeps the correctness gates green.

In a local single-threaded corpus run over 167 DSN fixtures (15 s timeout),
all 55 baseline exit-0 fixtures kept the same exit status, routed count and
DRC count. Among the 18 fixtures that left connections unrouted in the
one-round baseline, two negotiated rounds fully route the four `DAC2020_bm07`
variants (29/30 -> 30/30), `SMDBreakouts-smd-breakout-quad` (58/64 -> 64/64)
and `Issue035-ReadPlaceScope` (218/225 -> 225/225; its DRC report still has
the same 28 pre-existing violations), and improve
`Issue508-SMD-routing-issue-demo` (3/6 -> 4/6). Boards that cannot improve pay
for the extra round: `DAC2020_bm06` goes from about 4.8 s to 9.1 s and
`Issue558-dev-board` from 4.1 s to 9.4 s in the same container.

## Prior art

The batch pipeline follows Freerouting. The negotiated-congestion loop with
per-cell history cost and failed-first ordering adapts the PathFinder-style
loop from [ecto/vcad#357](https://github.com/ecto/vcad/pull/357);
deterministic search step caps and stagnation guards follow Freerouting's
upstream work
([#1340](https://github.com/freerouting/freerouting/pull/1340),
[#1352](https://github.com/freerouting/freerouting/pull/1352),
[#1335](https://github.com/freerouting/freerouting/pull/1335)). Gridless
topological routers such as Topor and pcb-rnd use different search structures
and were reviewed but not ported.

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
  reads setup minima and zone clearance floors but not thermal relief or
  antipad topology. The `.json` reader expects the Freerouting `KiCad` JSON
  schema, not a `.kicad_pcb` file renamed to `.json`.
- Existing wiring is treated as fixed copper; the router does not optimize
  pre-existing traces.
- Keepout clearances are simplified to the keepout shape plus half a trace
  width.
- Negotiated congestion is a coarse grid-cell history heuristic, not a full
  PathFinder per-resource occupancy negotiation, so dense boards can still
  leave connections unrouted. A per-search `max_steps` limit can also make a
  large search give up early.
- MCP HTTP is stateless and JSON-only: no SSE streams, sessions/resumability,
  server-initiated requests, OAuth/OIDC or built-in TLS. Use a TLS reverse
  proxy for remote exposure and set `RURUTING_MCP_TOKEN`; only protocol
  revision 2025-06-18 is supported (other requested versions negotiate to it).

## Validation

`just check` runs the strict lint, docs-alignment, dependency and test gates.
The repository tests cover S-expression parsing, geometry, DSN parsing, the
grid, routing on one and two layers, negotiated rounds, priority classes and
step limits, DRC, SES output, the CLI, MCP JSON-RPC validation, tool schemas
and structured results, stdio and HTTP behavior, `KiCad` JSON boards,
supplemental `.rules`/`.kicad_dru`/`.kicad_pro`/`.kicad_pcb` files, fanout and
teardrops. The reference fixtures
are used only for local validation and are not committed.

## Licensing and reference

[Freerouting](https://github.com/freerouting/freerouting) (GPLv3) is the
reference implementation for the pipeline, board and rule model and routing
stages. This is an independent Rust implementation; Freerouting source code
and fixtures are not vendored. The local `reference/freerouting` checkout is
ignored by git.
