# rurouting

> A deterministic Rust PCB autorouter for Specctra DSN designs.

[![CI](https://github.com/NIyueeE/rurouting/actions/workflows/ci.yml/badge.svg)](https://github.com/NIyueeE/rurouting/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/NIyueeE/rurouting)](https://github.com/NIyueeE/rurouting/releases)
[![License](https://img.shields.io/badge/license-GPL--3.0--only-blue.svg)](LICENSE)

[English](README.md) | [简体中文](README.zh.md)

A headless autorouter for PCB designs that speak the Specctra DSN interface.
It reads a `.dsn` design, builds the board and rule model, routes nets with a
deterministic grid maze router, checks clearances and writes a `.ses` session.
The MCP server also exposes a DSN-routing agent workflow: read-only board
profiling with a router-aligned layout completion probability, routing review
decisions, deterministic run manifests, a separate synchronous layout-feedback
endpoint and hosted route jobs/artifacts. The agent product is DSN routing
only; it does not generate schematics, synthesize boards from text, run global
placement or perform internal placement search.

**PCBWorld-Bench (local, current v0.4.0 codebase; the v0.2.5/v0.3.0 baseline
tables are kept in the benchmark notes):** D2 128/128, D3-A
99/99, D3-B 10/10 and D3-C 10/10 Clean Pass with zero error-level KiCad DRC
records on all 247 boards, exceeding the local reference layouts (9/10 on
D3-C) and the self-reported TraceMaker 90% result, and above fluxpcb 80%, the
paper-era PCBRouteAgent 4/10 and Freerouting 3/10. The last D3-C gap, `0496`,
routes 83/83 of its connections with no non-connectivity DRC error after the
dense-bus lane planner packs its four facing-row back links as a nested fan;
the fan keeps the corridor beside the package free, so the protected recovery
closes `/P3`, `/Net-(C1-Pad1)` and the displaced `/Net-(P4-Pad1)`. The
trapped-pad D3-A board is routed by the automatic pad-escape
neckdown fallback without enabling via-in-pad. See
[Benchmarks and performance](docs/benchmarks.md) for the four-split results,
D3-C per-board breakdown, consolidated protocol-aware comparison and caveats.
Placement-search validation on the derived D2*/D3-A*/D3-B*/D3-C* sets with
key components fixed is recorded there as well (D2* 128/128, D3-A* 99/99,
D3-B* 10/10, D3-C* 10/10; fixed parts never moved).

## Features

- Single headless Rust binary. The CLI and MCP server share the same engine;
  no JVM or Python runtime is needed.
- Reads Specctra DSN and KiCad/EasyEDA exports with net classes, vias,
  keepouts, planes, locked placements, supplemental KiCad 9 rules and an
  optional fixed-copper net map for net-less EasyEDA keepouts/wiring.
- Deterministic grid maze router with iterative rip-up, automatic fine-grid
  refinement (two levels by default), a default 45-degree angle rule, via
  DFM checks (via-in-pad, pad touching and hole spacing), an automatic
  pad-escape neckdown retry for trapped pads, an optional optimizer and
  optional octilinear cleanup.
- Writes Specctra SES and JSON DRC reports, and serves `route`, `drc`,
  `inspect`, `layout_profile`, `review` and the job tools (`job_submit`,
  `job_status`, `job_stop`, `job_cancel`, `job_artifacts`, `job_artifact`)
  through MCP over stdio or HTTP, with bounded job configuration, shared
  server resource limits, partial-result time budgets, graceful stop with
  saved outputs, atomic live-best checkpoints and cooperative
  progress/cancellation (async route `/jobs` over HTTP); `drc` returns input
  diagnostics, fixed-copper counts and effective DRC scope, and separates
  fixed-input via DFM findings from blocking new-copper violations.
- Independent SES verification on by default: routed runs re-read the
  serialized SES (`--verify_ses auto`), reload the original design, reconstruct
  the placement and fixed versus routed copper, rerun exact DRC and compare it
  with the in-memory route. A bare `-do` route verifies silently and gates only
  on verification failure; `-drc`/`--ses_report` report and gate on clean DRC;
  `--verify_ses false` disables it and `--ses` verifies an existing session
  without routing. MCP `route` verifies by default (accepts `verify_ses` and
  `ses_verification_output`), and `drc` accepts `ses`/`ses_text`; reports use
  `rurouting-ses-verification/1`, and verification never changes routing or
  emitted SES bytes.
- DSN-routing agent workflow: read-only `rurouting-profile/1` BoardProfile
  (`inspect.layout`, `layout_profile`) with `rurouting-layout-score/1`
  completion-probability triage (`layout_score`), review decisions with
  recommended route options/budget/next actions, a shared `rurouting-agent/1`
  envelope and deterministic `rurouting-manifest/1` with input/options/content
  digests, explicit output paths, a separate synchronous authenticated
  `POST /layout-feedback` endpoint, and route-only hosted jobs with
  `route.ses`/`route.drc.json`/`manifest.json` artifacts, exposed over MCP
  through the job lifecycle and artifact tools, plus a read-only
  `rurouting profile` CLI summary of the BoardProfile and score. The agent
  product does not offer schematic generation, text-to-PCB, internal placement
  search or layout editing; see [Agent routing](docs/agent.md).
- GPU obstacle-map rasterization is available through the `gpu` Cargo feature
  and uses an auto map policy by default: early map builds stay on the CPU and
  the GPU is attempted only for later rebuilds in the size window, with
  automatic CPU fallback when no supported adapter is available. GPU hybrid
  search is also on by default through `--router.gpu.search_policy=auto`: it
  computes exact A* cost-to-go fields only on boards with at least 2,500,000
  grid layer-cells or 40 connections, skipping small boards before engine
  initialization. `always`/`off` override the policy, and the legacy
  `--router.gpu.search_enabled` switch keeps its explicit-true/false meaning.
  The default `prune` mode keeps the CPU path, `path` extraction is
  experimental, and CPU is the fallback.
  (`--router.gpu.search_enabled`) can also compute exact A* cost-to-go fields
  for long searches after a CPU prefix; the default `prune` mode keeps the CPU
  path, `path` extraction is experimental, and CPU is the fallback. It is off
  by default.
- Deterministic sequential portfolio racing is on by default in auto mode
  (`--router.portfolio.enabled`, default true; `--router.portfolio.auto`
  default true): the baseline always runs first and the G-Cell candidate runs
  only on structurally hard boards, so routing output stays baseline-equivalent
  when G-Cell does not strictly win. Always mode (`portfolio_auto=false`)
  races every selected variant; see [Router architecture](docs/router.md) and
  [Benchmarks and performance](docs/benchmarks.md).
- Other opt-in engine stages, all off by default: coarse G-Cell corridor
  guidance (`--router.gcell.enabled`), copper-cell mid-trace attach for
  multi-pin nets (`--router.attach.copper`), approximate PathFinder-style
  present-congestion cost for soft/rip-up searches
  (`--router.autorouter.present_congestion`, experimental and not recommended
  on dense-bus boards).
- Route policy is configurable through the CLI, MCP and `rurouting-job/1`:
  round/pass guards, cost model, optimizer, adaptive grid/refinement, fanout
  and teardrop geometry, angle restriction, via DFM and drill mapping,
  octilinear cleanup, GPU policy/adapter/backend/limits, and server
  job-retention limits, with structured diagnostics.
- Geometry-based BGA escape/fanout (`--router.bga_escape`, opt-in, default `off`)
  detects BGA-like single-layer SMD pad arrays from pad geometry alone and
  escapes them outer-ring-first with radial-outward stub+vias. Explicit
  `rurouting-diff-pairs/1` metadata (`--diff_pairs` or MCP
  `diff_pairs`/`diff_pairs_file`; pair membership is never inferred from net
  names) enables pair trace width, leader-first ordering, a soft follower
  coupling guide and a shorter-net meander equalization pass, with per-pair
  skew, exact gap and coupling reporting in `routing.diff_pairs`.
- Optional router-guided placement micro-adjustment refines the existing
  placement with bounded small moves (translations by default, rotations
  opt-in). It is an engine R&D option, not part of the agent workflow. Locked
  and user-fixed components never move, large parts are protected by default,
  the original result is kept unless a full route improves, and the search
  writes a trial report plus adjusted DSN/PCB copies; it is disabled by
  default and available through both the CLI and MCP.

## Quick start

```bash
git clone https://github.com/NIyueeE/rurouting.git
cd rurouting
cargo build --release
./target/release/rurouting -de tests/fixtures/two_pin.dsn \
  -do /tmp/two_pin.ses -drc /tmp/two_pin.drc.json
```

Prebuilt archives are on the
[Releases](https://github.com/NIyueeE/rurouting/releases) page. The full CLI,
input format and MCP reference is in [Usage](docs/usage.md); the agent
workflow is in [Agent routing](docs/agent.md).

## Documentation

### Use

- [Usage](docs/usage.md): installation, input formats, CLI reference, MCP
  server and current scope.
- [Agent routing](docs/agent.md): DSN-routing agent workflow, BoardProfile and
  `layout_score`, layout feedback, review decisions, shared
  `rurouting-agent/1` contract, local/hosted parity, route jobs/artifacts,
  MCP job lifecycle tools and example skill.

### Evaluate

- [Benchmarks and performance](docs/benchmarks.md): PCBWorld-Bench results,
  the published peer comparison, local fixture data, scoring method and
  dataset preparation.
- [PCBWorld-Bench harness](bench/pcbworld/README.md): runnable benchmark
  commands and output layout.

### Design

- [Router architecture](docs/router.md): pipeline, routing algorithm, GPU
  obstacle rasterization, DRC, SES output, prior art and limitations.
- [Performance notes](docs/performance-notes.md): why the local benchmark
  completes; the interaction of input compatibility, grid resolution,
  negotiation and the scoring formula.

### Develop

- [Checks](docs/checks.md): hooks, CI, test coverage and the docs-only path.
- [Lint policy](docs/lint-policy.md): lint levels and waiver rules.
- [Release](docs/release.md): tag review, archives, SBOM and the GHCR image.
- [Project structure](docs/structure.md): what each file in the repository is
  for.
- [Using this template](docs/using-this-template.md): the rename checklist for
  a derived project.

### Project records

- [HANDOFF.md](HANDOFF.md): current state, decisions and deferred threads for
  the next session.
- [CHANGELOG.md](CHANGELOG.md): user-visible changes by release.
- [CONTRIBUTING.md](CONTRIBUTING.md): contribution process.
- [SECURITY.md](SECURITY.md): vulnerability reporting.
- [AGENTS.md](AGENTS.md): repository rules for agents and human contributors.

Every page under `docs/` has a `*.zh.md` 简体中文 counterpart, and the README
pair is mirrored. Repository meta files (`AGENTS.md`, `HANDOFF.md`,
`CONTRIBUTING.md`, `SECURITY.md`, `CHANGELOG.md`) are English-only.

## Contributing

PRs are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md).

## Acknowledgements

[Freerouting](https://github.com/freerouting/freerouting) (GPLv3) is the
reference implementation for the DSN/SES pipeline, the board and rule model
and the routing stages. This repository contains an independent Rust
implementation; Freerouting source code and test fixtures are not vendored.
The design also references ideas from
[KiCadRoutingTools](https://github.com/drandyhaas/KiCadRoutingTools) and
[OrthoRoute](https://github.com/bbenchoff/OrthoRoute); no code from either
project is vendored.

## License

rurouting is licensed under GPL-3.0-only. See [LICENSE](LICENSE) for the full
text. Published releases up to and including v0.1.1 remain available under
MIT OR Apache-2.0.

© 2026 NIyueeE (100502009+NIyueeE@users.noreply.github.com)
