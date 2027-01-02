# HANDOFF.md: working state for agents

Agent-facing handoff notes. AGENTS.md owns the **rules**; this file owns the
**state**: where the project stands, what the next session needs to know, and
what is still open.

## Quick orientation

- What this repo is: `rurouting`, a headless Specctra DSN and KiCad JSON
  autorouter with a CLI and an MCP server.
- Read order: `AGENTS.md` (rules) -> this file (state) -> `README.md` for the
  landing page -> the specific page under `docs/`.
- Durable behaviour lives in the docs, not here. Use
  [usage](docs/usage.md), [agent routing](docs/agent.md),
  [benchmarks](docs/benchmarks.md),
  [performance notes](docs/performance-notes.md),
  [router architecture](docs/router.md), [checks](docs/checks.md),
  [release](docs/release.md) and [structure](docs/structure.md) as the
  reference.
- Local loop: `just setup` once, then `just check` before a commit or push.
  `just verify`, `just build-release` and `just deps` are the CI and release
  gates.
- Current release: `v0.4.0`; it includes the dense-bus layer planning,
  structured lane repair and nested facing-row fan (`0496` 83/83, D3-C and
  D3-C* 10/10), the M0 agent workflow (#63, docs #64) and the MCP job tools
  (#66). Releases are tag-driven.
- Remote: `https://github.com/NIyueeE/rurouting`; pushes to `main` run CI;
  releases are tag-driven.

## Current state (2027-01-02)

The bullets below are chronological. The first bullet records the current
unreleased state after v0.4.0;

- Phase 3 integration and default validation (2027-01-02, PR #85, integration
  tree `6cfd8d9` validated with release binary `rurouting-phase3-6cfd8d9`,
  sha256 `b2f8a6ac...`; later `5900dae` changed only an MCP description
  sentence, a usage example and a DSN test). The consolidated PR merges the
  default promotions and roadmap-tail branches on top of #79/#80/#82: GPU
  hybrid search auto default (`--router.gpu.search_policy=auto`, prune, 400k
  nodes, gate `states>=2.5M || connections>=40`), portfolio racing auto
  default (`portfolio_enabled=true`, `portfolio_auto=true`, shared
  `gcell_auto_gate` with the hard-small-board lift), SES verification auto
  default (#79), repair oscillation detection on with order-repeat window guard
  and alternate variants opt-in (`window_repair_alternates=false`), G-Cell
  gates and present-congestion gating (both opt-in/off; present
  `history_step=0`), copper-cell attach opt-in `off`, BGA escape opt-in
  `off`, explicit `rurouting-diff-pairs/1` diff pairs (auto only with
  metadata), and the quoted-string UTF-8 fix (`fix/ses-quoted-utf8`
  `e0a65a3`). Superseded PRs #81/#83/#84 are closed; their commits are
  preserved in #85. **Validation (full base 247 including `0496`, full D* 247, all
  default options):** every split Clean Pass, 0 unconnected, 0 DRC;
  `compare_phase3.py` verdict COMPLETE — no regressions or unexpected changes.
  Base geometry changes exactly on the portfolio-auto winners: D3-A
  `0048`/`0050`/`0051`/`0083`, D3-B `0003`/`0005`/`0010`, D3-C
  `0400`/`0423`/`0473`; D2 and `0496` rows/SES identical; four D3-A
  boards (`0003`/`0061`/`0074`/`0094`) change only the quoted logo
  image-name SES line (UTF-8 fix; default `-do` now exits 0, verified with 0
  mismatches). Base means: D2 342.158 mm unchanged; D3-A 121.011 -> 119.746;
  D3-B 425.832 -> 422.108; D3-C non-0496 1205.123 -> 1188.007; `0496`
  631.113378/90/526 unchanged (83/83). A* nodes: base non-0496 1005.25M ->
  597.66M (-40.5%), with `0496` 1906.70M -> 1184.63M (-37.9%); D* D2*
  558.38M -> 287.05M, D3-A* 187.29M -> 113.47M, D3-B* 80.90M -> 56.03M,
  D3-C* 1505.56M -> 709.97M (total 2332.13M -> 1166.53M, -50.0%). D* changes:
  D3-A* `0048`/`0050`/`0083` (`0051` expected-but-unchanged raw-identical;
  base D3-A `0051` changed — placement/routing interaction), D3-B*
  `0003`/`0005`/`0010` (`0005` placement fallback False->True, moved 2->0,
  split fallbacks 2->3), D3-C* `0400`/`0423` (all other rows including
  `0473`/`0496` match the combined baseline geometry; `0496` placement was
  rerun: 0 moved, fallback true, 1910 s; its SES differs from the combined row
  only in the `host_version` metadata line). Reports:
  `reference/scratch/runs/finalp3_report.md`, `finalp3_comparison.txt`,
  `reference/scratch/finalp3/D_STAR_P3_REPORT.md`,
  `reference/scratch/finalp3_audit/summary.md`,
  `reference/scratch/reviewer/phase3_review.md`,
  `reference/scratch/bga_diffpair/POSTMERGE_VALIDATION.md`. Residual limits:
  diff-pair ADC coupling 0% under merged defaults (skew target still met via
  meander; soft follower guide, no coupled dual-net negotiation — the pre-merge
  22.8% was a different default context); BGA/copper opt-in; G-Cell/present
  opt-in; one non-reproducible `0473` exit-139-after-output flake; two
  OOM-killed rows (`0626`, `0599`) reran clean; wall times load-confounded.

- BGA escape/fanout and explicit diff-pair support (2027-01-02, feature
  `feat/bga-diffpair`, opt-in BGA, auto diff pairs only with explicit
  metadata). `src/bga.rs` detects BGA-like single-layer SMD pad arrays purely
  from geometry (regular lattice, interior pads, >=16 pads, uniform pitch;
  never names); `create_bga_escape` escapes detected arrays outer-ring-first
  with radial-outward stub+vias checked through `via_passable`/`line_clear`
  and the exact maps. `--router.bga_escape <auto|on|off>` defaults to `off`
  (opt-in) because fixture evidence is mixed: on bounded runs
  (`max_passes 6`, `negotiation_rounds 2`, no refinement, CPU) the
  false-positive garland keeps 38/38 with `off` (32.7M nodes, 8.5 s, 502.24 mm,
  27 vias) but regresses to 37/38 with `auto` (133.3M nodes, 36.6 s, 539.93 mm,
  59 vias; generic `fanout` on is 32/38), the partial-escape garland keeps
  5/24 with `off` (325.6M nodes, 79.12 mm, 2 vias) and drops to 3/24 with
  `auto` (388.9M nodes, 52.34 mm, 4 vias; generic `fanout` on is identical to
  off), and PocketBone-BGA400 is unchanged at 193/195 (228.8M nodes,
  1463.83 mm, 205 vias; `auto` detects one 91-pad array and places 0 legal
  vias). Feature `off` reproduces the baseline byte-for-byte on all three.
  On HARD with a 120 s MCP time budget (partial snapshots, load-dependent)
  baseline fanout off routes 287/356 (300.7M nodes, 130.9 s, 7234.38 mm, 416
  vias, 0 DRC) and generic fanout on regresses to 278/356 (336.8M nodes,
  121.8 s, 7042.50 mm, 675 vias); `bga_escape auto` routes 293/356 (342.6M
  nodes, 126.6 s, 7829.66 mm, 747 vias; 1 array U1, 381 candidates, 214 vias
  placed, 167 skipped) and auto+fanout is the same 293/356 (339.8M nodes, 121.0
  s). So the stage helps HARD (+6 vs off, +15 vs generic fanout) but regresses
  the garland fixtures; it stays opt-in. Five real D3-A boards (exacad_sorted
  0001-0005) with the feature binary (bga off, no metadata) matched the
  baseline byte-for-byte in SES and DRC JSON (sha256), with
  `routing.bga_escape`/`routing.diff_pairs` null; a geometry scan of the 122
  base DSNs found no BGA-like pad image.
  `routing.bga_escape` (and CLI `bga_escape:`) reports mode, arrays,
  components, candidates, vias and skipped.
  Diff-pair metadata uses explicit `rurouting-diff-pairs/1` documents
  (`--diff_pairs <json|file>`, `--diff_pairs_file`, MCP `diff_pairs`/
  `diff_pairs_file`, job fields; never inferred from net names) with
  `pairs: [{name?, a, b, gap?, width?, target_skew?}]` in micrometres;
  `--router.diff_pair_routing` and `--router.diff_pair_meander`
  (`auto|on|off`, both default `auto` when metadata is present) apply pair
  trace width (<= class width, >= board default), leader-first ordering, a soft
  follower distance-band guide derived from the leader's copper, exact
  post-route gap/coupling reporting and a shorter-net 45-degree meander pass
  validated by `drc::shape_is_clear` and the board-edge rule. Validation
  rejects a gap above the pairwise class clearance and widths outside the
  class/default bounds. Synthetic fixture (`tests/fixtures/diff_pair.dsn` +
  `diff_pair.json`, gap 200, width 150, target skew 50): 3/3 clean, min gap
  300 um (ok), coupling 76.4%, skew 1002.4 -> 8.3 um, meander equalized (8
  bumps, +994.1 um); with meander off skew stays 1002.4 um (ok false); with
  routing off coupling is 0% and min gap 2400 um; routing-off+meander-off and
  no-metadata runs are identical (WL 30.164 mm). Priority-net-classes-adc-pair
  with explicit TXN/TXP metadata (gap 200, width 200, target skew 200): plane
  `window` cutouts are now skipped with a `plane_window_skipped` warning
  (38 scopes) and the board routes 47/47 clean in 4.08 s (408.73 mm / 52 vias
  without metadata) with pair lengths 48.56/48.76 mm, skew 2185.8 -> 197.6 um
  (target ok), min gap 295.0 um (ok), coupling 22.8%, meander equalized (8
  bumps, +1988.2 um, 152 rejected), total WL 459.89 mm / 56 vias; meander off
  leaves 47/47 clean. Under the merged Phase 3 defaults the same ADC metadata
  run still routes 47/47 clean and meets the skew target via meander (2394.5
  -> 74.9 um) but keeps the lanes apart (min gap 2349.5 um, coupling 0.0%;
  portfolio auto changes the winner route). Coupled dual-net negotiation is
  not implemented; skew, exact gap and coupling are reported honestly. Evidence:
  `reference/scratch/bga_diffpair/REPORT.md` and `runs_*`; tests: 13 targeted
  unit/MCP tests plus CLI tests for BGA escape, diff-pair metadata/validation
  and error paths. the dense-bus/fan entries are authoritative for
0.4.0, and earlier D3-C 9/10, 82/83, 77/83 and v0.2.5/v0.3.0 validation numbers
record the state at the time of those changes.

- M5 oscillation detection + alternate window repair (2027-01-02, branch
  `feat/repair-variants`, PR #81, unreleased after v0.4.0; merged main
  `75ab193` with SES verification default before the final push). Oscillation detection is
  default on: each negotiation round records its sorted failed-connection set,
  and non-improving rounds that repeat the same set or alternate between two
  sets for `oscillation_round_limit` matches (default 2) stop early with
  `routing.negotiation_stopped: "oscillation"`, structured `routing.oscillation`
  (`pattern`, `round`, `matches`, `failed_connections`,
  `rounds_without_improvement`) and a `negotiation_oscillated` diagnostic.
  Stagnation precedence and default `stagnation_round_limit=2` keep default
  results unchanged; `oscillation_detection` and `oscillation_round_limit` are
  echoed in requested/effective options. On spin configs
  (`stagnation_round_limit=0`, ten rounds) the SMD demo drops from 10 rounds/39
  passes/18.51M A* nodes to 3/11/5.12M and CONGFLOCK from 10/40/282k to 3/12/91k
  at the same routed/DRC; `oscillation_detection=false` restores all ten
  rounds. Default baseline window repair now ends a window round when its
  promoted order repeats (identical deterministic searches), leaving copper
  unchanged and cutting A* nodes on failure fixtures: SMD 7.23M -> 5.12M,
  CONGFLOCK 182k -> 91k, `bm06` 63.45M -> 49.45M, `Issue558` 157.07M ->
  153.56M; clean/no-repair fixtures are node-identical. The opt-in
  `--router.autorouter.window_repair_alternates` (default false) adds six
  deterministic alternate window configs (wide 4 mm/12, narrow 1 mm/6,
  foreign-first, reverse-length, corridor-rank, bounded exact order
  enumeration for windows of at most four connections) under a shared 20-trial
  budget divided fairly across configs with the same commit gate; trials on
  SMD/CONGFLOCK/`bm06`/`Issue558` recovered no extra connections while adding
  A* nodes, so it stays opt-in. New routing stats:
  `window_repair_recovered`, `window_repair_alternate_recovered`,
  `window_repair_variants` and `dense_bus_recovered` (CLI and MCP). Unit tests
  cover repeated/alternating tracker patterns, oscillation stop/disable,
  alternate recovery after baseline failure, inert alternates when baseline
  recovers, and order enumeration; MCP schema/output, CLI parsing and bilingual
  router/usage/benchmarks/performance docs are updated. A pre-merge D3-B split
  run was 10/10 Clean Pass and field-identical to `finalmain_d3b`; the full 247/D*
  validation completed clean in the Phase 3 integration validation at the top
  of this file. Evidence under
  `reference/scratch/repair_variants/`.

- Fixed quoted-string UTF-8 decoding (task-26, 2027-01-02, unreleased after
  v0.4.0; branch `fix/ses-quoted-utf8`). `src/sexpr.rs` `read_quoted`
  accumulated each byte via `char::from(byte)` (Latin-1) while `read_atom`
  decoded UTF-8 and `ses::write_name` wrote UTF-8. Four D3-A DSNs quote a
  non-ASCII logo image name (`logo-beehive:logo-beehive-7_2х6_7mm` /
  `...13_2х12_3mm`, raw bytes `D1 85` = U+0445), so in-memory placement images
  became Latin-1 mojibake, were written as UTF-8 into SES, and were
  double-decoded by the SES reader; default `verify_ses=auto` therefore made
  direct CLI `-de <dsn> -do <ses>` exit 1 with `placement_image_mismatch` /
  `placement_in_memory_mismatch` on `0003_kitspace_grove_adaptor`,
  `0061_kitspace_temp_breakout`, `0074_kitspace_12V5A_breakout` and
  `0094_kitspace_gas_sensor` (found by full-base validation of PR #79).
  `read_quoted` now accumulates raw bytes (escapes inserted as bytes), decodes
  UTF-8, and falls back to Latin-1 only for invalid byte sequences; quoted and
  unquoted names decode identically. Validation: release build
  `target-ses-quoted`, sha256 `d8edb218...`, on the four affected boards with
  harness design paths: old binary exit 1 with 4 `placement_image_mismatch`/
  `placement_in_memory_mismatch` findings, new binary exit 0 in quiet `-do`
  and in `-do -drc` (report `verified: true`, `drc.agreement: true`, 0
  mismatches, `drc_clean: true`, 0 DRC violations, effective `auto`/true),
  and standalone `--ses` also verifies with 0 mismatches. Routing fields and
  A* nodes are identical old vs new; the SES diff is exactly one component
  image line per board (the logo component, now the unquoted faithful DSN UTF-8
  name with raw `D1 85` bytes), and the normalized SES matches the recorded
  `finalmain_d3a` baseline byte-for-byte. A 19-board sample (4 D2, 9 D3-A
  including unquoted non-ASCII `0041`/`0048`, 3 D3-B, 3 D3-C including
  `0571`/`0626`) all exit 0 with routing fields and A* nodes equal to
  `finalmain_*`; non-affected SES are byte-identical and the affected four
  differ only in the component image line. Evidence:
  `reference/scratch/ses_quoted_validation/{results.json,run.log,sample/results.json,sample.log}`.
  Tests: 3 new sexpr unit tests (quoted UTF-8 + escapes, quoted vs unquoted
  decoding, Latin-1 fallback),
  `ses::reader_tests::round_trips_non_ascii_quoted_and_unquoted_names` and
  `verify::tests::quoted_non_ascii_image_name_round_trips_through_verify`;
  targeted release runs pass and full `just verify` is green on the final tree
  (fmt, docs gate, clippy, 332 lib + 27 CLI default tests, 303 lib + 27 CLI
  `--no-default-features`). The other non-ASCII base DSNs (five D3-A and D3-C
  `0571`/`0626`) carry UTF-8 only in unquoted `PN` atoms and are unchanged.

- SES verification is now on by default for routed runs (task-22, 2027-01-02,
  unreleased after v0.4.0; branch `feat/verify-ses-default`, PR #79).
  `verify_ses` is tri-state: `auto` (default), `always`/`true` and
  `never`/`false` (the boolean aliases keep their old meanings). Every routed
  run verifies the serialized SES against a fresh design reload. `auto` is
  quiet for a bare CLI `-do` route (no added stdout/stderr, SES bytes
  unchanged) and gates only on verification failure, so DRC findings such as
  the `0496` dense-via DFM findings keep pure-route output and exit 0;
  `-drc`/`--ses_report` report `ses_verification`, echo
  `effective_options.verify_ses` (mode string) and `verify_ses_ran`, and gate
  on verification plus clean DRC. `true`/`always` keeps forcing routing and
  the clean-DRC gate; `false`/`never` disables verification. `--ses_report`
  alone now routes and verifies under `auto`; `--ses` stays standalone and
  rejects explicit `always`/`never` (auto is accepted). MCP `route` always
  returns DRC, so it now verifies by default: `ses_verification` and `ses_*`
  reason codes are present, `success` requires verification, and
  requested/effective options echo the mode plus `verify_ses_ran`;
  `verify_ses: false`/`never` restores the prior result shape. MCP `drc` with
  `ses`/`ses_text` always verifies and reports `"always"`/`true`.
  Overhead: standalone verification CPU measured 0-13 ms (D2 1.7 ms, D3-A
  2.2 ms, D3-B 4.1 ms, D3-C `0473` 12.6 ms, `0496` fan SES 9.6 ms); route-time
  auto-vs-never CPU deltas (3 runs each) were within scheduler noise (-0.14 s to
  +12 ms, the +12 ms being 0.1% on `0473`), with wall clocks dominated by host
  load (`reference/scratch/verify_default_measure/final/results.json`).
  Validation: release build (target-verify-default, sha256
  `05cb9211...`) targeted default runs were identical to the recorded
  main/combined baselines in rows, SES bytes and A* nodes with 0 DRC and 0
  unconnected: D3-B full 10/10, D2 sample 32/32, D3-A sample 16/16, D3-C
  non-0496 9/9, full `0496` 1/1 (83/83, 631.113378 mm, 90 vias, 526 tracks,
  855.8 s under load, exit 0) and D* placement spots `00090`, `0083`,
  `0003`, `0473` (moves 2/1/2/2). Standalone verification of the produced
  `0496` SES: verified, 0 mismatches, 96 `hole_clearance` findings
  (`drc_clean` false), matching the recorded fan SES; the pure `-do` run
  still exited 0, while `--verify_ses true`/`-drc` keep the clean-DRC gate
  (covered by the `routing_intent` fixture: 3 fixed-input findings, auto
  `-do` exit 0 vs `-drc`/explicit-true exit 1). MCP stdio smoke: default
  route `auto`/`auto`/`verify_ses_ran=true`, `ses_verified`, verified true;
  `verify_ses:false` gives `never`/false, no `ses_verification`/
  `ses_verified`, identical session; `ses_verification_output` writes the
  report; `drc` with `ses_text` reports `always`/true and `ses_verified`;
  invalid mode rejected. Compare output:
  `reference/scratch/verify_default_measure/compare_targeted.txt`; overhead:
  `reference/scratch/verify_default_measure/final/results.json`.
  Tests: 327 lib + 27 CLI (default features) and 298 lib + 27 CLI
  (`--no-default-features`), clippy all-targets/all-features, fmt and the docs
  gate; pre-push audit/deny/tests and CI `rust gates`, `full check chain` and
  platform tests are green on PR #79. A local debug `just verify` attempt hit
  transient `Resource temporarily unavailable` in two unrelated hosted-MCP
  tests under load ~58; the pre-push rerun (327/327) and both suites above pass.
  Full evidence:
  `reference/scratch/verify_default_measure/` and
  `reference/scratch/runs/verifydef_*`.

- Present-congestion dense-bus gate and 247 re-evaluation (2027-01-02, branch
  `feat/present-widebus`, default off): present congestion/history is now
  automatically gated off on any board with a crossing dense-bus group
  (`present_congestion_dense_bus_gate`, any `bus_group` link; superset of the
  `WIDE_CROSSING_BUS_LINKS` attach gate; covers 0033/0048/0049/0496 in the
  247). Gated runs use flag-off maps/costs/feedback and report
  `present_congestion_gated: true` (`present_congestion: false`,
  `effective_options.present_congestion: false`); `0496` flag-on is now 83/83
  Clean Pass, 0 unconnected/DRC, 631.113378 mm / 90 vias / 526 tracks,
  901,444,922 A* nodes, byte-identical SES to main, and 0033/0048/0049 are
  likewise SES-identical. Overuse feedback default is now
  `present_congestion_history_step=0` (present-only), because history caused
  the only 247-visible geometry regression (`0626` 1870.562525/118/570 with
  history vs 1866.594253/118/571 off; present-only is identical to off) and
  dominated the pre-gate 0496 regression (history-only 79/83, present-only
  82/83). Full flag-on with history enabled: D2 128/128 field-identical (all
  128 logs had 0 overuse deposits); D3-C 10/10, only `0473` 1276.900736
  (+0.2 mm) and `0626` (+3.97 mm) differ, `0496` gated identical; D3-A
  completed 32-board subset all SES-identical; default present-only routing+
  SES checks on 49 selected boards (D2 16, D3-A 13 incl. 0083 and gated
  0033/0048/0049, D3-B all 10, D3-C 9 non-0496) are byte-identical except
  `0473`; `0496` harness flag-on gated identical. Failure fixtures with the
  default present-only configuration: SMD demo 4/6 identical copper/nodes;
  CONGFLOCK 5/10 identical copper and 12 passes like off; Issue558 94/94 with
  127.1M nodes (-19%) but WL 9.760M (+6.8%) and 78 vias (off 9.142M/73), 0
  DRC — no routed win. No board or fixture improves, so `present_congestion`
  stays default-off and experimental; `0473` +0.2 mm is the only
  default-config geometry change. Evidence dirs: `reference/scratch/runs/pfgate_*`,
  `t21_*`, `/tmp/pf_fix`, `reference/scratch/runs/t21_d3c_present_only`.

- Portfolio auto policy promoted to default (2027-01-02, branch `feat/portfolio-auto`, PR #83; unreleased after v0.4.0). `--router.portfolio.enabled` now defaults to true with the auto policy (`--router.portfolio.auto` default true): the baseline always runs first and G-Cell runs only on structurally hard boards selected from connections, pads, fine-grid area, passes and dense-bus crossing links (GPU-invariant; reported A* nodes are not used), skipping D2/easy/small, wide crossing dense-bus, high-pin-count (>=250 pads), over-worked medium and excessive-pass large boards. Small boards with >=15 baseline passes lift only the candidate's shared G-Cell small-board thresholds (`min_connections`/`min_grid_cells=0`; 0048/0050/0051 recovered; 11-pass 0024 skipped); the structural part calls shared `gcell_auto_gate` after PR #80. Evidence: always vs off complete on D2 (mean WL +1.1%, time +56%), D3-B (+90%) and D3-C (+310%) and partial on D3-A (80/99); auto D3-B 10/10 clean and +13% time, D3-C wins 0400/0423/0473 kept and 0448 baseline, D3-A hard subset 0048/0050/0051/0083 G-Cell wins with 0049 baseline, 28-board D2 auto sample all skipped with byte-identical SES. Full auto 246 (`0496` row reused; wide-bus + 38-pass gates keep baseline) and D* refresh completed clean in the Phase 3 integration validation at the top; D3-A 0048/0050/0051/0083 wins confirmed, D3-A* 0051 unchanged under placement. G-Cell remains opt-in; always mode remains available via `portfolio_auto=false`.
- GPU search auto policy/default (task-17, unreleased): `feat/gpu-search-auto`
  (base main `54dfda8`, merged main `75ab193`) promotes GPU hybrid search to default-on through
  `--router.gpu.search_policy <auto|always|off>` (MCP `gpu_search_policy`,
  default `auto`) with `gpu_search_enabled` as the master switch default true
  (`false` forces off; explicit `true` without a policy keeps legacy `always`;
  contradictory explicit pairs are rejected at the input boundary). `auto`
  enables the exact prune field only on boards with
  `grid.cells() * layers >= 2,500,000` or `connections >= 40`; `prune` remains
  default and `path` experimental; the per-search threshold stays
  `gpu_search_min_nodes=400000` (D2 12-board CPU sweep: off 43.13 -> 400k
  32.74 -> 1M 37.78 -> 2M 41.55 -> 4M 42.61). `auto` skips small boards before
  engine init, records `auto_skipped` as a skip reason (not a fallback;
  `fallbacks` unchanged), reports `gpu_feature_missing`/`gpu_disabled`/
  `gpu_policy_off` when unavailable, echoes requested/effective
  `gpu_search_policy` + effective `gpu_search_enabled`, adds `policy` to
  `routing.gpu_search` and the CLI `gpu search:` line, and keeps the CLI line
  quiet under `auto` with zero attempts (explicit `always` keeps it). The
  preflight `memory_estimate_bytes.gpu_search` now applies the auto gate.
  Full base 247 + `0496` paired prune-on@400k vs off on the current-main
  binary: 247/247 SES byte-identical, total A* nodes 1906.7M -> 1209.1M
  (-36.6%); the auto gate covers 156 eligible base boards (139 attempts;
  518 attempts/516 fields) + `0496` (491/450), 695.9M of 697.5M saved nodes
  (excludes D3-A 0035/0051/0077/0085/0086/0091: 1.66M, 0.24%); auto-default
  base nodes 606.9M vs 1005.3M off (-39.6%). Clean alternating 25-board
  sample: CPU 202.69 -> 171.54 s (-15.4%), wall 188.26 -> 155.09 s, SES 25/25.
  `0496` scored prune: Clean Pass, DRC 0, WL 631.113/90 vias identical, SES
  `ae8eb900...`, 757.86 s vs 747.9 s off (load 10-12; independent on-only run
  775 vs 1025 s). Present-congestion and coarse G-Cell searches still fall
  back under `auto` (auto+present and auto+G-Cell tests added). Evidence:
  `reference/scratch/gpu_auto/` (paired rows, sweep, analysis),
  `reference/scratch/gpu_search/review/AUTO_GATE_REPORT.md` and
  `auto_analysis/clean_pairs/`. Auto-default validation on this branch (release
  `rurouting-gpu-auto-2f4771d`, sha256 `b3671d2a...`): 247/247 SES identical
  to off and always-on; base 246 nodes 607.68M vs 1005.26M off (-39.55%), with
  `0496` 1210.22M vs 1906.70M off (-36.5%, +0.09% vs always); attempts 512
  base + 491 `0496`, `auto_skipped` from per-attempt gating on `0024`/`0004`
  (coarse/retry grids skipped, SES identical); `0496` auto row 602.54M /
  491-451-387-40 matches the scored prune run. Independent gpu-profiler
  validation agreed: full base 246/246 SES/nodes/attempts (nodes 607.68M,
  attempts 512, fields 510, fallbacks 2, auto_skipped 6), flag-off full base
  246/246 SES+nodes identical to default with no GPU line, present/G-Cell
  fallbacks under auto, D* spots `00090`/`0083`/`0473` reproduce always-on
  nodes; report `review/AUTO_GATE_REPORT.md` §8. Note PR #79's default SES
  verification exits 1 on D3-A `0003`/`0061`/`0074`/`0094` from a non-ASCII
  placement-image encoding round-trip (reproduced with flag-off and the
  verify-default binary; drc-verifier follow-up), not GPU.

- Opt-in copper-cell mid-trace attach (2027-01-02, branch
  `feat/copper-attach` (b784765) merged into `integration/phase3`, unreleased, default off): main-round A*
  for MST multi-pin connections may start on passable cells inside routed
  same-net trace/via copper of the connection's component, not only component
  pads. `RouteCopper` records `copper_dep` (owner route + join cell) and the
  anchor pin; rip-up expands to transitive copper dependents (refusing if the
  closure hits protected routes), repair windows expand to dependents, the
  optimizer skips routes with copper-attached children, `octilinear_style`
  cleanup skips parents, neckdown recovery disables copper attach, and any
  board with a dense-bus link keeps pad-only attach. A final output gate drops
  any branch whose owner copper no longer covers its join cell; debug builds
  assert the invariant at every route-set commit. New options
  `--router.attach.copper` / MCP `copper_attach` (requested/effective echo;
  effective false when `octilinear_style` is on). Unit tests cover trace/via
  copper rasterization, lowest-index owner, component anchors, T-junction
  shortening, rip-up cascade/protect refusal, optimizer parent skip,
  45/90-degree, determinism, plane-target exclusion, dense-bus/octilinear
  gates, validator/drop gate and flag-off identity. First evidence: D3-B
  opt-in 10/10 Clean Pass, 0 DRC/unconnected, mean WL 425.832 -> 424.959 mm
  (-0.20%), but vias 15.5 -> 16.1 and A* nodes +1.0%; fixtures SMD neutral,
  CONGFLOCK +4 passes/+40% nodes at same 5/10 and 9 DRC, Issue558 +1 pass/+3.1%
  nodes at same 94/94 and 0 DRC; flag-off candidate identical to main on all
  three fixtures, and on D3-B `0001`/`0002`/`0003`/`0005` its SES and DRC JSON
  were byte-identical to main. Full base-247 and D* validation still pending;
  keep default off.
  Evidence: `reference/scratch/runs/copper_d3b` and
  `reference/scratch/runs/copper_fixtures`.
- Phase 2 rule-based roadmap increment integrated (2027-01-02, feature merges
  through `580a8fd`, unreleased after v0.4.0; PRs #69-#77). Merged: multi-pin A* attach,
  auto GPU map policy, parallel optimizer and 100k reachability, opt-in
  PathFinder-style present congestion, independent SES round-trip DRC verifier,
  opt-in G-Cell corridor guidance (plus the shared optimizer single-cell
  guard), opt-in GPU hybrid search (prune default; path experimental) and
  opt-in portfolio racing (`baseline`/`gcell`). All new stages except the
  attach/optimizer/runtime fixes and the default-on SES verification and GPU search auto policy (first two
  bullets) default to off; default routing, SES and DRC are unchanged. Combined
  default validation: D2 128/128, D3-A 99/99, D3-B
  10/10, D3-C 10/10 and `0496` 83/83 are field/SES/node-identical to the
  post-attach combined baseline with 0 DRC/unconnected; D* 128/128, 99/99,
  10/10, 10/10 with 245/247 rows field-identical (board_00090 +0.075 mm;
  `0473` -8.52% WL and -6 vias; `0496` row reused after SES identity).
  Opt-in evidence: GPU prune preserves SES/DRC on every tested board including
  `0496` (83/83, 901.4M -> ~603M A* nodes, wall 748 -> 724-758 s under load);
  G-Cell is mixed (`0083` -19.4% WL, `0473` -10%, `0099` +29%, `0599` 6
  passes; D3-B 10/10) and stays opt-in/portfolio-only; present congestion is
  experimental and regresses `0496` (79/83), so it is not recommended on
  dense-bus boards; portfolio is clean on its 15-board validation slice and
  picks G-Cell on 7/15 but roughly doubles work; SES verification agrees with
  the in-memory DRC on the sample boards. Full evidence:
  `reference/scratch/runs/finalbase_validation_report.md`,
  `reference/scratch/runs/auditor_final_0496/`,
  `reference/scratch/gpu_search/review/` and
  `reference/scratch/pf_pathfinder_validation_report.md`.
- Opt-in GPU hybrid search (Stage 2, unreleased): `feat/gpu-search-hybrid` adds
  `--router.gpu.search_enabled` / `--router.gpu.search_min_nodes` (default off /
  400000) and `--router.gpu.search_mode` (`prune` default, `path` experimental;
  MCP equivalents and requested/effective echo). Prune computes an exact reverse
  cost-to-go field on the shared wgpu device and hands `C = min dist[source]` to
  the continuing CPU A*, which keeps its heap, octilinear heuristic, parent
  pointers and tie order and prunes `g + dist > C`, preserving CPU paths; path
  mode extracts the route in a fixed tie order. Every unsupported/device/limit/
  budget/validation case falls back to CPU A*. `routing.gpu_search` (`pruned`
  added) and `memory_estimate_bytes.gpu_search` (including the per-worker prune
  field) are additive; flag-off output is unchanged (byte-identical SES vs main).
  Evidence: captured hot searches (24/board, 359 total) path/cost identical 24/24
  on all four sets with projected search-wall savings 2.75x/2.14x/1.21x/3.27x at
  the 400000 trigger (`review/PRUNE_MODE_EVAL.md`). Path-mode paired runs
  documented `0599` (2x slower, WL/vias changed) and `0496` (78/83 vs 83/83,
  pitch 190 vs 140, internal router DRC 92 vs 96, both non-clean) regressions;
  path mode is experimental. Full-board prune flag-on runs reproduce flag-off
  SES and DRC JSON byte-for-byte on `0626`, `0473`, `0599`, `0083` and `0496`
  (`0496` 83/83, 38 passes, pitch 140; nodes 901.44M -> ~603M; wall 724-725 s
  vs 747.9 s off; 40-41 `budget`/`lane_guide` fallbacks with identical
  routing); independent D2/D3 samples are SES-identical. Merged main `2760474`
  (PathFinder + SES-DRC verifier), `b978e99` (G-Cell) and `ffab002`
  (PathFinder follow-up docs/footprint), wiring BOTH
  `present_congestion: self.present_congestion_active(map, soft)` and
  `coarse_guided: self.coarse.is_some()` in the hook with fallback/identity
  tests (`gpu_search_falls_back_when_present_congestion_is_active`,
  `gpu_search_keeps_present_congestion_routing`,
  `gpu_search_falls_back_when_coarse_guidance_is_active`). With G-Cell enabled
  most guided searches fall back while unguided ones still prune (`0473`: 102 of
  164 attempts fell back, 53 pruned); with present congestion enabled soft
  searches fall back while hard searches prune (`0546`: 6 of 669 fell back, 655
  pruned); SES was identical to the CPU run in both (`review/final_gpu`). The
  merged tree keeps
  prune default, path experimental, and the task-14 evidence above. Post-merge
  verification on `rurouting-gpu-search-merged-final` (sha `0cac2d07...`):
  flag-off SES matched `main` on `two_pin` and D2 `board_00000`; prune flag-on/off
  SES and DRC JSON stayed byte-identical on `0626`/`0473`/`0599`/`0083` (nodes
  22.57M/12.52M/25.83M/36.08M; 2 `budget` fallbacks on `0599`); present and
  coarse fallback tests pass. Default stayed off at task-14; superseded by
  the task-17 auto policy bullet above.
  Evidence directories: `reference/scratch/gpu_search/review/` (gpu-profiler)
  and `reference/scratch/gpu_search/measure/` (gpu-astar).

- Independent SES DRC verifier (unreleased, module 8): `src/ses.rs` now reads
  the SES it writes (quoted names, resolution scopes, `library_out` padstacks,
  protected/unprotected fixed wires and vias, locks and placement) and
  `src/verify.rs` reloads the original design, reconstructs placement-search
  moves from the SES placement, matches SES copper one-to-one against existing
  board copper (fixed/new split, protect drift), reruns
  `drc::check_board_with_options` with the route's resolved options and compares
  placement, routed copper, padstacks, violation multisets/counts,
  `items_checked` and `fixed_input_dfm_findings` with the in-memory route.
  User surface: CLI `--verify_ses true`, `--ses <file>`, `--ses_report
  <file>`; MCP `route.verify_ses`/`ses_verification_output` and
  `drc.ses`/`drc.ses_text`; report schema `rurouting-ses-verification/1`.
  Default routing, SES bytes, DRC JSON and MCP result shape are unchanged when
  off. The exact DRC engine is shared (independence is from routing state and
  the SES round-trip); standalone `--ses` has no in-memory comparison.
  Validation (debug binary at `bed20fd` with `--router.gpu.enabled=false` for
  the route runs): route-time verification agreed with the in-memory DRC with
  0 mismatches on D2 synthetic `00000` (7 wires/2 vias), D3-A `0001` (3/0),
  D3-B `0004` (38/38 routed, 56 wires/18 vias), D3-C `0473` (192/100) and
  D* D2 `00000` placement search (2 moved components, 7/2); D2 `00000` SES
  bytes were identical with the flag on/off and flag-off DRC JSON had no
  `ses_verification`/`verify_ses` fields (the reviewer independently confirmed
  `two_pin` SES and DRC JSON byte-identical to main `ecc8cc7`). Standalone
  verification of the recorded 0.4.0 `0473` SES passed clean; the recorded
  0.4.0 `0496` fan SES verified structurally (173 wires/90 vias, 0
  mismatches) with 96 `hole_clearance` findings under the default 250 um DFM
  (0 with hole clearances disabled), and the regression `0496` SES showed 95;
  these are dense-via DFM policy findings that KiCad's default DRC does not
  report, not round-trip drift. Tests: 10 verifier unit tests, 5 SES reader
  tests, 3 new CLI tests, 3 new MCP tests; default and
  `--no-default-features` test suites plus clippy are run before the PR.
  Default-policy follow-up (task-22): verification is now default-on for
  routed runs (`verify_ses=auto`); see the first current-state bullet and
  [Usage](docs/usage.md#independent-ses-verification).

- Opt-in PathFinder-style present-congestion negotiation (2027-01-02; PR #72
  merged `043de0a`; follow-up docs/validation PR #76 merged from `main`
  `b978e99`; default off): `--router.autorouter.present_congestion`
  keeps an optional per-layer/per-cell routed-copper load (`Vec<u16>`, the
  trace-side clearance footprint with the same one-pitch margin as `blocked`;
  allocated only when enabled) on
  `ObstacleMap`, charges `present_congestion_weight * min(load, 16)` (default
  weight 8) only on foreign-occupied cells in soft/rip-up searches, and keeps
  hard search legal-only without present cost. Failed-round overuse feedback
  deposits `present_congestion_history_step` (default 10 at the time; now 0,
  see the dense-bus gate entry above) once per foreign
  present corridor cell per round; memory estimate adds 2 bytes/layer-cell/
  class when enabled. GPU hybrid search (separate branch) must fall back to CPU
  while `soft && present_weight > 0 && !map.present.is_empty()`. Weight-8
  validation: hard D3-C slice flag-off/flag-on both 5/5 Clean Pass, 0
  unconnected/DRC; flag-off matches current main (0473 1276.700736 / 100 /
  419 includes the optimizer-parallel delta; `0496` off 83/83,
  631.113378 / 90 / 526, 739 s). Flag-on: 0473 1276.900736 / 100 / 419
  (harness 6.36 -> 8.99 s; back-to-back 6.37 vs 6.23 s), 0520/0546/0599
  identical, 0626 1870.562525 / 118 / 570 vs 1866.594253 / 118 / 571
  (back-to-back 11.83 vs 13.58 s); D2 sample 16/16, D3-A sample 13/13
  (including 0083), D3-B all 10/10 and hard D3-C 5/5 are all field-identical
  off vs on except the 0626 delta. **0496 dense-bus regression**: flag-on
  79/83, 4 unconnected + 4 DRC, 659.786795 / 93 / 432 with 415,508 overuse
  deposits vs 83/83 off; cause diagnostics: weight 0/history 10 reproduces
  79/83 (417,078 deposits), weight 8/history 0 gives 82/83 with 1
  unconnected/DRC and 613.686241 / 84 / 511, so overuse history dominates
  and present-only still loses one connection. No single default avoids the
  0496 regression; the option stayed opt-in/default-off at the time and is
  now superseded by the dense-bus gate and history-step 0 default in the
  entry above. Weight
  20 on 0473 caused 17 passes/3 rounds/337M nodes/164.9 s for 1237.891748 /
  84 vias; weight 20/history 0 still 19 passes/4 rounds/375M nodes/217 s,
  while weight 0/history 10 and weight 8/4 stayed 1 pass/~6 s; defaults are
  weight 8 and load cap 16. Validation dirs: `reference/scratch/runs/pf_*`.
- Multi-pin A* attach (unreleased, after v0.4.0): main-round connections of
  MST-decomposed multi-pin nets add the pad cells of every pin in the
  connection's current connected component to the A* source set, so branches
  attach to the nearest connected pad; each route records its actual source
  pin and component tracking uses that endpoint (rip-up/optimizer safe).
  Disabled for guided dense-bus links, in last-mile window/dense-bus repairs
  (pin-only), and on boards with a wide crossing dense bus (at least 8 crossing
  links: only `0033` and `0496` in the base 247; `0033` is attach-neutral,
  `0496` keeps the exact 0.4.0 routing/SES apart from `host_version` and the
  same 1,327,860,928 A* nodes, 83/83, 631.113 mm, 90 vias, 526 tracks). Base
  247: D2 128/128 (342.157 mm / 3.727 vias), D3-A 99/99 (121.011 / 2.687),
  D3-B 10/10 (425.832 / 15.5), D3-C 10/10 (1147.995 / 78.8); 0 unconnected/DRC
  regressions, 53 boards change copper, 194 field-identical. D* placement
  rerun (all 10/10 or 128/128 Clean Pass, 0 DRC/unconnected): D2* 128/128
  (search 341.571 mm / 3.648 vias, 126 moved boards, 2 fallbacks), D3-A*
  99/99 (120.219 / 2.556, 70 moved, 10 fallbacks), D3-B* 10/10 (423.831 /
  15.8, 7 moved, 2 fallbacks), D3-C* 10/10 (1137.689 / 78.3, 6 moved, 4
  fallbacks; `0496` row reused from 0.4.0 because the wide-bus gate keeps it
  identical, other nine rerun in parallel). Result dirs:
  `reference/scratch/runs/steiner_d2`, `steiner_d3a_full`, `steiner_d3b`,
  `lead_final_d3c_rest`, `final_0496`, `final_d2star_placement`,
  `final_d3astar_placement`, `final_d3bstar_placement`,
  `final_d3cstar_*`. Implementation: `feat/steiner-attach-final`
  (`6c52ad5` attach, `5441cc4` pin-only repair, `21eed5a` wide-crossing-bus
  gate). Base evidence: `reference/scratch/runs/`; see the benchmarks doc for
  the tables.

- Runtime, GPU and optimizer work (unreleased, after multi-pin attach):
  (1) Auto GPU map policy: GPU maps are byte-identical to CPU, but map
  rasterization is slower than CPU on small/medium boards (43-board paired
  sample 32.09 s GPU vs 26.87 s CPU; per-process wgpu init 0.18-0.26 s typical,
  up to 2.85 s under load). Default `auto` keeps the first 8 map builds of a
  route on CPU and attempts GPU only for later rebuilds with 1M-20M
  layer-cells; `--router.gpu.policy always|off` remains available. D2 128/128
  SES identical and mean wall 1.53 s vs 1.97 s with unconditional GPU (CPU ref
  1.374 s); D3-C nine 9.19 s vs 9.24 s CPU / 12.99 s unconditional; repair-heavy
  `0004` 21.02 -> 16.63 s and `0024` 14.69 -> 13.72 s. (2) Reverse-reachability
  budget 2048 -> 100000: unreachable target components within the budget are
  rejected before A*; routed copper is unchanged. Base A* nodes: `0496`
  1,327.86M -> 901.04M (-32%), D3-C nine -42%, D3-A -22%, D3-B -22%, D2 -2%;
  `0496` 83/83 clean, same 631.113 mm/90 vias/526 tracks, 946.99 s -> 936.61 s.
  (3) Parallel optimizer candidate search (cap 4 distinct-net candidates,
  sequential accept, deterministic conflict retry): 245/247 base boards
  byte-identical; `00090` +0.075 mm WL and `0473` -0.21% WL, both clean with
  same vias; optimizer stage 1.3-1.9x faster, total split wall 1.27x D2, 1.19x
  D3-A, 1.08x D3-B, 1.33x D3-C sample; `0496` identical. Evidence:
  `reference/scratch/gpu_assessment.md`, `gpu_map_policy.md`,
  `gpu_search_prototype.md`, `runs/optpar/REPORT.md`, `runs/reach100k_*`.

- Dense-bus last mile is closed: the branch routes `0496` at **83/83** with
  clean DRC (0 unconnected, 0 error-level DRC) after the nested facing-row fan
  for four back links; D3-C and the D3-C* placement rerun are both 10/10.
  The 247-board base-split regression has no Clean Pass, unconnected or DRC
  regression: D2 128/128, D3-A 99/99, D3-B 10/10 and D3-C 10/10; 246/247
  boards are field-identical to the previous dense-bus run and only `0496`
  changes (82/83 -> 83/83; 612.244 -> 631.113 mm, 78 -> 90 vias, 476 -> 526
  tracks; default harness 914 s). See the nested facing-row fan entry under
  Open and deferred threads for validation directories and details; the
  earlier P3 plateau entries are historical and superseded.

- Defect-fix batch after the `schema2pcb` routing investigation: class-local
  typed `smd_smd` clearance for same-class SMD-SMD pads (cross-class keeps
  class-to-class clearance); strict `<` for positive clearance (exact gap is
  legal); pad clearance halos no longer override the board-edge block in CPU
  or GPU obstacle maps; `review` classifies hard-gate failures from
  error-severity reasons only; `inspect`/`layout_profile`/`review` accept the
  DFM/drill mapping options and apply them to the BoardProfile gate; blocked
  `layout_score` summaries no longer list the budget as another blocker.
  Verified on the supplied `schema2pcb` DSN: fixed-input DRC drops from 1810
  to 1735 (75 false positives removed), `review` returns `fix_layout`, and
  `via_drills_um` clears `hard_gate_dfm_coverage`. `0045` now passes the hard
  gate at 97% (`likely`) because its only fixed-input finding was exact-boundary.
  A fresh 300 s release route on `schema2pcb` after the fixes finished
  `partial`: 158/1157 routed (999 unrouted), DRC 1735 with **0 new**
  violations (all 12 edge findings remain fixed-pad input findings; the two
  J1-p5 GND connections are now left unrouted rather than crossing the edge
  band). The first routing pass took 196 s of the 300 s budget; the grid/map
  build itself is a few seconds (a `max_steps=1` probe over all 738
  connections plus DRC finished in 5.8 s). Full 247-board D* profile/review
  regression against `ecb671a` passed with 0
  errors and 0 nondeterminism: only `0045` changed
  (`fix_layout` -> `route_with_tuning`, 97% `likely`); the other 246 boards
  kept identical decisions, scores, DRC counts and budgets. PCBWorld/KiCad
  DRC regression on the D* baseline splits also passed: D2* 128/128, D3-A*
  99/99, D3-B* 10/10 and D3-C* 9/10 kept their Clean Pass/DRC/unconnected
  counts. The only functional delta is D3-A* `0077_HaveSome_PCB_HaveSomePCB`
  (wirelength 49.058 -> 49.145 mm, 32 -> 33 tracks, same 19/19 routed,
  6 vias, 0 DRC); the long D3-C* SES files are identical apart from the host
  version string. See Open and deferred threads.

- The downstream-optimised `schema2pcb` DSN received afterwards (146 moved
  parts; `SKIP` for GND and `SKIP_2` for the 183 netless pads) has 1662
  fixed-input findings after the fixes (the 1738 reported by the pre-fix
  binary drops by the same 76 typed-clearance/exact-boundary false positives).
  With `ignore_net_classes=["SKIP","SKIP_2"]` it exposes 738 routable
  connections; scoped DRC is 308 (1354 further findings involve SKIP/SKIP_2
  and are reported as `ignored_class_violations`). Before the follow-up fixes
  it routed 129/738 in 300 s; without ignore it reports 1338 connections and
  179/1338, of which 50 are SKIP-class connections. Independent grid
  modelling had shown 581/609 unrouted connections with at least one endpoint
  whose pin cells had no reachable neighbour (U1 108/108, JK12 26/26,
  JK14 18/18, JK15 15/15). See Open and deferred threads.

- Follow-up fixes from that DSN: crowded fine-pitch pads (centre covered by a
  foreign pad's full-pitch halo) use half a grid pitch in the pad halo, other
  pads keep the full pitch, and CPU/GPU share `pad_trace_margins`; hard search
  only starts/ends on pin cells passable for the net, and a layer-changing via
  requires the destination-layer trace map to be passable at the via cell.
  `ignore_net_classes` is now accepted by `inspect` and `drc`; fixed-input
  findings involving ignored classes move to `ignored_class_violations`
  (counted in `drc_summary`), no longer block the hard gate/DRC, and emit a
  non-blocking `hard_gate_ignored_class_drc` warning, while new-copper
  findings against ignored copper stay blocking. Routing reports pass-start
  and accepted-connection progress; job status refreshes
  `progress.elapsed_ms` between events, and a time-budget stop before the
  fallback stages emits `fallback_skipped_time_budget`. Post-route review
  inherits `via_dfm_checked` from the route effective options and no longer
  says "empty routed copper" when copper was routed.
- Validation of the follow-up fixes: local `schema2pcb` 300 s route (SKIP/
  SKIP_2 ignored) routes 139/738 (was 129), scoped DRC 308 + ignored 1354 with
  **0 new** violations; the minimal fine-pitch repro routes 3/3 at
  auto/76.2/38.1/25.4/12.7 um and 2/3 at 152.4 um; 247-board D* review is
  unchanged (only `0045`); D* baseline KiCad regression keeps every Clean
  Pass/DRC/unconnected count (D2* 128/128, D3-A* 99/99, D3-B* 10/10, D3-C*
  9/10). D2* geometry is identical; D3-A* mean WL 121.914 -> 121.852 mm and
  vias 2.889 -> 2.899; D3-B* 435.123 -> 430.600 mm and vias 16.400 -> 16.500;
  D3-C* trades WL 1122.047 -> 1179.086 mm and vias 77.700 -> 83.200 for mean
  wall time 124.8 -> 84.4 s (`0473` 309 -> 5.7 s, `0599` 315.6 -> 23.2 s,
  `0496` 571 -> 762 s) with unchanged reward/potential. Tests: 197 + 17 and
  188 + 17 (`--no-default-features`); clippy and docs gate pass.

- Routing-intent follow-up for the downstream `schema2pcb` semantics:
  `routing-intent.json` (schema `easyeda-routing-intent/1`; the actual file
  declares `pourNets: [GND]` and `fixedObstacleNets:
  [__ROUTING_NO_NET_OBSTACLES__]`) can be joined with `+`, discovered as a
  sibling of the primary design, or passed inline as MCP `routing_intent`/job
  `routing_intent`. Declared nets and the always-on
  `__ROUTING_NO_NET_OBSTACLES__` sentinel create no connections and are
  excluded from `routing.unrouted`, failed connections and automatic routing
  targets, but their copper remains in the obstacle maps and real DRC.
  Intent-declared physical nets override `ignore_net_classes` DRC scoping:
  with `ignore_net_classes=["SKIP","SKIP_2"]` and the actual intent, the v3
  DSN reports **1641 real `violations` + 0 `ignored_class_violations`**
  (302 routable-net findings, 1327 GND/no-net pad-pad findings and 12 edge
  findings); without intent the same input reports 302 blocking + 1339
  ignored. `inspect`/`layout_profile`/`review` expose the roles in
  `layout.connectivity` (`pour_deferred_nets`, `fixed_obstacle_nets`,
  `do_not_route_nets`, `routing_intent`); `route`/`drc` echo the intent in
  requested/effective options. `review.route_plan.recommended_options` now
  preserves inline `routing_intent` and `via_drills_um`/
  `default_via_drill_um`/`via_dfm_fixed_copper`/via/hole DFM inputs.
  Validation on the v3 DSN with the actual intent, `via_drills_um` and
  `via_dfm_fixed_copper=warn`: 300 s release route is `partial/time_budget`,
  146/738 routed, 592 unrouted (GND and the sentinel absent), DRC 1641 with
  **0 new** copper findings, `via_dfm_checked=true`; `review` is `fix_layout`
  with the 1641 real fixed-input findings (intentional because the pour and
  fixed-obstacle copper stays in real DRC). Tests: 207 + 18 and 198 + 18
  (`--no-default-features`); clippy and docs gate pass. Docs updated in
  `usage`, `agent`, `router`, `structure` and `CHANGELOG`.

- Tool-side preflight and DRC diagnostics for the downstream `schema2pcb`
  workflow (the P0 batch of the follow-up plan; default routing policy
  unchanged): `inspect.layout`, `layout_profile.profile` and `route` results
  report `pin_escape` (grid geometry, reachable/unreachable counts,
  source/target/both, unreachable pins, per-class and top-component lists,
  examples), with a `pin_escape_unreachable` warning issue/reason code and
  route `routing.reachable_connections`/`unreachable_connections`. A profile
  summary is computed at the planned grid; a route summary is computed on the
  grid of the returned route. D3-A `0054` shows why the distinction matters:
  4/15 connections are pin-escape unreachable at the base 50 um grid, and
  refinement to 25 um routes all 15, so the guidance says only that more time
  at the current grid cannot start them and that refinement/neckdown may
  recover some. The `fallback_skipped_time_budget` diagnostic reports how many
  unrouted connections cannot start at the current grid and that the skipped
  fallback stages may recover some. DRC entries carry pad `component`/`pin`
  (and pair) references with `same_footprint`/`placement_fixable` flags;
  reports split `new_copper_violations`, `fixed_input_clearance_violations`,
  `same_footprint_violations` and `placement_fixable_violations`;
  `fixed_input_drc_intra_footprint` and the hard-gate message report the
  breakdown; review `drc_summary`/`route_summary` and route/DRC reason codes
  split fixed-input from new-copper DRC, and a fixed-input-only `drc_failed`
  route reports `new_copper_clean: true`/`route_result_fixed_input_drc`
  (post-route review issues no longer say "empty routed copper"). Final v3
  DSN 300 s release route is unchanged from the intent run: `partial/
  time_budget`, 146/738 routed, 592 unrouted, 583/738 pin-escape unreachable
  at the 152.4 um grid (155 reachable; U1 115, JK12 33, JK14 18, JK15 17),
  DRC 1641 with **0 new** copper findings, 975 same-footprint (259 two-pin),
  654 placement-fixable and 12 edge findings; route reason codes are
  `route_partial`, `route_unrouted_connections`,
  `route_unreachable_connections` and `route_fixed_input_drc`. Review with
  that route result is `fix_layout` with `route_summary` `drc_failed`,
  `new_copper_clean: true`, `unreachable_connections: 583`, reason code
  `route_result_fixed_input_drc`, and the fixed-input issue without the
  empty-copper phrase. Full 247-board D* `review` against `9fcaabc`: 0
  mismatches, 0 nondeterminism (226 `route_with_tuning`, 21 `route_now`; 5
  boards report preflight unreachable connections: D3-A `0054` 4/15 and
  `0083` 2/17, D3-B `0004` 7/38 and `0008` 3/55, D3-C `0496` 5/83). The
  fine-pitch pad-row regression test now uses a 0.54 mm pitch on a 10 um grid
  and fails on the pre-fix code (middle pad HARD_BLOCK), proving it exercises
  the half-margin rule. Tests: 211 + 18 and 202 + 18
  (`--no-default-features`); clippy, docs gate and `just check` pass. Docs
  updated in `usage`, `agent`, `router`, `structure`, `CHANGELOG` and the DSN
  routing skill.
  Grid-resolution check on v3: pin-escape unreachable is 583 at the default
  coarsened 152.4 um, 599 at explicit 115 um (about the finest refinement the
  default 4M-cell cap can fit), 578 at 100 um with a 10M cap and 560 at
  76.2 um with a 12M cap; raising `max_grid_cells_per_layer` may enable
  useful refinement but does not replace layout/class fixes. P0 adds one
  obstacle-map build to `profile`/`inspect`/`layout_profile`/`review`
  (v3 release: ~1.8 s vs ~0.04 s before; D2 `00000` review ~0.03 s vs
  ~0.004 s).

- Downstream v4 `schema2pcb` follow-up (`input.dsn` sha256 `c480df59`; same
  intent `795def2f`): GND moved from PWR to SKIP (width 0.2032, clearance
  0.508 = routing.ground) and every class's `smd_smd` typed rule became 0.2.
  With `ignore_net_classes=["SKIP","SKIP_2"]`, `via_drills_um` and
  `via_dfm_fixed_copper=warn`, fixed-input DRC drops from 1641 to 723: 516
  intra-footprint (117 two-pin), 205 cross-component placement-fixable and
  2 edge findings. Class-to-class pairs still use the larger class clearance,
  so GND/PWR_4 pairs (9V/VIN) require 1.524 while GND/SIG, GND/no-net and GND
  edge use 0.508; DRC entries now carry `class`/`class2`, and hard-gate and
  issue messages account for the 2 `other` edge findings. `placement_fixable`
  remains exactly the cross-component pad pairs; same-footprint and edge
  findings are not placement candidates, matching the downstream placer
  policy (same-footprint pad overlap, same-component class-floor and ordinary
  fine-pitch escape must be solved by footprint/class rules or a controlled
  pad-escape rule, not placement).
  Pin escape nominal is 445/738 unreachable (293 reachable), dominated by
  intra-footprint DRC components (U1 115, JK12 33, ...); PWR classes are
  nearly all unroutable at their per-ampere widths under the coarse grid.
  New `pad_escape_width_um` sets an absolute local neckdown width (unset keeps
  the 90% class-width rule; a set value may go below the narrowest class and
  board default widths). Profiles report `pin_escape.pad_escape` and
  `pin_escape.unreachable_pin_refs`: at 100 um the preview is 425 reachable,
  313 unreachable, recoverable 132 (PWR 56/71, PWR_2 22/51, PWR_3 50/106,
  PWR_4 2/31, SIG 295/479). A controlled v4 route (max_passes=1,
  negotiation_rounds=1, max_ripups=0, max_steps=20000, no
  optimizer/sequential/refinement, 180 s budget) completed 350/738 with
  `pad_escape_width_um=100` vs 249/738 with the default 90% under identical
  options; both had 0 new copper DRC and 723 fixed-input DRC, and the
  configured run reported `escape_width_neckdown` on 465 traces. A full 300 s
  v4 default route on the final code was `partial/time_budget` at 267/738
  with 0 new copper DRC because the budget ends before fallback stages. The
  default automatic neckdown remains 90% (the stronger width is opt-in); making a
  stronger escape width automatic or review-recommended is a routing-policy
  decision left open. Full 247-board D* `review` against `0c32739`: 0
  mismatches, 0 nondeterminism. Tests: 213 + 18 and 204 + 18
  (`--no-default-features`); clippy, docs gate and `just check` pass. Docs
  updated in `usage`, `agent`, `router`, `structure`, `CHANGELOG` and the DSN
  routing skill.

- Full base-split PCBWorld benchmark regression on branch head `b7ba9fa`
  (D2/D3-A/D3-B/D3-C, all 247 base boards, same harness and KiCad 9.0.8; CPU
  obstacle maps, D2/D3-A/D3-B overlapped with D3-C): D2 128/128 (342.029 mm,
  3.766 vias), D3-A 99/99 (121.852 mm, 2.899 vias), D3-B 10/10 (430.600 mm,
  16.5 vias), D3-C 9/10 (1179.086 mm, 83.2 vias; 6 unconnected/DRC all on
  `0496`, 77/83). D2 rows are field-identical to the pre-fix D* baseline;
  D3-A rows are field-identical to the immediate parent commit `0c32739`
  (0 differences over 99 boards); D3-B/D3-C match the documented post-fix
  deltas; a D* D3-A spot check gives the same 121.852 mm / 2.899 vias as the
  base run. D3-A mean vias are 2.899, not 2.889 as the earlier note said
  (the D* and base runs agree). `0496` took 777 s under CPU/concurrent load;
  `0473` 6.1 s and `0599` 23.1 s. No Clean Pass, error-level DRC or
  unconnected regression. `just check` passes; benchmark docs and HANDOFF
  were corrected for the D3-A via count. Result dirs:
  `reference/pcbworld_data/rurouting_results_regression_20261230_d2`,
  `reference/pcbworld_data/rurouting_results_regression_20261230_d3a`,
  `reference/pcbworld_data_d3b/rurouting_results_regression_20261230_d3b`,
  `reference/pcbworld_data_d3c/rurouting_results_regression_20261230_d3c`.

- Documentation is split by task. The README is the entry point; `usage` owns
  install, inputs, CLI and MCP; `agent` owns the agent workflow, shared
  contract, BoardProfile, review decisions and hosted artifacts; `benchmarks`
  owns measured results and scoring;
  `performance-notes` owns the causal analysis; `router` owns design and
  algorithm; `checks`, `release`, `structure` and `using-this-template` cover
  development. Do not copy benchmark numbers or architecture details back
  into the README or this file.
- The project is licensed under GPL-3.0-only. Published releases up to and
  including `v0.1.1` remain under MIT OR Apache-2.0. Release archives and the
  GHCR image now include `LICENSE`.
- Agent-facing DSN routing M0 (#51 + #61) is implemented and merged to main
  via #63 and is part of `v0.3.0` (docs follow-up #64; MCP job tools #66):
  `layout_profile` and `review` MCP tools, `inspect.layout`, the shared
  `rurouting-agent/1` envelope and deterministic `rurouting-manifest/1` on all
  five routing/review tools, route-only `/jobs` with per-job SES/DRC artifacts
  (`--artifact-dir`/`artifact_dir`), a separate synchronous
  `/layout-feedback` endpoint, read-only `rurouting profile` CLI summary,
  placement report `baseline_profile` plus per-trial `static_delta`, and
  `docs/agent` plus an example skill. The route-only job lifecycle and
  artifacts are also wrapped as six MCP tools (`job_submit`, `job_status`,
  `job_stop`, `job_cancel`, `job_artifacts`, `job_artifact`); they return the
  shared job snapshot, share the server-side registry/limits with `/jobs`, and
  keep the MCP transport stateless. The BoardProfile includes `layout_score`,
  a router-aligned static estimate of completing all residual connections
  within a finite time budget; its optimization advice is triage for the agent
  to decide whether to rework the input layout externally. Default routing
  policy and SES geometry are unchanged. Validation: `cargo test` covers the
  contract, local/hosted `/mcp` parity, route artifacts, layout-feedback
  separation, MCP job submit/status/stop/cancel/artifact tools over stdio and
  hosted MCP, and the optional 0496 reference case; local checks on `0496`
  report high risk + `route_with_tuning` and a 27% / unlikely score at the
  default 900 s budget, while a release route with the review plan
  now routes `0496` 83/83 with clean DRC; the 0.4.0 default benchmark runs
  `0496` in 914.49 s on CPU obstacle maps (631.113 mm, 90 vias, 526 tracks).
  Profile/review over all 247 D* boards with KiCad supplements was
  deterministic (0 errors, 0 nondeterminism; only 0045 `fix_layout`), and
  default CLI route SES/DRC on five boards across D2/D3-A/D3-B/D3-C were
  byte-identical to the main baseline.
  The agent product is DSN routing only; it exposes no schematic, text-to-PCB
  or placement-search capability.
- PCBWorld-Bench local results (0.4.0, current): D2 128/128, D3-A 99/99,
  D3-B 10/10 and D3-C 10/10 Clean Pass; all 247 boards have zero error-level
  KiCad DRC records and zero unconnected connections. `0496` routes 83/83 in
  914.49 s on the default harness (631.113 mm, 90 vias, 526 tracks); D3-C mean
  potential gain 160.05, mean wirelength 1173.994 mm, mean vias 83.3 and mean
  time 101.3 s. D2/D3-A/D3-B are field-identical to the v0.2.5 baseline
  (342.029/121.806/430.600 mm; 3.766/2.949/16.5 vias). The v0.2.5 baseline's
  D3-C was 9/10 (`0496` 77/83; 1122.0 mm, 77.7 vias, 124.8 s). The 0.4.0
  reruns used CPU obstacle-map rasterization; the v0.2.5/v0.3.0 baseline used
  GPU maps. The harness and scoring caveats are in
  [benchmarks](docs/benchmarks.md) and [bench/pcbworld](bench/pcbworld/README.md).
- D* placement-search validation (fixed key parts, opt-in placement search):
  D2* 128/128 Clean Pass with mean KiCad wirelength 342.029 -> 341.440 mm and
  vias 3.766 -> 3.695; D3-A* 99/99 Clean Pass with 121.914 -> 121.319 mm and
  2.889 -> 2.717 vias; D3-B* 10/10 Clean Pass with 435.123 -> 434.411 mm and
  unchanged 16.4 vias. Fixed/locked components were never moved; max
  displacement was 200 um, all moves were translations, and at most two
  components moved per board. D3-C* is 10/10 in 0.4.0 (`0496` 83/83 with 0
  moved, fallback): mean KiCad wirelength 1160.861 mm, mean vias 83.100, 4
  fallbacks and 12 components moved (all <= 200 um); mean time 341.9 s.
  Against the recorded pre-branch baseline (1116.655 mm, 77.700 vias,
  664.499 s) this trades longer copper and more vias for much lower wall time.
  D2*/D3-A*/D3-B* rows are unchanged because those splits stayed
  field-identical in the 0.4.0 base-split rerun. Full results are in
  [benchmarks](docs/benchmarks.md).
- The formerly trapped-pad D3-A board `0024_memsarray_mems_modules` is routed
  by the automatic pad-escape neckdown fallback; no `via_in_pad` opt-in is
  needed.
- The router has deterministic grid A*, dense-component-first connection
  ordering, negotiated rip-up with four rounds by default, strict local
  rip-up repair for failed connections, configurable round/pass and rip-up
  guards, best-pass retention, up to two finer-grid levels by default
  (`max_grid_refinements`), sequential retry for speculative conflicts, an
  optimizer, optional octilinear cleanup, fanout and teardrops. Cost-model,
  optimizer, adaptive-grid/refinement, fanout/teardrop, octilinear, GPU
  adapter/backend/limit and server job-retention policies are configurable.
  It is a single Rust binary with an MCP server and GPU map rasterization
  enabled in the default build and runtime, with CPU fallback.
- Placement micro-adjustment search is implemented as an opt-in stage
  (`--router.placement.enabled`, MCP `placement_enabled`). It refines only the
  existing placement: DSN/KiCad-locked and user-fixed components never move,
  automatic mode protects parts above `max_movable_pins` (default 40), moves
  are bounded by `radius_um` and translations-only unless rotations are
  requested, and the original placement is kept unless the final full route
  strictly improves the lexicographic objective (unrouted, router DRC,
  Euclidean wirelength plus 2 mm per via, displacement). It writes a trial
  report and adjusted DSN/PCB copies; it is disabled by default, cannot be
  combined with checkpointing, and leaves the default D3-C result unchanged.
  `inspect` now returns `component_refs` and `locked_components`.
- Issue #6 is fixed: duplicate DSN boundaries are normalized, `wire_keepout`
  is parsed, `(type protect)` survives SES output, and per-class `use_via`
  selects the via padstack.
- Issue #7 is implemented: `rurouting-server/1` and `rurouting-job/1` strict
  configuration, shared queue/thread/memory admission, deadline and
  cancellation control with partial snapshots, stdio progress/cancel
  notifications, async HTTP `/jobs` plus JSON `/health`, unambiguous `inspect`
  counts, diagnostics/effective options, and workflow instructions in MCP.
- Issues #15-#19 are implemented and included in `v0.2.1`: explicit
  `grid_pitch_um` keeps the same-grid sequential retry, job files accept net
  class options, negotiation stagnation stopping is configurable, refinement
  selects the finest feasible pitch under the cell cap, and MCP route-job
  lifecycle logs go to stderr under `log_level`.
- Issues #25-#27 are implemented and included in `v0.2.2`: configurable
  within-round guards, best-pass retention, per-round diagnostics and
  bounded MCP logging; configurable cost-model, optimizer, grid/refinement,
  fanout/teardrop, octilinear, GPU and server retention policies with exact
  fallback reasons and `/health` diagnostics; and detection of raw EasyEDA
  fixed copper exported as net-less keepouts.
- Issues #30 and #31 are implemented and included in `v0.2.3`: async jobs
  have a graceful `POST /jobs/<id>/stop` endpoint with saved outputs and
  `stop_reason`, opt-in atomic live-best checkpoints with sidecars, and
  octilinear cleanup now covers serialized partial/stopped snapshots while
  the completed-only optimizer reports `optimizer_skipped_partial`.
  `docs/usage` owns the lifecycle and checkpoint contract; `bench/pcbworld`
  documents the official split membership, the three repaired outline boards
  and the scorer's pad-group alignment.
- Issues #34-#37 are implemented and included in `v0.2.4`: the default
  45-degree board rule is enforced during routing, optimization and every
  serialization path; async `best_routed` and terminal progress are
  consistent; live-best checkpoints run inside negotiation rounds and the
  terminal sidecar uses the final round/pass; and via-in-pad, touching-pad,
  hole-to-hole and hole-clearance DFM rules are enforced by routing and DRC
  with drill data resolved from DSN/KiCad inputs. Multiline copper `gr_text`
  keepouts now bound the longest line, and S-expression strings decode common
  text escapes.
- Completed v0.2.4 routes also get one automatic pad-escape neckdown retry:
  affected net classes reroute at 90% width, then every legal segment is
  widened back. This resolves D3-A board 0024 under the strict via-DFM defaults
  without enabling via-in-pad.
- Issues #40, #41 and #42 are implemented (PR #44):
  `fixed_copper_nets`/`fixed_copper_map` normalize named net-less EasyEDA
  keepout paths and named net-less wires/vias into protected net-owned copper
  (per-net counts and unknown/unconvertible keys reported by `inspect`, `drc`
  and `route`; `(grid ...)` scopes are silent); `via_dfm_fixed_copper`
  (default `warn`) reports fixed-input via DFM findings separately in
  `fixed_input_violations` without blocking success while new/mixed copper
  stays in `violations`; and MCP `drc` now returns input diagnostics,
  `fixed_copper` counts and compact DRC `effective_options` (including drill
  coverage and `via_dfm_checked`). `drc` accepts the fixed-copper map and
  `via_dfm_fixed_copper` as well.
- D3-C (the 10 hard.test boards from `d3.json`) was prepared locally under
  `reference/pcbworld_data_d3c/` with the official PCBench prep chain and the
  prebuilt KiCad 9.0.8 AppImage; `make_guide` hit no DRC truncation
  (`truncated: false` for all trials). The local D3-C run (9/10 Clean Pass,
  only `0496` failing; `0473`, `0571` and `0599` fixed under the same
  defaults), its per-board breakdown, the `--dataset d3c` harness membership
  check and the consolidated PCBWorld-protocol comparison are included in
  `v0.2.5` (PR #45).
  PCBWorld v5
  actually publishes full 292-board D3-C results (Tables 4/30); the 10-board
  `hard.test` subset is a separate, non-comparable evaluation set. The
  10-board reference layouts score CP 0.900, not 1.00.
- `v0.2.3` includes the lifecycle/checkpoint fixes and a 237-board benchmark
  rerun on the v0.2.3 codebase: 128/128 D2, 99/99 D3-A and 10/10 D3-B Clean
  Pass, zero DRC errors, zero unconnected, and identical split
  potential/routability scores to the v0.2.0 run. Mean WL/vias are
  325.0/3.70 (D2), 117.0/3.11 (D3-A) and 418.0/17.7 (D3-B). The default
  GPU-capable build fell back to CPU because the container could not create a
  GPU device (`Not enough memory left`); mean times are 1.34/1.09/3.05 s.
  Four boards changed geometry relative to v0.2.0 (`0010`, `0006`, `0052`,
  `0083`) with potential unchanged. Fixed results are recorded in
  [benchmarks](docs/benchmarks.md) and the `reference/` result checkouts are
  git-ignored.
- The `v0.2.4` benchmark rerun used the official KiCad 9.0.8 AppImage and GPU
  obstacle maps on the container's NVIDIA GeForce RTX 2060. Defaults produced
  D2 128/128, D3-A 99/99 and D3-B 10/10; mean wirelength was 341.5/122.8/437.8
  mm and mean vias 3.80/2.89/17.7. The formerly trapped-pad D3-A board 0024 is
  resolved by the automatic pad-escape neckdown retry without enabling
  via-in-pad. Mean times 1.36/1.50/4.41 s are GPU-path numbers and not directly
  comparable to the v0.2.3 CPU-fallback record.
- `just check` and `just verify` are green. The release review is separate:
  run `just tag-check` on the release commit.
- Local reference checkouts under `reference/` are git-ignored. They are used
  for validation and are never committed.

## Decisions

- SES verification is default-on for routed runs (`verify_ses=auto`), not
  opt-in: measurement shows 0-11 ms CPU standalone and one extra in-memory DRC
  plus design reload per route, so there is no reason to hide it. `-drc`,
  `--ses_report` and MCP `route` report and gate on verification plus clean
  DRC; a bare CLI `-do` route verifies silently and gates only on verification
  failure so 0496-class DFM findings and pure-route output/exit semantics are
  preserved. Explicit `true`/`always` keeps forcing routing and the clean-DRC
  gate; `false`/`never` restores the pre-verification shape. Requested/
  effective options echo the policy string and whether verification ran.
- The README is a landing page. Detailed material belongs in one docs page,
  with links from the entry, so readers can stop at the depth they need.
- The CLI and MCP server are the supported interfaces. There is no GUI and no
  general-purpose REST API; the hosted HTTP surface is MCP (`/mcp`), async
  route-only `/jobs`, `/layout-feedback` and the `/jobs/<id>/artifacts`
  endpoints.
- The agent product is local MCP + hosted HTTP for DSN routing only. Both
  transports expose the same five routing/review tools and six job tools. The
  routing/review tools carry the `rurouting-agent/1` contract; the job tools
  wrap the shared `/jobs` lifecycle and return its job snapshot, whose finished
  `result` carries the route envelope/manifest. MCP job state is server-process
  state shared with `/jobs`; `/mcp` remains stateless per request.
  Hosted artifact jobs are route-only: they require an explicit `artifact_dir`,
  accept inline `design_text` only, and write SES/DRC/manifest under
  `<artifact_dir>/<job_id>/`. `/layout-feedback` and the synchronous
  `layout_profile`/`review` MCP tools bypass route job admission and never
  block `/jobs`; placement search stays opt-in engine R&D.
- `layout_score` is a router-aligned static estimate of finishing all residual
  connections within `time_budget_ms` (default 900 s). It uses the router
  connection model, actual planned grid/refinement, planned-grid A* work,
  failure-pressure retry work, default policy and pressure factors; it is
  advisory triage, not a guarantee. Its optimization advice may suggest
  improving the input layout externally; rurouting itself never moves parts.
  `review` still never recommends internal placement search, schematic or
  text-to-PCB.
- `0496` is a static-risk regression case, not a tuning target. High
  fine-pitch/escape risk yields `route_with_tuning` with fanout/escape/repair
  emphasis and a 900 s budget; 0.4.0 closes it at 83/83 with clean DRC through
  the generic nested facing-row fan, and the default router policy and
  45-degree/via-DFM rules are unchanged.
- Routing uses grid A* with rip-up/reroute and the optimizer; there is no
  geometric push-and-shove and no global auto-placement. Placement movement is
  limited to the opt-in, bounded, router-judged micro-adjustment search.
- Benchmark scoring uses the paper-era `drc_dense_promoted` reward through an
  independent scorer with stock KiCad DRC. It is a local comparison, not an
  official PCBWorld Engine leaderboard submission.
- The GPU feature covers obstacle-map rasterization only. A* and DRC stay on
  the CPU. The `gpu` feature is on by default and the CLI/MCP runtime default
  attempts GPU maps; CPU is the fallback when no suitable adapter or resource
  limit is available. There is no size/timing threshold.
- MCP server limits are process-wide: active route jobs, queue length, shared
  worker threads and a soft memory admission budget. `memory_budget_mb` is a
  deterministic preflight/admission budget, not an OS hard limit. Stop/cancel
  priority is deterministic: hard cancel wins over graceful stop, which wins
  over the time-budget deadline; hard cancel keeps its no-output semantics.
  The optimizer stays completed-only and partial snapshots surface the skip.
  `job_config`
  is mutually exclusive with inline route arguments; relative paths resolve
  from the job file directory. stdio route calls run in a worker so progress
  and cancellation notifications work; HTTP `/mcp` stays synchronous JSON and
  async HTTP clients use `/jobs`, `GET /jobs/<id>` and
  `POST /jobs/<id>/cancel`.
- Fixed benchmark scores use the default GPU release build; there is no
  separate CPU/GPU benchmark row. Small-board mean time includes the one-time
  GPU initialization cost.
- GPL-3.0-only applies from the license-change commit onward. Earlier releases
  keep their published MIT OR Apache-2.0 terms.
- Releases are deliberate. Do not create a `v*` tag without an explicit request.

## Open and deferred threads

The maintained list of current limitations is in
[Router limitations](docs/router.md#limitations) and
[Usage scope](docs/usage.md#current-scope). Active engine gaps and future ideas
that still need a home there:

- Rule-based roadmap audit (2027-01-01, local git-ignored notes
  `reference/scratch/roadmap_audit.md` and `reference/scratch/gcell_design.md`):
  modules 1 (DSN clean, exact integer geometry, flat clearance, raster maps and
  DRC sweep), 2-MST, detailed A*, cycle/stagnation/window repair, the exact DRC
  engine, multi-pin attach, opt-in soft/rip-up present-congestion cost, opt-in
  G-Cell corridor guidance, portfolio racing (`baseline`/`gcell`, auto
  default-on) and the SES round-trip verifier (module 8; now default-on for
  routed runs, first current-state bullet) are implemented. Still open or
  partial: full per-resource PathFinder present occupancy with temporary
  sharing/legalization, copper-cell mid-trace attach, push-and-shove (currently
  a documented non-goal), CP-SAT or local exact repair, joint BGA layer/lane
  escape planning (opt-in geometry-based per-pad BGA escape/fanout now exists
  but regressed the current BGA fixtures and defaults to off), coupled
  dual-net differential-pair negotiation (explicit metadata, soft follower
  coupling and meander equalization now exist; default auto with metadata),
  oscillation detection, and broader validation on harder/292-board D3-C and
  BGA/diff-pair fixtures. G-Cell and
  present congestion stay opt-in/default-off because hard-board results are
  mixed (`0496` regresses under present congestion; G-Cell regresses `0099`
  and needs more passes on `0599`). Portfolio auto policy is default-on (see
  the newest chronological bullet); G-Cell standalone remains opt-in with its
  structural and cost gates. Copper mid-trace attach, oscillation/window
  variants, diff-pair/BGA fixtures and GPU residency/batching are the next
  candidates. The audit has exact hook points and risk notes.
- GPU acceleration roadmap (2027-01-01): GPU map rasterization is exact but not
  a speedup at current sizes; optimizer A* remains the hottest stage. Stage 1
  exact reverse reachability is merged. Stage 2 GPU hybrid search merged opt-in
  (PR #75): default `prune` mode computes an exact reverse distance field on
  the shared device and prunes the continuing CPU A*, preserving CPU paths;
  `path` mode is experimental because fixed tie order changed negotiation
  (`0599` slower with changed WL/vias; `0496` 78/83). Prune preserves
  SES/DRC on `0473`/`0626`/`0599`/`0083`/`0496` and cuts A* nodes 25-60%
  (`0496` 901.4M -> ~603M); present-congestion and coarse-guided searches fall
  back to CPU. It stays off by default because of small-board initialization
  overhead and single-engine serialization; next steps are an auto size/threshold
  policy, batched multi-query optimizer fields and device-resident maps. G-Cell
  merged opt-in (PR #74) and is a portfolio variant, not a default.
- Placement search is opt-in and local; global auto-placement, side flips,
  component swaps and footprint-keepout-aware movement remain out of scope.
- Full BGA escape/fanout and necked-width routing for dense pad fields.
- Wider cross-adapter/Windows DX12 GPU validation; GPU search acceleration is
  tracked in the GPU roadmap bullet above.
- More ways to spend a large search budget only on the last few open
  connections.
- `layout_score` calibration is intentionally lightweight; revisit its A*
  corridor factor, throughput and pressure constants only with broader route
  evidence, not by tuning on `0496`.
- Base and D* state: v0.4.0 shipped D2 128/128, D3-A 99/99, D3-B 10/10 and
  D3-C 10/10. The unreleased combined main was revalidated on all four base
  splits and all four D* placement rows (Clean Pass 128/128, 99/99, 10/10,
  10/10; 0 DRC/unconnected; base SES/nodes identical to the post-attach combined
  baseline). D2* `board_00090` (+0.075 mm) and D3-C* `0473` (-8.52% WL,
  -6 vias) differ from the earlier multi-pin attach D* rows; the `0496` row is
  reused because its base routing and SES are byte-identical. `0045` passes the
  hard gate; KiCad may still apply a net-class floor above a class-local
  `smd_smd` exception to fixed pads, so benchmark DRC remains the ground truth
  for any changed result.
- The downstream `schema2pcb` v3 board (actual `routing-intent.json` with GND
  pour-deferred and the no-connect sentinel; 738 routable connections, 1641
  real fixed-input DRC findings and no ignored-class findings) remains
  `fix_layout`: 975 findings are within one footprint (259 on two-pin parts),
  654 are cross-footprint placement-fixable and 12 are edge findings. P0 now
  surfaces that split and the pin-escape preflight. The layout owner should
  resolve the intra-footprint/footprint-rule and edge findings and re-place
  components for the 654 placement-fixable ones. A 300 s route still routes
  146/738 with 0 new copper DRC; 583/738 connections are pin-escape
  unreachable at the 152.4 um coarse grid, but the budget ends before the
  fallback stages, so finer-grid refinement or neckdown may still recover some
  (D3-A `0054` demonstrates recovery); raise the budget when fallbacks should
  run or fix the layout/class rules. The earlier pre-intent numbers (308
  scoped DRC, 139/738) are superseded by the intent run; the downstream
  move's 348 new class-floor findings remain a warning that an external
  optimiser must model class-to-class clearance, not only the global/smd_smd
  value.
- P1/P2 follow-ups: the configurable pad-escape neckdown width shipped in
  0.4.0 (`pad_escape_width_um`); remaining items are a warning when an ignored
  net class still has obstacle copper and an optional
  `fixed_input_drc_policy` so callers can choose whether fixed-input findings
  block route success.
- The automatic same-grid retry, finer-grid refinement and pad-escape
  neckdown still run only after the negotiation rounds complete; a
  time-budget stop before them reports `fallback_skipped_time_budget`. On the
  downstream DSN pass 1 takes ~114 s; a 116 um refinement run on the pre-fix
  map took ~193 s for 133/738, so reserving budget for refinement was not a
  clear win. Raise `time_budget_ms` when the fallback stages are needed.
  Progress and elapsed reporting are now live during a pass.
- The D3-C* quality tradeoff (0.4.0: 1160.861 mm / 83.1 vias / 341.9 s versus
  the recorded pre-branch baseline 1116.655 mm / 77.7 vias / 664.5 s) should
  be revisited if WL/via quality becomes a scored target rather than an
  informational metric.

### Resolved dense-bus work (provenance)

These entries record the 2026-12-30/31 dense-bus investigation and its
resolution. The nested facing-row fan (0.4.0) closed the remaining `/P3` gap;
`0496` now routes 83/83 with clean DRC and D3-C/D3-C* are 10/10. They remain
for provenance and for the reverted-experiment record.

- `0496` 10/10 investigation (2026-12-30): all 83 connections are pin-escape
  reachable on the final 19 um grid, so the 6 open connections are
  search/congestion failures, not package or clearance failures. Every
  general routing knob tried failed to improve on 77/83: `negotiation_rounds
  8` is 77/83 (later rounds regress), `fanout.enabled` is 77/83, `any_angle`
  is 76/83, `via_cost` 40 or 160 is 76/83 each, and a 14 um grid is 75/83. A
  `--via_in_pad true` run alone was a no-op because `via_touching_pad` stayed
  false (pads remained via-blocked); enabling both gives 76/83 at default,
  77/83 at `via_cost 40`, and 77/83 with the right passive cluster shifted
  500 um, so via-in-pad does not close the gap. Uncommitted experimental
  repair stages (dense-bundle, window, LNS/pathfinder) plateau at 79/83; the
  remaining four there are U2->U1 LCD bus signals (`/LCD_SEG5`, `/LCD_COM3`,
  `/LCD_COM1`, `/LCD_SEG8`), and the failing subset shifts with routing order.
- `0496` placement search / D3-C* (2026-12-30; the final 0.4.0 rerun is in
  the nested facing-row fan entry below: D3-C* 10/10, `0496` 83/83 with 0
  moved and fallback): the recorded pre-branch D3-C* placement run was 9/10
  with `0496` at 0 moved components and 77/83 (fallback). D3-C*
  locks U1 (QFN-64, 80 pads) and U2 (LCD, 27 pads); only 14 passive parts are
  movable. Full-route micro-move experiments on D3-C* (legal placements,
  default routing) cap at 79/83: single moves are 75-78/83 (`R1` left 500 um
  is 78), the right passive cluster (C5, U4, C6, C7, C8) shifted right 500 um
  is 79/83 with C1 / `/LCD_COM2` / `/LCD_SEG8` / `/LCD_SEG14` open,
  combinations with bottom or left moves are 74-79, larger cluster moves
  (700-1500 um) and both-side moves are 75-79, and grid-aligned moves do not
  help (495.3 um = 13 x 38.1 um gives 77, 500 um gives 79, 533.4 um gives 75:
  non-monotonic, so grid phase is noise, not the lever). Moving the LCD
  connector U2 itself on unlocked D3-C (0.5-1.5 mm down/left/right/up) gives
  73-76/83, worse than baseline. Passive moves shuffle which connections fail
  but never remove more than two of the original six. The limit is routing
  capacity in the QFN-64 bottom/right escape and the 24-net LCD bus, not
  something micro-adjusting free passives can solve; the next step is a
  structural routing change (organized QFN escape/fanout plus bus
  channel/layer planning), validated on a broad board set rather than tuned
  on `0496`. No default 45-degree, via or DFM rule was changed; via-in-pad
  was only run with explicit flags for diagnosis.
- `0496` structural follow-up (2026-12-30): the remaining gap is routing
  capacity, not a recoverable placement or DFM-policy issue. Earlier
  full-route experiments on `0496` all capped at 79/83: neckdown at 170 um or
  152.4 um (the board's project minimum track width) is 77/83; enabling both
  `--via_in_pad` and `--via_touching_pad` is 76-77/83; relocating the bottom
  passives to the bottom corners is 73-76/83; shifting them down 0.7-0.9 mm
  is 75-77/83; relocating the VCC wire pad P8 and shifting the bottom
  passives down 1.0-1.5 mm on unlocked D3-C peaks at 79/83; combining the
  experimental window/LNS/bundle repair with the best right-cluster
  placement is 76/83. The binding constraints are the QFN-64 0.5 mm pitch
  with 0.46 mm minimum vias (via-in-pad cannot fit), the 0.1524 mm minimum
  clearance, and the two-layer board; the last four connections shift
  between configurations and never all close. D3-C* therefore stays 9/10.
  Making `0496` pass would need either a design-rule change (smaller vias or
  clearance, explicit approval) or a research-grade dense-bus/QFN-escape
  router (planned via field plus bus lane/layer assignment), not a parameter
  or micro-placement change. Decision: keep D3-C* at 9/10 honestly rather
  than overfit `0496`; treat a structural router project as a separate,
  broadly validated effort.
- `0496` reference solution and geometry (2026-12-30, correcting an earlier
  note): the shipped `processed_v9.kicad_pcb` / `final.json` `solution` routes
  the **same** netlist as `processed_v9_guide_v3_unrouted` (no pin remap; an
  earlier claim came from using the wrong footprint rotation sign). KiCad DRC
  on the shipped board reports 0 unconnected and 0 error-level violations, so
  `0496` is routable at 83/83 under the default rules. The shipped board is a
  valid reference solution inside the dataset and must not be used as router
  input/output or copied (overfitting); it is feasibility evidence and a
  structural comparison only. Corrected geometry: U1 top pins 1-16 carry 12
  LCD signals plus C1; right pins 57-64 are SEG19-24; left pins 25-32 are
  SEG2-9; bottom pin 33 is SEG1. The critical region is the narrow U2-U1 top
  channel (U2 pad bottoms y=91.66, U1 top pads y=93.63), not the QFN bottom.
  The shipped solution routes wrap-around bus nets with a short F.Cu escape,
  a B.Cu trunk and two vias (e.g. SEG1-9: ~2 mm F.Cu + ~10-13 mm B.Cu, 2
  vias; C1 3.2 mm F.Cu + 14.7 mm B.Cu), while keeping short top/right links
  all on F.Cu (COM1-3, SEG14-18, SEG19-24, 0 vias). Our router leaves many
  wrap-arounds on F.Cu (`SEG4` up to 67 mm and 8 vias) and fails short top
  links (`/LCD_COM2`, `/LCD_SEG14`) plus `/LCD_SEG8` and C1; total vias are
  94 versus the reference 68.
- Dense-bus layer planning and routing order (2026-12-30, implemented and
  committed): the router plans layers for dense-component buses before the
  first negotiation round. When two components with at least eight pins each
  face each other and their facing-row connections cross, the crossing graph
  is two-coloured: one colour stays on the pad layer while the other prefers
  the opposite signal layer as a trunk. A link between two dense components
  wraps on the opposite layer only when an endpoint sits on the far half of
  its component, away from the other component; links fanning out on the near
  half stay on the pad layer. Long links (6 mm or more) from a dense component
  to a non-dense part also prefer the opposite layer. Connections with a
  planned layer preference are then routed before the remaining
  dense-component links. The A* step cost adds 2 for pad-layer steps of
  back-preferred connections and 1 for back-layer steps of front-preferred
  ones; via costs still apply, so short local links stay on the pad layer.
  Boards without a crossing dense bus keep their previous layers and order.
  On `0496` this gives 80/83 (up from 77/83; unconnected and DRC records 6 -> 3,
  open `/LCD_COM3`, `/LCD_SEG11`, `/LCD_SEG7`) at 601.0 mm / 76 vias / 665 s
  versus 640.5 mm / 94 vias / 777 s. Full 247-board base-split rerun with the
  final binary (result dirs `reference/pcbworld_data/rurouting_results_busorder_d2`,
  `reference/pcbworld_data/rurouting_results_busorder_d3a`,
  `reference/pcbworld_data_d3b/rurouting_results_busorder_d3b`,
  `reference/pcbworld_data_d3c/rurouting_results_busorder_d3c`): D2 128/128
  field-identical; D3-A 99/99 with only 3 boards changing wirelength/vias
  (`0033` 103.782 -> 81.100 mm and 0 -> 2 vias; `0048` 77.647 -> 96.870 mm and
  8 -> 6 vias; `0049` 74.497 -> 74.926 mm and 7 -> 10 vias) and mean WL
  121.852 -> 121.821 mm; D3-B 10/10 field-identical; D3-C 9/10 with only
  `0496` changed; 243/247 boards field-identical. The `0048` wirelength
  increase comes from the bus-first order (near/far alone leaves it at
  77.664 mm) and keeps Clean Pass; D3-A mean WL still improves. The D*
  placement-search runs were not repeated. Ablations: near/far alone 77/83,
  bus-first alone 77/83, both 80/83, keep-best-pass/longer passes/longer
  rounds stay at 80/83, dense-other bias off 76/83, pair-only bus-first 77/83.
  All experimental switches were removed; the planning and order are
  automatic. The local window repair below then lifted `0496` to 81/83; the
  two remaining connections are `/LCD_COM3` and `/LCD_SEG7`.
- Last-mile window repair (2026-12-31): `repair_unrouted_window` runs after
  the negotiation rounds and before optimization when connections remain
  unrouted. For each failed connection it ranks foreign routes by distance to
  the connection's pin corridor, takes the nearest eight within 2 mm, rips
  them and re-routes the window (failed first, then by direct pin length, hard
  search then `soft_retry`, failures promoted to the front of the next round;
  at most 3 rounds); only a fully routed window is committed. On `0496` it
  closes `/LCD_SEG11` (5.3 mm, 2 vias): 81/83, 627.9 mm, 82 vias, 876 s under
  the concurrent CPU run, open `/LCD_COM3` and `/LCD_SEG7`. Tuning on `0496`:
  windows 2-2.5 mm with 6-10 routes, 3-4 rounds and 1-3 passes all gave 81/83;
  3-4 mm windows with 12-16 routes stayed at 80, and alternate-bias or
  ordering variants were stopped without a result. The repair is tracked as
  `window_repair_recovered`: a board routed cleanly only by the repair is
  still refined at finer pitches. Without that flag `0052` and `0098`
  early-returned at the coarse adaptive grid and regressed (145.5 mm and
  78.1 mm); with it `0052` is back at 86.924 mm / 4 vias. Full 247-board rerun
  (`rurouting_results_window2_*`): D2 128/128 and D3-B 10/10 field-identical;
  D3-A 99/99, mean WL 121.852 -> 121.806 mm and vias 2.899 -> 2.949, with a
  fourth changed board `0098` (78.307 mm / 4 vias -> 76.804 mm / 6 vias);
  D3-C 9/10, mean WL 1179.086 -> 1173.669 mm, vias 83.2 -> 82.5, unconnected
  6 -> 2, only `0496` and `0546` changed (`0546` 1852.783 mm / 11 vias ->
  1811.256 mm / 16 vias, Clean Pass unchanged); 241/247 boards
  field-identical and Clean Pass counts unchanged except `0496` still
  non-clean. A `window_repair_recovers_a_blocked_connection` unit test covers
  the repair. Next: the two remaining connections (`/LCD_COM3`, `/LCD_SEG7`);
  D3-C* placement search was later rerun with the structured repair below.
- Structured dense-bus lane repair (2026-12-31, implemented and committed on
  `fix/schema2pcb-clearance-defects`): when the round loop and local window
  repair still leave at most two connections open on a board with a crossing
  dense bus, the router re-plans the bus as a unit on ordered lane guides
  (pad-layer front lanes, opposite-layer trunk lanes and wrap fans, staggered
  entry-via slots) and routes the group in lane order with strict layer locks,
  trying both colourings and several phase orders. Foreign routes that still
  clear the new bus keep their exact copper; the repair first re-routes the
  group alone and then, if needed, the whole board with the bus claiming its
  lanes first. Displaced foreign connections are re-routed around the bus,
  then recovered by a protected window repair and soft-path retry (committed
  bus links marked as hard obstacles), then by an unprotected re-negotiation;
  a window commits once every group member routes, and the whole repair rolls
  back unless the board ends with fewer open connections than before. The
  repair is tracked as `dense_bus_recovered` (keeps the finer-grid refinement
  path), and non-optimizer copper paths now drop collinear vertices (SES
  segmentation only; geometry and clearance unchanged). `0496` goes from
  81/83 to 82/83: `/LCD_COM3` and `/LCD_SEG7` close, `/Net-(C1-Pad1)` and
  `/LCD_SEG13` move to longer paths, and `/P3` is displaced and remains the
  single open connection. `/P3` (U1-19 to P3-1) is sealed in a pocket by the U1
  pad row/EP, the bus entry-via rows, the `/Net-(P4-Pad1)` pad-layer diagonal
  and `/B_LIGHT`; any pad-layer escape must cross the U2 pad/source-via row
  through the narrow left band already occupied by `/Net-(P4-Pad1)`,
  `/B_LIGHT`, `/LED_2`, `/B_MODE`, `/Net-(P10-Pad1)`, `/Net-(C1-Pad1)` and
  `/LCD_SEG13`; closing it needs a coordinated re-route of that left-corridor
  cluster (about 8-10 connections), which wider-window and thorough-retry
  experiments did not achieve. Default harness run (`root0496/run_busfix`):
  82/83, 612.244 mm, 78 vias, 476 tracks, 989 s, grid 140 um refinement, 2
  refinements accepted, 1 sequential retry, unrouted `/P3`, 1
  unconnected/DRC record (connectivity only). Full 247-board base-split rerun
  (`rurouting_results_busfix_{d2,d3a,d3b,d3c}` vs `window2_*`): D2 128/128 and
  D3-B 10/10 field-identical; D3-A 99/99 with 98 field-identical and `0024`
  track_count 643 -> 59 (wirelength 22.121427 -> 22.121491 mm, vias
  unchanged); D3-C 9/10 with only `0496` changed (81/83 -> 82/83, unconnected
  2 -> 1, drc 2 -> 1, 627.864 -> 612.244 mm, 82 -> 78 vias, 411 -> 476
  tracks); 245/247 boards field-identical and no regressions. D3-C* placement
  rerun (`rurouting_results_busfix_d3c_placement`, merged from concurrent
  parts, vs the recorded `rurouting_results_d3c_placement` baseline): Clean
  Pass stays 9/10; `0496` routes 82/83 instead of 77/83 (unconnected/drc
  6 -> 1, 612.244 mm, 78 vias, 0 moved, fallback to its now 82/83 baseline
  route, 2191 s including placement trials); mean WL 1116.655 -> 1158.974 mm,
  vias 77.700 -> 81.900, mean time 664.499 -> 346.642 s. Three boards
  field-identical (`0423`, `0448`, `0571`); six others differ in
  wirelength/vias/track counts or placement outcome because the branch's
  routing defaults changed after the Dec-29 baseline was recorded (coarse-grid
  defect-fix batch plus dense-bus planning/order/window), all keeping Clean
  Pass. Against the current branch's default D3-C run, placement search
  improves WL on six boards (`0400`, `0423`, `0473`, `0520`, `0546`, `0599`)
  and falls back on four (`0448`, `0496`, `0571`, `0626`); 12 component moves
  total, all translations <= 200 um, fixed/locked parts never moved. Unit test
  `dense_bus_repair_plans_ordered_lanes_with_layer_locks` covers lane planning
  and the layer locks.
- Nested facing-row fan (2027-01-01, implemented and committed on
  `fix/schema2pcb-clearance-defects`; closes the `/P3` plateau): the dense-bus
  lane planner now packs four facing-row back links as a nested fan. When the
  four links have monotone source/target order, the first (outer) source via
  drops onto its lane row, the last (innermost) source via moves into the
  target row at the previous source column, and the middle lanes dip under the
  source-via row and the previous dip before settling on their lane. The outer
  lanes turn down left of the lanes inside them. This removes the source-via
  fence that used to seal the corridor beside the package, so
  `/Net-(C1-Pad1)` can route straight down on B.Cu under the QFN and the
  side-pin escapes (`/P3`, `/Net-(P4-Pad1)`, `/B_LIGHT`, `/LED_2`,
  `/B_MODE`, `/Net-(P10-Pad1)`) have room. The change is rule-driven: no
  board-specific names, no changed clearance, via or 45-degree rule. Unit test
  `dense_bus_four_facing_back_links_pack_as_a_nested_fan` covers the fan's
  via/lane shape.
  Validation (clean fan-only build, `reference/scratch/bin/lead_clean_fan`,
  same harness and KiCad 9.0.8):
  - `0496` default harness (`root0496/run_fanonly`): 83/83 Clean Pass, 0
    unconnected, 0 error-level DRC, 631.113378 mm, 90 vias, 526 tracks,
    914.49 s, grid 140 um refinement (2 refinements accepted, 1 sequential
    retry). Explicit 14 um run (`runs/dev14bn.ses`, clean build): 83/83 in
    9m23s, same geometry; independent score `clean_pass: true`, 0 DRC.
  - 247-board base-split rerun (`rurouting_results_fan_{d2,d3a,d3b,d3c}` vs
    `rurouting_results_busfix_*`): D2 128/128, D3-A 99/99, D3-B 10/10, D3-C
    10/10; 246/247 field-identical; only `0496` changes (82/83 -> 83/83,
    unconnected/DRC 1 -> 0, 612.244 -> 631.113 mm, 78 -> 90 vias, 476 -> 526
    tracks); 0 regressions. D2/D3-A/D3-B summaries and all boards except
    `0496` are byte-identical to the previous dense-bus run.
  - D3-C* placement rerun (`rurouting_results_fan_d3c_placement`, main 5 +
    five single-board parts merged): 10/10 Clean Pass (up from 9/10); only
    `0496` changes (83/83, 0 unconnected/DRC, 631.113 mm, 90 vias, 526 tracks,
    0 moved, fallback, 2094 s including placement trials); the other nine
    boards are field-identical to the busfix placement rerun. Mean WL
    1158.974 -> 1160.861 mm, mean vias 81.900 -> 83.100, mean time
    346.642 -> 341.920 s; 12 component moves total (all <= 200 um
    translations), fixed parts never moved. Against the recorded pre-branch
    baseline (`rurouting_results_d3c_placement`), 10/10 vs 9/10, mean WL
    1116.655 -> 1160.861 mm, mean vias 77.700 -> 83.100, mean time
    664.499 -> 341.920 s; three boards field-identical (`0423`, `0448`,
    `0571`) and seven differ because branch routing defaults changed since
    that baseline.
  - Reference/tolerance note: the shipped `0496` reference solution uses
    0.35 mm centre spacing (0.15 mm copper gap) at several pinch points; that
    is within KiCad's 5 um `max_error` tolerance but below the router's
    nominal 0.1524 mm clearance. The strict planner therefore uses a slightly
    wider fan and more vias (90 vs 78) than the 82/83 layout, without
    relaxing any rule. The earlier plateau analysis (below) and its reverted
    experiments remain as history; they are superseded by this fan and the
    recovery cleanup. The `/P3` plateau is closed; no open dense-bus blocker
    remains for `0496`.
- Structured dense-bus repair plateau on `0496` `/P3` (2026-12-31, investigation
  only; committed behaviour stays at 82/83, all experiment binaries/sources
  live in `reference/scratch` and were never committed): instrumented the
  committed binary at 14 um and traced why `/P3` stays open after the
  structured repair. The group-only window fails; the full-board bus-first
  window closes `/LCD_COM3` and `/LCD_SEG7` but reopens `/Net-(C1-Pad1)` and
  `/P3`. Recovery (protected window repair for `VCC`/`P4`/`B_LIGHT`/`LED_2`,
  protected soft retry, then the unprotected 2 mm/8 window and soft retry)
  never reduces the open count: the unprotected soft path (934 cells) rips
  `/LCD_SEG1` and `VCC`, and `VCC` cannot restore because `U1-18` (`VCC`) and
  `U1-19` (`P3`) share the only left exit of the U1 left pad column; the
  radius-1000 local rip-up routes `P3` but then `VCC` or `/LCD_SEG9` cannot
  restore. Keeping `VCC` and `P4` hard leaves no route for `P3` at all: the
  81/83-state `P3` path used a via at (52.84,-95.67) and a B.Cu trunk at
  x=52.42, which fits only when `P4`'s elbow is at 52.34, `SEG7`/`SEG8`/`SEG9`
  take lanes at 51.96 or further left, and `C1` keeps its short right-side
  route instead of the long B.Cu detour at y=-89.27. Four general repairs
  were tried and reverted: (1) foreign-first full-board window (all foreign
  routes kept first) -- members fail to route; (2) planning the bus lanes
  around fixed foreign copper (lane-range/polyline clearance against the
  already-routed copper) -- both windows fail and the result regresses to
  81/83; (3) retrying the full-board window with the displaced `C1`/`P3` old
  routes pinned from `saved_routes` -- `SEG5`/`SEG6`/`SEG8`/`SEG9`/`SEG11`/
  `SEG13` fail; (4) re-routing only the open members while treating the
  already-routed bus members as foreign -- open count rises 2 -> 3 and the
  guard rejects it. Closing `/P3` needs a more global multi-net search (joint
  lane/escape reservation or an exhaustive order search over the 16-member
  group), not another local window. Decision: keep 82/83 and the validated
  247/D3-C* results; ask the human before investing further. Reference
  comparison (the shipped `final.json` solution): it routes `/Net-(P3-Pad1)`
  entirely on F.Cu through the far-left cluster (U1-19 left at y=-95.75 to
  x~51.5, down-left across y~-97, up at x~48.0, above U2 at y~-89, to P3);
  `/Net-(P4-Pad1)` and `VCC` run in parallel with it (P4 exits U1-20 at
  y=-96.25, VCC at y=-95.25); `SEG7`/`SEG8`/`SEG9` use B.Cu lanes under the U1
  left pad column (x~52.44/52.80/53.15); `C1` stays on its short right-side
  route and `SEG3`/`SEG4` wrap around the far left. A 83/83 solution
  therefore needs a joint plan of the U1 side-pin escapes and the bus lanes
  (lanes under the pads, side pins in parallel on the pad layer); the current
  lane planner packs all left wraps into x 48.2..52.7 and the repair keeps
  the side-pin routes out of the re-plan, so it cannot reach that
  arrangement. Next idea if this is pursued: plan the left wrap lanes
  target-side/under-pad instead of as one far-left bundle, and include the
  U1 side-pin escapes (`P3`, `P4`, `VCC`, `B_LIGHT`, `LED_2`, `B_MODE`, `C1`)
  in the same window as the group. The reference also confirms the netlist
  is routable at 83/83 under the default rules. Decoding the reference's
  left-column layout (all on the existing pads): U1 pins 18-24 (`VCC`, `P3`,
  `P4`, `B_LIGHT`, `LED_2`, `B_MODE`, `IR`) exit left on F.Cu in pin order at
  rows y=-95.25..-98.25 to x~51.5 and then fan around the left cluster; the
  lower-left bus pins 25-32 (`SEG9`..`SEG2`) use B.Cu lanes packed against the
  U1 left pad column (`SEG9` 53.15, `SEG8` 52.80, `SEG7` 52.44, `SEG6` 52.09,
  `SEG5` 51.74, `SEG4` 51.39; `SEG3`/`SEG2` 48.80/48.45) with their target
  vias at y=-98..-102.5, and `SEG1` wraps the bottom. Our planner instead
  packs all nine left wraps into x 48.2..52.7 and puts their target vias in
  the left cluster, which leaves no F.Cu corridor for the side-pin rows.
  Concrete next step if pursued: a side-pin-aware planner pass that (a)
  routes U1 side-pin F.Cu rows in pin order to a breakout column first, (b)
  anchors the lower-left bus lanes and their target vias against the pad
  column (x~51.4..53.2) leaving x<51.2 free, and (c) only then routes the
  remaining wraps, with the whole set inside one window. Validate on the full
  247-board set and D3-C*; expect D3-A `0033`/`0048`/`0049`/`0098` and D3-C
  `0546` to move again with Clean Pass unchanged. Sixth attempt
  (2026-12-31, reverted): `dense_side_escape_order` ordered the U1 side-pin
  connections sharing the open pin's edge in pin order (`GND`, `VCC`, `P3`,
  `P4`, `B_LIGHT`, `LED_2`, `B_MODE`, `IR`) and a full-board window routed
  those first on the empty board before the guided bus members; all 10
  variants failed to place every early or member connection, so the bus-first
  window still won and the result stayed 82/83. The remaining gap is the
  target-via/lane placement against the U1 left pad column described above;
  order-only changes cannot free the F.Cu side rows while the bus vias stay
  in the left cluster. Follow-up field experiments from the same attempt:
  with the early links limited to local side links (`VCC`, `P3`, `P4`,
  `B_LIGHT`, `LED_2`, `B_MODE`, `IR`) and `PreferFront`, every early link
  routes but the guided members still fail (`SEG11`, `SEG13`, `COM2`, `SEG6`,
  `SEG8`); forcing `StrictFront` makes `B_LIGHT` unroutable in every variant.
  With `PreferFront` some early links use vias/B.Cu near the bus channel, and
  the members' facing-row lanes/target vias of the left-column targets sit in
  the side-pin corridor. A side-escape-aware planner has to constrain the side
  links to the left corridor (allowing vias) *and* move the crossing group's
  left-column targets (`SEG2`-`SEG9`, `SEG1`) to wrap-style target slots at
  the U1 left pad column, which is the same target-via/lane placement change
  identified above. Seventh attempt (2026-12-31, reverted): reserved the
  planned bus guides (lane polylines and via-guide slots) as copper while
  routing the early side links first so they could not cut through the bus
  channel on a via; with `PreferFront` the early links still fail (`B_LIGHT`
  has no route in any variant once the preceding `VCC`/`P3`/`P4` early routes
  are placed around the reserved guides), and the bus-first window wins as
  before (82/83). Conclusion after eleven reverted attempts: order, window
  and layer-bias changes around the current guide plan cannot close `/P3`;
  the planner has to place the crossing group's left-column/bottom targets
  and their target vias against the U1 left pad column (wrap-style) before
  any repair window is tried.
- Planned escape-via field (2026-12-30/31, attempted and reverted):
  pre-placing a pad-to-via stub for every back-preferred bus pin (source
  side, both sides, and reference-style lane-staggered rows) reduced `0496`
  to 72-74/83. The reference layout places 0.5 mm-pitch entry vias beside the
  QFN, but the router's conservative trace map (one grid pitch of buffer) and
  DFM hole spacing make those via rows seal the narrow channel and the
  corridor beside the QFN instead of opening a B.Cu lane; the reference
  margins (about 0.48 mm trace-to-via) are below the router's 0.52 mm at the
  base grid and around 0.496 mm only on the 14 um refinement. A second attempt
  on 2026-12-31 pre-placed only the ring-component entry vias (and then both
  ends), using the improved row planner: at 14 um it reproduced the reference
  rows (`U2` vias at y=92.07 under the pads, `U1` top entries at y=93.22 with
  x=54.07..55.93, left-column entries alternating x=52.31/52.72, 25 of 26
  vias placed) and still gave 74-76/83. Pre-placed rows and stubs consume the
  channel and corridor that the search otherwise threads better on its own.
  Leave a joint lane/via-field planner as a future research direction.
- Dense-bus plateau exploration (2026-12-31, all reverted; scratch runs lost
  when `/tmp` was cleaned, only completed observations are recorded): `0496`
  stays at 80/83 across parameter, order and repair variants of the shipped
  near/far + bus-first feature. First-round bus order: length ascending 80
  (default), front-first 79, target-coordinate 78, back-first 75, descending
  length 77, source x 76, reverse source x 78; per-round order cycling 77-78.
  Retrying failed connections with flipped or cleared bias: 77 (76 with
  target order). Cost sweep: history step 5/15/20/40 and band 4/8/12/16 all 77,
  foreign-net penalty 100 78 and 400 80, via cost 60 77 and 100 80, pass
  limits disabled 80, `keep_best_pass` 80, eight rounds 80, stagnation off 80.
  Layer penalties: pad 3/4/6/8 and front 2/3 gave 76-78. A post-round corridor
  repair (ranked rip-up prefixes 1-12 within 4-6 mm, original/flipped/cleared
  bias) stayed at 80. Pad-escape neckdown widths 170/160/152.4 um ran past
  30 min and were stopped. Grid variants: adaptive divisor 3 and 5 both 80
  (same three open), a 5M per-layer cell cap (13 um refinement) 77. The three
  open connections are consistently `/LCD_COM3`, `/LCD_SEG11` and
  `/LCD_SEG7` whenever the result is 80; other variants shift the failure set
  but never exceed 80. This looks like a search-architecture plateau: more
  parameter tuning is unlikely to close the last three. A different search
  (multi-commodity negotiation with per-connection via fields, or a structured
  dense-bus pre-router that plans lanes and vias jointly) is the next
  direction. The local window repair above later broke this plateau to 81/83,
  and the structured dense-bus repair entry above then reached 82/83. D3-C*
  placement was rerun with the structured repair; see that entry.
- Structural router exploration (2026-12-30): conflict-directed negotiation
  history (soft-path cells plus blocking-route cells instead of the straight
  bounding band) gave 75/83 (conflict cells only) or 76/83 (both) at four
  rounds versus 77/83 for the band history; with eight rounds and no
  stagnation limit it reached 78/83. Using the 460:300 via instead of 600:400
  for the `Default_v2` VCC/GND class gave 78/83 (control) and 79/83 (right
  cluster +500) under the new history, but 75/83 and 78/83 under the old band
  history, so that effect is mostly search-path noise. All reverted. The
  dense-bus trunk-layer preference explored here is now the implemented
  feature above; remaining ideas are bus lane spacing, a planned QFN escape
  via field (see the failed attempt above) and Pathfinder-style negotiation.
  The crossing-gated variant differs from the broad-gate experiment: broad
  gating (any dense pair) changed 38/99 D3-A boards, while crossing gating
  alone changes only 3 (4 with the window repair's `0098`).
### Deferred and closed backlog

These items are not currently planned; the related issues are closed as not
planned. Reopen or file new issues if priorities change.

- Agent product M1/M2/M3 are not currently planned: epic #60 and follow-ups
  #52–#59/#62 were closed as not planned after M0 merged in #63. Reopen or
  file new issues if route-plan refinement, hosted quotas/hardening, agent
  evaluation/SDK, licensing review or engine R&D resumes.
- Post-route `review` with a clean `route_result` on a high-static-risk board
  still returns `route_with_tuning` because static risk precedence is checked
  before route assessment. M0 docs/instructions tell callers to use
  `route_summary.assessment == "clean"` and not reroute solely on the decision;
  issue #62 records the limitation (closed as not planned for now; no
  reroute-suppression change is currently planned).

## Session commands

```bash
just check
cargo run -- -de tests/fixtures/two_pin.dsn \
  -do /tmp/two_pin.ses -drc /tmp/two_pin.drc.json
cargo run -- profile -de tests/fixtures/two_pin.dsn
cargo test
cargo test --no-default-features
```

Release work uses `just tag-check` and `just tag`; see
[release](docs/release.md). Benchmark work uses the commands in
[bench/pcbworld](bench/pcbworld/README.md) and the method in
[benchmarks](docs/benchmarks.md).
