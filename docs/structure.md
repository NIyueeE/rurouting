# Project structure

> English | [简体中文](structure.zh.md)

The repository started from the
[rust-agents-template](https://github.com/NIyueeE/rust-agents-template)
scaffold and kept its lint policy and release pipeline.

| Path | Purpose |
|------|---------|
| `src/main.rs` | binary entry point |
| `src/lib.rs` | library entry and module wiring |
| `src/cli.rs` | headless CLI parsing, the read-only `profile` summary and the DSN → route → SES/DRC pipeline |
| `src/sexpr.rs` | S-expression tokenizer and parser, including `string_quote` and UTF-8 quoted strings with Latin-1 fallback for invalid bytes |
| `src/dsn.rs` | Specctra DSN reader: structure, placement (including locks), library, network, wiring |
| `src/model.rs` | board, net, net-class, pad, via and keepout model |
| `src/connectivity.rs` | union-find over existing pads, traces, vias and planes |
| `src/engine.rs` | shared route/DRC pipeline and route configuration |
| `src/intent.rs` | `routing-intent.json` sidecar parser and roles: pour-deferred nets and fixed no-connect physical obstacles, with built-in `__ROUTING_NO_NET_OBSTACLES__` handling |
| `src/bga.rs` | geometry-only BGA-like pad-array detection: regular row/column lattice, pitch and occupancy checks, ring indices and the `auto`/`on`/`off` escape mode, without name-based inference |
| `src/diff_pair.rs` | explicit `rurouting-diff-pairs/1` metadata parser/validation, board resolution, exact gap and coupling metrics, and the clearance-checked shorter-net meander equalization pass |
| `src/profile.rs` | read-only deterministic `rurouting-profile/1` BoardProfile: hard gate, router-model connectivity, pin-escape preflight (including an optional pad-escape preview), airwire, density/escape, approximate crossings, risk issues and a router-aligned static completion probability (`layout_score`) |
| `src/agent.rs` | shared `rurouting-agent/1` envelope, input/options digests, run manifest and artifact records, review decision and route-plan builder |
| `src/checkpoint.rs` | live-best snapshot checkpoints: atomic SES/DRC writes, JSON sidecar and interval throttling |
| `src/dfm.rs` | shared via DFM policy: resolved drill data, same-net SMD pad rules and hole spacing |
| `src/kicad.rs` | `KiCad` JSON board reader and `.kicad_dru`/`.kicad_pro`/`.kicad_pcb` supplements |
| `src/specctra_rules.rs` | Specctra `.rules` file support |
| `src/geom.rs` | integer point/segment/polygon geometry and shape distances |
| `src/grid.rs` | adaptive routing grid, corridor rasterization and per-class obstacle maps |
| `src/gpu.rs` | `wgpu` adapter selection, tile/job encoding, dispatch and CPU fallback for obstacle maps |
| `src/gpu.wgsl` | exact 64-bit WGSL compute kernels for GPU obstacle rasterization |
| `src/gpu_search.rs` | auto-gated (default) GPU hybrid search: exact reverse cost-to-go field, prune-mode CPU A* bound (default) and experimental path extraction, policy/auto gate, fallback reasons, process-wide engine cache and structured counters |
| `src/gpu_search.wgsl` | WGSL compute kernels for the GPU reverse search field |
| `src/gcell.rs` | opt-in coarse G-Cell global planner: adaptive coarse grid, conservative capacity from initial maps, terminal/plane mapping, deterministic PathFinder-style negotiation and soft per-connection corridor guides consumed by the detailed A* |
| `src/router.rs` | angle-restricted radix-heap A* router with reachability pruning, pin-escape preflight, configurable pad-escape neckdown, geometry-based BGA escape/fanout, differential-pair width/coupling guide/meander integration, cycle/stagnation stops, graceful stop, pass-level global-best snapshot callbacks, adaptive grid refinement, via transitions and DFM, rip-up/reroute, optimizer, optional octilinear style cleanup on serialized snapshots, opt-in GPU hybrid-search handoff and rayon worker pool |
| `src/portfolio.rs` | default-on deterministic portfolio racing with structural auto-gating: ordered variant registry, sequential probe-control races, baseline-evidence G-Cell skip/allow rules (wide bus, small/hard, pad, connection and pass gates), winner rule over routed/repair/cost/index, per-variant GPU-policy aggregation, champion-only progress and checkpoint snapshots, and structured per-variant stats |
| `src/placement.rs` | opt-in router-guided placement micro-adjustment: fixed/movable resolution, bounded candidate moves, legality checks, probe/full route evaluation, no-regression fallback, trial report with baseline profile and per-trial static deltas, and DSN/KiCad placement patching |
| `src/drc.rs` | clearance and configured via-DFM checking with JSON report, pad `component`/`pin` references, net-class attribution, and new-copper/fixed-input plus same-footprint/placement-fixable classification |
| `src/ses.rs` | Specctra SES writer and reader: placement locks, resolution scopes, `library_out` padstacks, quoted names, protect markers and physical unit scaling |
| `src/verify.rs` | independent SES verification: reloads the design, reconstructs placement and fixed/routed copper, runs exact DRC, compares with the in-memory route and emits `rurouting-ses-verification/1` reports |
| `src/mcp.rs` | MCP 2025-06-18 server: stdio and stateless Streamable HTTP, JSON Schema tool contracts, `route`/`drc`/`inspect`/`layout_profile`/`review` plus `job_submit`/`job_status`/`job_stop`/`job_cancel`/`job_artifacts`/`job_artifact` wrappers for the route-only `/jobs` lifecycle and artifacts, separate synchronous `/layout-feedback` endpoint, `/jobs` admission/progress/cancellation/graceful stop, checkpoints and route artifact endpoints |
| `src/mcp_config.rs` | MCP server start-up configuration: strict `rurouting-server/1` parsing, CLI overrides, validation, limits and the optional hosted `artifact_dir` |
| `tests/cli.rs` | end-to-end CLI tests, including routing, the read-only `profile` summary, placement reports, GPU-option fallback, MCP stdio and HTTP |
| `tests/fixtures/` | self-authored DSN fixtures used by the CLI tests, including `bga_escape.dsn` and `diff_pair.dsn`/`diff_pair.json` for the BGA escape and explicit diff-pair metadata tests |
| `bench/pcbworld/` | PCBWorld-Bench route/score harness with optional placement-search metrics, paper-reward potential, D* fixed-component dataset preparation and the PCBench outline-duplicate repair helper |
| `Cargo.toml` | manifest: strict `[lints]`, tuned release profile, runtime dependencies (`radix-heap`, `rayon`, `serde_json`) and default `gpu`-feature dependencies (`wgpu`, `pollster`), package metadata |
| `Cargo.lock` | committed (binary template convention) |
| `rust-toolchain.toml` | `channel = "stable"` + clippy/rustfmt components |
| `justfile` | `just setup` (hooks + tools) / `fmt` / `test` / `check` (local hooks) / `verify` (CI/release deterministic gates) / `build-release` / `image` (static musl + GHCR smoke test) / `deps` / `freshness` / `docs-gate-selfcheck` / `tag-check` / `tag` |
| `deny.toml` | cargo-deny policy: licenses / bans / advisories / sources |
| `githooks/pre-commit` | fast gates: fmt, secrets, machete, docs, clippy; a docs-only change takes the two-gate path |
| `githooks/pre-push` | heavy gates: audit, deny, test; a docs-only push takes the docs gate; a `v*` tag push runs the release review first |
| `githooks/pre-tag` | light release review: tag↔version, `Cargo.lock`, changelog shape, clean tree / absent tag, advisory checklist |
| `githooks/docs-only` | change-set classifier: all docs paths → the two-gate path; CI calls the same script |
| `githooks/check-docs` | docs ↔ code alignment gate: commands in both directions, lints, recipes, mirrors, CI/release wiring |
| `githooks/check-secrets` | secret scan on staged changes, or on a commit range in CI |
| `.github/actions/rust-setup/action.yml` | composite setup: Rust toolchain, cache, cargo tools, optional `just` |
| `.github/actions/rust-gates/action.yml` | composite gates: `just verify` / `build-release` / `deps` / `image` |
| `.github/targets.json` | release and test-build target matrix: Linux x86_64/arm64, macOS arm64/x86_64, Windows x86_64 |
| `.github/workflows/ci.yml` | CI: classify; diff secret scan; shared Rust gates; macOS/Windows tests; actionlint/shellcheck/check-docs self-test; always-present `full check chain` gate |
| `.github/workflows/release.yml` | tag push (`v*`) → preflight → draft release + five archives/checksums + SBOM + attestations + GHCR image → protected publish |
| `.github/workflows/test-build.yml` | manual per-commit test builds from the shared target config |
| `.github/workflows/security.yml` | weekly/manual `cargo audit` + `cargo deny`; advisory `cargo outdated` |
| `.github/dependabot.yml` | weekly grouped actions + cargo dependency updates |
| `AGENTS.md` | rules for AI coding agents (and humans) |
| `CONTRIBUTING.md` | how to contribute |
| `SECURITY.md` | vulnerability reporting policy |
| `LICENSE` | GPL-3.0-only |
| `Containerfile` | scratch image; the `BIN` build arg comes from `just image`; includes `LICENSE` |
| `.dockerignore` | image build context: the binary, `LICENSE` and `Containerfile` |
| `tests/check-docs.sh` | self-test: a broken docs mirror must fail |
| `.editorconfig` | cross-editor formatting basics |
| `.agents/skills/` | project-level skill root: each `<name>/SKILL.md` (or `<name>.md`) is discovered for sessions in this repo; `dsn-routing-agent/SKILL.md` demonstrates the agent workflow |
| `docs/` | documentation for use, benchmarks, design and development |

See also: [Usage](usage.md) · [Agent workflow](agent.md) · [Benchmarks](benchmarks.md) ·
[Performance notes](performance-notes.md) · [Router](router.md) ·
[Checks](checks.md) · [Lint policy](lint-policy.md) · [Release](release.md) ·
[Using this template](using-this-template.md)
