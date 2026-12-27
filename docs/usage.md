# Usage

> English | [简体中文](usage.zh.md)

This page covers installation, input formats, the CLI and the MCP server. For
the internal router design see [Router architecture](router.md); for measured
results see [Benchmarks and performance](benchmarks.md).

## Install

Prebuilt archives are on the [Releases](https://github.com/NIyueeE/rurouting/releases)
page for Linux x86_64/arm64 (static musl), macOS x86_64/arm64 and Windows
x86_64.

Build from source with a stable Rust toolchain:

```bash
cargo build --release
```

The binary is `target/release/rurouting`. The default build enables the `gpu`
Cargo feature and attempts GPU obstacle-map rasterization. If no supported
adapter or driver is available it falls back to the CPU automatically. Build
without GPU dependencies with:

```bash
cargo build --release --no-default-features
```

The router is a single headless binary. It does not need a JVM, a Python
runtime or a GUI process.

## Quick start

```bash
rurouting -de tests/fixtures/two_pin.dsn \
  -do /tmp/two_pin.ses -drc /tmp/two_pin.drc.json
```

`-de` reads the design, `-do` writes a Specctra SES and `-drc` writes a JSON
clearance report.

## Input formats

| Input | Role |
|-------|------|
| `.dsn` | primary Specctra design |
| `.json` | primary `KiCad` JSON board (the schema used by Freerouting) |
| `.rules` | supplemental Specctra width, clearance, class and padstack rules |
| `.kicad_dru` | supplemental `KiCad` clearance and creepage rules |
| `.kicad_pro` | minimum track/connection width and copper-to-edge clearance, including an explicit zero |
| `.kicad_pcb` | setup trace minima, zone clearance floors and copper `gr_text` keepouts |

Join supplemental files with `+` after the primary input:

```text
-de board.dsn+board.rules+board.kicad_dru+board.kicad_pro+board.kicad_pcb
```

An initial `.ses` session is not accepted as input. The `.json` reader expects
the Freerouting `KiCad` JSON schema, not a `.kicad_pcb` file renamed to
`.json`.

### Specctra DSN

| Scope | Supported |
|-------|-----------|
| `structure` | layers, boundary shapes (duplicate representations are normalized), via names, width/clearance rules, keepouts including `wire_keepout`, planes |
| `placement` | components, placements, rotation, front/back, `lock_type position`, `place_control` flip style |
| `library` | images, pins (including pin-local rotation) and image keepouts; padstacks with circle, rect, polygon and path shapes |
| `network` | nets with pins and `fromto`, net classes with width/clearance rules and `(circuit (use_via ...))` selections |
| `wiring` | existing wires and vias, preserving `(type protect)` in SES output |

Typed rules such as `(clearance 50 (type smd_smd))` and `class_class` scopes
populate the clearance matrix over trace, SMD, pin, via, area and boundary
classes. The router and DRC query the matrix by item class. Planes take part
in connectivity, and `--router.plane_as_obstacle` can treat them as obstacles
for foreign nets.

### KiCad and EasyEDA compatibility

KiCad-exported DSNs often put a pin-local `(rotate ...)` scope before the pin
name and quote component references that contain spaces, producing references
such as `"From Stimlator"-1`. Both forms are parsed. Image keepouts for
mounting holes and connector shields are instantiated per placement.

A supplemental `.kicad_pcb` maps canonical `F.Cu`, `B.Cu` and `InN.Cu` layer
names onto DSN aliases. It also turns top-level copper `gr_text` into
conservative rectangular keepouts. A `.kicad_pro` value of
`min_copper_edge_clearance: 0` overrides the default 250 um edge rule.

EasyEDA Pro exports can contain two `boundary` entries for the same board
perimeter; identical loops are normalized before inside/outside
classification. `wire_keepout` shapes enter the obstacle model like `keepout`
shapes, existing copper marked `(type protect)` keeps that marker in SES
output, and new vias use the net class's selected `use_via` padstack.

### Supplemental files

Specctra `.rules` updates widths, typed clearances, classes and via padstacks.
`.kicad_pro` supplies minimum width and copper-to-edge overrides. `.kicad_pcb`
reads setup minima, zone clearance floors and top-level copper text. A
supplemental `.kicad_dru` translates `NetName` and `NetClass` clearance rules;
other condition terms are applied conservatively.

## CLI

```text
rurouting -de <design.dsn> -do <output.ses> [-drc <report.json>] [options]
```

- `-de <file>[+<extra>...]`: primary Specctra `.dsn` or `KiCad` `.json` board,
  plus optional `.rules`, `.kicad_dru`, `.kicad_pro` and `.kicad_pcb` files.
- `-do <file>`: write a Specctra SES.
- `-drc <file>`: write a JSON clearance report. With `-do` the report includes
  the newly routed copper; without it the report checks the input board.
- `-mp`, `--router.autorouter.max_passes <n>`: routing passes per negotiation
  round (default 10).
- `--router.autorouter.negotiation_rounds <n>`: negotiated-congestion rounds;
  1 disables negotiation (default 4).
- `--router.autorouter.max_steps <n>`: deterministic per-search A* step limit
  (default 10000000; 0 removes the limit).
- `--router.autorouter.priority_net_classes <a,b>`: comma-separated net class
  names routed before other classes.
- `--router.optimizer.enabled <true|false>`: post-route optimizer (path
  straightening, via reduction and length improvement).
- `--router.optimizer.max_passes <n>`: optimizer passes (default 2).
- `--router.optimizer.improvement_threshold <pct>`: stop when a pass improves
  the weighted route cost by less than this percent (default 2.5).
- `-mt`, `--router.max_threads <n>`: speculative routing worker threads; 0
  uses all available cores.
- `-inc`, `--router.autorouter.ignore_net_classes <a,b>`: skip nets in these
  classes.
- `--router.grid_pitch_um <um>`: override the adaptive grid pitch and disable
  the automatic finer-grid retries.
- `--router.copper_to_edge_clearance_um <um>`: board-edge clearance (default
  250 um).
- `--router.plane_as_obstacle <true|false>`: treat planes as obstacles for
  foreign nets (default false).
- `--router.fanout.enabled <true|false>`: pre-place fanout vias for components
  with at least `--router.fanout.min_pins` pins (default false, 12).
- `--router.teardrops.enabled <true|false>`: add widened teardrop stubs at
  pad-to-trace junctions (default false).
- `--router.octilinear_style.enabled <true|false>`: rewrite final traces into
  clearance-checked octilinear segments where a clear join exists (default
  false; may lengthen traces or add bends).
- `--router.gpu.enabled <true|false>`: try GPU obstacle-map rasterization when
  built with the `gpu` feature (default true in the default build; CPU
  fallback when unavailable).
- `--gui.enabled=false`, `--api_server.enabled=false` and
  `--mcp_server.enabled=false` are accepted for compatibility. The GUI and
  REST API are not implemented.
- `rurouting hello`: smoke-test command used by the image recipe.

When adaptive grid refinement runs, a successful retry prints
`refinement: N finer-grid retry(s) improved the route`. An explicit
`--router.grid_pitch_um` disables those retries. With octilinear cleanup
enabled, a changed result prints
`style: N trace(s) rewritten with octilinear segments`.

## MCP server

`rurouting mcp` speaks newline-delimited JSON-RPC 2.0 over stdio.
`rurouting mcp --http <address>` serves a stateless, JSON-only MCP 2025-06-18
Streamable HTTP endpoint at `POST /mcp` (alias `POST /v1/mcp`), plus
`GET /health` and `GET /.well-known/agent.json`.

Supported methods are `initialize`, `ping`, `tools/list` and `tools/call`.
Notifications are accepted without a response, client responses are ignored,
and JSON-RPC batches are rejected as required by protocol revision 2025-06-18.
`initialize` validates `protocolVersion`, `capabilities` and `clientInfo`,
returns `2025-06-18` (falling back to that version when another is requested)
and advertises only the `tools` capability.

The HTTP transport is stateless. It issues no `Mcp-Session-Id`, offers no SSE
stream, and returns `405 Method Not Allowed` for `GET` or `DELETE` on the MCP
endpoint. POST requests must use `Content-Type: application/json`; `Accept`
must allow JSON when present. `MCP-Protocol-Version` is validated against
`2025-06-18` when supplied. Errors use standard HTTP status codes, with
JSON-RPC error bodies for parse errors and invalid requests. Accepted
notifications and client responses return `202 Accepted` with no body.

Requests are limited to 64 KiB of headers, 32 MiB of body and 32 concurrent
connections, with 30 s socket timeouts. `Origin` headers are restricted to
loopback hosts. CORS echoes only the validated origin and never sends `*`.
Setting `RURUTING_MCP_TOKEN` requires `Authorization: Bearer <token>` on MCP
endpoint requests; preflight `OPTIONS` remains unauthenticated, and binding a
non-loopback address without a token logs a warning. `/health` and the agent
card remain public metadata.

The three tools declare JSON Schema 2020-12 `inputSchema`/`outputSchema`
contracts, titles, descriptions and behavior annotations. Input schemas forbid
unknown properties, require exactly one of `design`/`design_text`, and encode
type and range constraints. Successful `tools/call` results include a pretty
JSON text block and a `structuredContent` object that matches the output
schema. Invalid arguments return protocol error `-32602`; design parsing, I/O
and routing failures return `isError: true` tool results.

- `route`: load a DSN/KiCad file or inline `design_text`, route with optional
  overrides, write `output`/`drc_output` if given, and return board/routing
  statistics (including `gpu_maps`, `grid_refinements` and `style_traces`),
  unrouted connections, the DRC report, written paths and optionally the SES
  text.
- `drc`: run clearance checking on an existing design, optionally write the
  report to `output`, and return the JSON report.
- `inspect`: parse a design and return layers, nets, classes, planes and
  counts.

The MCP layer follows the MCP 2025-06-18
[lifecycle](https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle),
[transport](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports)
and [tools](https://modelcontextprotocol.io/specification/2025-06-18/server/tools)
specifications, plus the schema and structured-result conventions of the
official Rust SDK (`rmcp`) and MCP security guidance.

## Current scope

The router reads the input formats above, builds a clearance-aware grid and
routes with deterministic A*, negotiated rip-up, two-level finer-grid
refinement, an optional optimizer and optional octilinear cleanup. It writes
SES and DRC JSON, and exposes the same engine through the CLI and MCP server.
GPU rasterization is enabled by default in the default build and covers
obstacle maps only; CPU is the fallback.

Not implemented: a native GUI, a REST API, geometric push-and-shove, initial
`.ses` input, full `KiCad` thermal, antipad and zone topology, and full BGA
escape routing. The detailed algorithmic limits are in
[Router limitations](router.md#limitations).
