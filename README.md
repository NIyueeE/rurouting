# rurouting

> A deterministic Rust PCB autorouter for Specctra DSN designs.

[![CI](https://github.com/NIyueeE/rurouting/actions/workflows/ci.yml/badge.svg)](https://github.com/NIyueeE/rurouting/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/NIyueeE/rurouting)](https://github.com/NIyueeE/rurouting/releases)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE)

[English](README.md) | [简体中文](README.zh.md)

A headless autorouter for PCB designs that speak the Specctra DSN interface.
It reads a `.dsn` design, builds the board and rule model, routes nets with a
deterministic grid maze router, checks clearances and writes a `.ses` session.

**PCBWorld-Bench (v0.1.1, local reproduction):** 100% Clean Pass on D2 (128/128),
D3-A (99/99) and D3-B (10/10), with zero KiCad DRC errors. See the
[benchmark results](#pcbworld-benchmark).

The repository starts from the
[rust-agents-template](https://github.com/NIyueeE/rust-agents-template)
scaffold and keeps its strict lint policy and layered check pipeline:
pre-commit, pre-push and CI.

## Features

- Headless CLI: `rurouting -de design.dsn -do design.ses`; no GUI and no REST
  API server. The MCP server runs over stdio or HTTP.
- Single headless Rust binary; no JVM or Python runtime. The CLI and MCP
  server share the same routing engine.
- Specctra DSN reader for structure, placement, library, network and wiring
  scopes, including net classes, vias, keepouts, existing copper and locked
  component placements. It accepts KiCad-exported rotated image pins, quoted
  pin references with `-pin` suffixes, image keepouts and layer aliases;
  `.kicad_pcb`/`.kicad_pro` supplements add copper-text keepouts and
  board-rule edge clearances.
- Supplemental input: Specctra `.rules`, `KiCad` `.kicad_dru`/`.kicad_pro`/
  `.kicad_pcb`, and primary `KiCad` JSON boards.
- Deterministic grid maze router: per-net-class obstacle maps, monotone
  radix-heap A* search with bounded reverse reachability pruning, corridor
  obstacle rasterization, map reuse and rayon-backed parallel workers,
  layer changes through vias, `fromto` and MST connection planning,
  rip-up/reroute passes, state-cycle/pass-stagnation termination, adaptive
  two-level finer-grid refinement, path straightening and an optional
  clearance-checked octilinear style rewrite.
- Design-rule checking with a JSON report, and a Specctra SES writer.
- Optional GPU obstacle-map rasterization behind the `gpu` Cargo feature
  (`cargo build --release --features gpu`): `wgpu` 31 + exact 64-bit WGSL
  compute on Vulkan/DX12 for Windows and Linux, with automatic CPU/rayon
  fallback when no suitable adapter is present (see
  [GPU rasterization](docs/router.md#gpu-obstacle-rasterization)).
- Latest stable toolchain: `rust-toolchain.toml` declares
  `channel = "stable"`, so rustup resolves the newest stable release on each
  machine; `clippy` and `rustfmt` are required components.
- Strict lints: `unsafe_code = "forbid"`; clippy `all` and `pedantic` are
  denied (see [Lint policy](docs/lint-policy.md)).
- Layered check gates: pre-commit runs the fast checks, pre-push runs the heavy
  checks, and CI adds the release build, macOS/Windows tests, an image smoke
  test and workflow/hook lint (see [Checks](docs/checks.md)).
- Reviewed, tag-driven releases: `just tag` runs a local release review.
  Pushing a `v*` tag publishes a draft release with five archives
  (Linux x86_64/arm64, macOS arm64/x86_64, Windows x86_64), SHA-256 files,
  a CycloneDX SBOM, build attestations and a GHCR image
  (see [Release](docs/release.md)).
- Rust 2024 edition.

## Quick start

```bash
git clone https://github.com/NIyueeE/rurouting.git
cd rurouting

# one-time setup per clone: activate hooks + install missing tools
just setup   # (or manually: git config core.hooksPath githooks)

# route a fixture and write a session plus a DRC report
cargo run -- -de tests/fixtures/two_pin.dsn \
  -do /tmp/two_pin.ses -drc /tmp/two_pin.drc.json

# optional: build with GPU obstacle-map rasterization
cargo build --release --features gpu

# run the full local check chain (pre-commit + pre-push) any time
just check

# optional: build and smoke-test the GHCR image locally
# (Linux; needs musl-tools and docker or podman)
just image
```

## CLI

```text
rurouting -de <design.dsn> -do <output.ses> [-drc <report.json>] [options]
```

- `-de <file>[+<extra>...]`: primary Specctra `.dsn` or `KiCad` `.json` board,
  plus optional `.rules`, `.kicad_dru`, `.kicad_pro` and `.kicad_pcb` files
  separated by `+`.
- `-do <file>`: output Specctra SES.
- `-drc <file>`: write a JSON clearance report. If `-do` is given the report
  includes the newly routed copper; otherwise it checks the input board.
- `-mp`, `--router.autorouter.max_passes <n>`: routing passes per negotiation
  round (default 10).
- `--router.autorouter.negotiation_rounds <n>`: negotiated-congestion rounds;
  1 disables negotiation (default 4).
- `--router.autorouter.max_steps <n>`: deterministic per-search A* step limit
  (default 10000000; 0 disables the limit).
- `--router.autorouter.priority_net_classes <a,b>`: comma-separated net class
  names routed before other classes.
- `--router.optimizer.enabled <true|false>`: post-route optimizer (path
  straightening, via reduction and length improvement).
- `--router.optimizer.max_passes <n>`: optimizer passes (default 2).
- `--router.optimizer.improvement_threshold <pct>`: stop when a pass improves
  the weighted route cost by less than this percent (default 2.5).
- `--router.max_threads <n>`: speculative routing worker threads; 0 uses all
  available cores (default).
- `--router.autorouter.ignore_net_classes <a,b>`: skip nets in these classes.
- `--router.grid_pitch_um <um>`: override the adaptive grid pitch (also
  disables the automatic finer-grid retries).
- `--router.copper_to_edge_clearance_um <um>`: board-edge clearance
  (default 250 um).
- `--router.plane_as_obstacle <true|false>`: treat planes as obstacles for
  foreign nets (default false).
- `--router.fanout.enabled <true|false>`: pre-place fanout vias for components
  with at least `--router.fanout.min_pins` pins (default false, 12).
- `--router.teardrops.enabled <true|false>`: add widened teardrop stubs at
  pad-to-trace junctions (default false).
- `--router.octilinear_style.enabled <true|false>`: rewrite final traces into
  clearance-checked octilinear segments where a clear 45-degree join exists
  (default false; MCP `octilinear_style_enabled`; may lengthen traces or add
  bends).
- `--router.gpu.enabled <true|false>`: try GPU obstacle-map rasterization
  when built with `--features gpu` (default false; CPU fallback otherwise).
- `--gui.enabled=false`, `--api_server.enabled=false` and
  `--mcp_server.enabled=false` are accepted for compatibility.
- `rurouting mcp`: newline-delimited JSON-RPC 2.0 over stdio;
  `rurouting mcp --http <addr>` serves a stateless JSON-only MCP 2025-06-18
  Streamable HTTP endpoint at `POST /mcp` (alias `/v1/mcp`), plus `/health`
  and `/.well-known/agent.json`. Requires `Content-Type: application/json`,
  validates loopback `Origin` values and optional `MCP-Protocol-Version`,
  and requires Bearer auth when `RURUTING_MCP_TOKEN` is set. Tools: `route`,
  `drc`, `inspect`, with JSON Schema 2020-12 contracts and structured content.
- `rurouting hello`: smoke-test command used by the image recipe.

See [docs/router.md](docs/router.md) for the architecture, algorithm and
current limitations.

## Implementation status

Implemented: DSN structure/placement/library/network/wiring parsing, net
classes and the clearance matrix (typed item classes and class pairs), pad and
via geometry, existing-wiring and plane connectivity, grid A* routing with a
monotone radix heap, bounded reverse reachability pruning, corridor obstacle
rasterization, map reuse and rayon-backed parallel map/search workers, via
transitions, `fromto` and MST connection planning, rip-up and reroute,
negotiated-congestion history rounds, priority net classes, deterministic
search step limits, state-cycle/pass-stagnation termination, two-level adaptive
finer-grid refinement, the post-route optimizer, optional octilinear style rewrite,
locked placement preservation and deterministic speculative multithreading,
DRC and SES output,
Specctra `.rules` and `KiCad`
`.kicad_dru`/`.kicad_pro`/`.kicad_pcb`/JSON input, opt-in fanout and teardrop
stages.

Implemented: the MCP 2025-06-18 server (stdio and stateless Streamable HTTP,
validated JSON-RPC, schema-constrained `route`/`drc`/`inspect` tools with
structured results, Origin/CORS checks and optional Bearer auth), plus optional
feature-gated `wgpu`/WGSL GPU obstacle-map rasterization with CPU fallback.

Not implemented yet: GUI and REST API, geometric push-and-shove, initial `.ses`
session input, and full `KiCad` thermal/antipad/topology modeling.

## PCBWorld benchmark

Local runs cover all three official PCBWorld-Bench splits: D2 (128 synthetic
two-layer boards, official `generate_2layer_v2` task parameters, seed 9999),
D3-A (all 99 small real `PCBench` boards) and D3-B (all 10 medium real
`PCBench` boards). Boards were generated or preprocessed with the official
chain; three D3-A boards whose `Edge.Cuts` layer contained duplicate segments
were repaired with the helper in `bench/pcbworld/` (stock KiCad 9.0.2 rejects
them as `invalid_outline`, while the official 9.0.8 Engine includes them).
Each board was routed from its DSN with the matching unrouted `.kicad_pcb` and
`.kicad_pro` supplements under default router settings (optimizer, four
negotiation rounds, automatic grid refinement, 20 logical CPUs, octilinear
style off), converted with PCBWorld's `ses_to_kicadpcb.py` and scored with
stock KiCad 9.0.2. Clean Pass means every connection is routed and no
error-level DRC violation remains; Routability is the routed share of required
connections. Potential gain is computed from the paper-era
`drc_dense_promoted` reward by the independent equivalent scorer in
`bench/pcbworld/score.py` (official formula and stock KiCad DRC; no PCBWorld
Engine build).

| Split | Boards | Clean Pass | DRC errors | Routability | Pot. | Mean WL | Mean vias | Mean time |
|-------|--------|------------|------------|-------------|------|---------|-----------|-----------|
| D2, synthetic | 128 | 128/128 (100%) | 0 | 1.00 | 17.25 | 325.0 mm | 3.70 | 1.09 s |
| D3-A, real | 99 | 99/99 (100%) | 0 | 1.00 | 23.73 | 116.5 mm | 3.05 | 0.52 s |
| D3-B, real | 10 | 10/10 (100%) | 0 | 1.00 | 66.05 | 418.2 mm | 17.6 | 2.72 s |

All 237 boards route every connection with zero error-level KiCad DRC
violations. The harness and exact reproduction commands are in
[`bench/pcbworld/README.md`](bench/pcbworld/README.md).

Published peer rows below are from PCBWorld v1.2.2 / arXiv:2607.05915 Table 3
(not rerun locally); each cell is `CP / Pot. / Rout. / Time (s)` for the D2,
D3-A and D3-B columns. The local row is the v0.1.1 release, uses the
paper's reward, and is not an official leaderboard submission. Local times are
process wall time on the 20-logical-CPU container and not directly comparable
to the paper's engine/hardware setup.

| Method | D2 (CP / Pot. / Rout. / Time) | D3-A (CP / Pot. / Rout. / Time) | D3-B (CP / Pot. / Rout. / Time) |
|--------|-------------------------------|----------------------------------|----------------------------------|
| Reference | n/a / n/a / n/a / n/a | 1.00 / 23.16 / 1.00 / n/a | 1.00 / 63.96 / 1.00 / n/a |
| Freerouting (rule-based) | 1.00 / 15.47 / 1.00 / 2.69 | 0.80 / 22.71 / 0.91 / 7.09 | 0.78 / 61.06 / 1.00 / 9.94 |
| OrthoRoute (rule-based) | 0.01 / 0.38 / 0.34 / 2.54 | 0.02 / -6.16 / 0.53 / 2.20 | 0.00 / -10.25 / 0.44 / 9.30 |
| KiCadRoutingTools (rule-based) | 1.00 / 15.52 / 1.00 / 0.82 | 0.74 / 20.00 / 0.94 / 0.65 | 0.20 / 40.94 / 0.86 / 3.27 |
| GPT-5.4 (LLM) | 0.96 / 16.05 / 1.00 / 94.04 | 0.65 / 19.42 / 0.91 / 231.15 | 0.00 / 34.72 / 0.62 / 865.83 |
| GPT-5.4-mini (LLM) | 0.58 / 12.45 / 0.86 / 33.93 | 0.28 / 14.22 / 0.72 / 56.85 | 0.00 / 30.84 / 0.61 / 422.06 |
| GPT-5.4-nano (LLM) | 0.55 / 12.23 / 0.85 / 63.39 | 0.30 / 14.16 / 0.73 / 100.76 | 0.00 / 30.66 / 0.59 / 510.25 |
| Qwen3.5-397B (LLM) | 0.33 / 9.77 / 0.74 / 47.58 | 0.34 / 14.88 / 0.75 / 81.82 | 0.00 / 25.99 / 0.51 / 222.29 |
| PPO (RL) | 1.00 / 16.24 / 1.00 / 0.43 | 0.86 / 21.46 / 0.95 / 1.83 | 0.45 / 50.20 / 0.85 / 10.77 |
| GRPO (RL) | 1.00 / 14.03 / 1.00 / 1.16 | 0.85 / 18.83 / 0.98 / 3.54 | 0.10 / 30.00 / 0.69 / 11.20 |
| PPO terminal (RL) | 0.92 / 15.61 / 0.98 / 1.37 | 0.82 / 21.02 / 0.95 / 2.58 | 0.38 / 44.33 / 0.81 / 12.60 |
| PPO w/o finish (RL) | 1.00 / 16.21 / 1.00 / 0.88 | 0.94 / 21.78 / 0.99 / 3.05 | 0.42 / 46.45 / 0.87 / 14.44 |
| **rurouting v0.1.1 (local)** | **1.00 / 17.25 / 1.00 / 1.09** | **1.00 / 23.73 / 1.00 / 0.52** | **1.00 / 66.05 / 1.00 / 2.72** |

In this local reproduction, the v0.1.1 release matches or beats the published
best Clean Pass and Potential gain in every split. Its D2 runtime is still
slower than the fastest published D2 baselines, and local times are not
directly comparable across implementations.

## Documentation

| Document | Content |
|----------|---------|
| [docs/router.md](docs/router.md) | pipeline, algorithm, CLI, performance and limitations |
| [docs/using-this-template.md](docs/using-this-template.md) | derive a new project: the rename checklist |
| [docs/checks.md](docs/checks.md) | the gates, docs-only path, layered hooks, CI |
| [docs/lint-policy.md](docs/lint-policy.md) | every lint and its level, waiver rules |
| [docs/release.md](docs/release.md) | tag review, then archives, checksums and GHCR image |
| [docs/structure.md](docs/structure.md) | what every file in this repo is for |
| [HANDOFF.md](HANDOFF.md) | agent handoff: current state, decisions, open threads |
| [CONTRIBUTING.md](CONTRIBUTING.md) | how to contribute |
| [SECURITY.md](SECURITY.md) | reporting vulnerabilities |
| [AGENTS.md](AGENTS.md) | rules for AI coding agents (and humans) |

Every page under `docs/` has a `*.zh.md` 简体中文 counterpart; the README pair
is mirrored too. Repository meta files (`AGENTS.md`, `HANDOFF.md`,
`CONTRIBUTING.md`, `SECURITY.md`, `CHANGELOG.md`) are English-only.

## Contributing

PRs are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md).

## Acknowledgements

[Freerouting](https://github.com/freerouting/freerouting) (GPLv3) is the
reference implementation for the DSN/SES pipeline, the board and rule model
and the routing stages. This repository contains an independent Rust
implementation; Freerouting source code and test fixtures are not vendored.

## License

Distributed under the MIT OR Apache-2.0 license. See [`LICENSE`](LICENSE) for details.

© 2026 NIyueeE (100502009+NIyueeE@users.noreply.github.com)
