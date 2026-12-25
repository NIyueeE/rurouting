# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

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
- MCP server over stdio and HTTP JSON-RPC (`POST /v1/mcp`) with `route`,
  `drc` and `inspect` tools, plus the shared engine configuration layer and
  `serde_json` for protocol/JSON parsing.
- Input compatibility: `KiCad` JSON boards as primary input, and `+`-joined
  Specctra `.rules`, `KiCad` `.kicad_dru`, `.kicad_pro` and `.kicad_pcb`
  supplemental rules; `.kicad_pro` supplies copper-to-edge and minimum width
  floors, `.kicad_dru` translates clearance/creepage constraints.
- Optional fanout stage for high-pin-count components and optional widened
  teardrop stubs at pad-to-trace junctions, both validated against foreign
  copper.
- Reserved `rurouting mcp` entry point; the protocol is not implemented yet.
- Self-authored DSN fixtures and end-to-end CLI tests for one- and two-layer
  routing, DRC, SES output and the `mcp` exit code.

### Changed

- The template's hello-world binary became the `rurouting` CLI. The image
  smoke test calls the `rurouting hello` subcommand.
- The grid pitch adapts to the smallest clearance (quarter clearance, clamped
  to 25-100 um) and is coarsened when a layer would exceed four million cells.
- The README pair, project structure table and new router architecture pages
  describe the implemented pipeline and its current limitations.

### Fixed

- DSN files with `(string_quote ")` parse correctly.
- Nets that only declare `fromto` connections still assign pads to the net.
- Polygon clearance checks include the closing edge, and pads can override
  board-edge clearance without overriding real copper conflicts.
