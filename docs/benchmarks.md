# Benchmarks and performance

> English | [简体中文](benchmarks.zh.md)

This page records measured results. The router design is in
[Router architecture](router.md), and the harness commands are in
[bench/pcbworld/README.md](../bench/pcbworld/README.md). For the mechanisms
behind the numbers, see [Performance notes](performance-notes.md).

## PCBWorld-Bench

Local runs cover all four PCBWorld-Bench splits used in this comparison: D2
(128 synthetic two-layer boards, official `generate_2layer_v2` task
parameters, seed 9999), D3-A (all 99 small real `PCBench` boards), D3-B (all
10 medium real `PCBench` boards) and D3-C (the fixed 10-board `hard.test`
subset of `d3.json`). Boards were generated or preprocessed with the official
chain. Split membership matches the official lists (D2 is the 128-board
`d2a.json` test split; D3-A is the 99-board easy list and D3-B the 10-board
medium list in `d3.json`; D3-C is the 10-board `hard.test` list, the same set
PCBRouteAgent evaluates). D3-C here means that 10-board subset, not PCBWorld's
full 292-board D3-C split (2-8 layers), whose published numbers are reported
separately below. Three D3-A boards (`kitspace_sop8breakout` and the two
`rufs*` boards) had duplicate `Edge.Cuts` segments and were repaired with the
helper in `bench/pcbworld/`. A fourth source board
(`firefly-jar_solar_lamp`) also carries one duplicate primitive but was left
unchanged. These edits only remove duplicate primitives, not geometry.

Each board was routed from its DSN with the matching unrouted `.kicad_pcb` and
`.kicad_pro` supplements under default router settings: the `45_degree` angle
rule, the strict via DFM defaults (`via_in_pad` and `via_touching_pad` off,
250 um hole clearances), optimizer, four negotiation rounds, automatic grid
refinement, 20 logical CPUs, and the default auto GPU obstacle-map policy with
CPU fallback, plus the automatic pad-escape neckdown retry for any board left
with unrouted connections. The SES was converted with PCBWorld's
`ses_to_kicadpcb.py` and scored with the stock KiCad 9.0.8 AppImage. Clean Pass
means every connection is routed and no error-level DRC violation remains.
Routability is the routed share of required connections. Potential gain uses
the paper-era `drc_dense_promoted` reward and the independent equivalent scorer
in `bench/pcbworld/score.py`.

**Current 0.4.0 result:** all four splits are 100% Clean Pass — D2 128/128,
D3-A 99/99, D3-B 10/10 and D3-C 10/10 — with zero error-level KiCad DRC
records. The table immediately below is the v0.2.5 baseline kept for
comparison; the 0.4.0 runs, including the D3-C per-board split and the D3-C*
placement rerun, follow in later sections. The unreleased opt-in stages keep
these defaults; their combined base and D* validation is in [Combined
validation after the opt-in feature set](#combined-validation-after-the-opt-in-feature-set).
The unreleased Phase 3 defaults (GPU search auto, portfolio auto, SES
verification auto, repair oscillation/order-repeat) promote the best-validated
configurations; their full base and D* validation is in [Phase 3 integrated
defaults](#phase-3-integrated-defaults-pr-85).
The unreleased Phase 3 defaults (GPU search auto, portfolio auto, SES
verification auto, repair oscillation/order-repeat) promote the best-validated
configurations; their full base and D* validation is in [Phase 3 integrated
defaults](#phase-3-integrated-defaults-pr-85).

| Split | Boards | Clean Pass | Unconn. | DRV | Routability | Pot. | Mean WL | Mean vias | Mean time |
|-------|--------|------------|---------|-----|-------------|------|---------|-----------|-----------|
| D2, synthetic | 128 | 128/128 (100%) | 0 | 0 | 1.000 | 17.25 | 342.0 mm | 3.77 | 1.34 s |
| D3-A, real | 99 | 99/99 (100%) | 0 | 0 | 1.000 | 23.73 | 121.9 mm | 2.89 | 1.00 s |
| D3-B, real | 10 | 10/10 (100%) | 0 | 0 | 1.000 | 66.05 | 435.1 mm | 16.4 | 2.93 s |
| D3-C, real (10-board subset) | 10 | 9/10 (90%) | 6 | 0 | 0.993 | 158.38 | 1122.0 mm | 77.7 | 124.8 s |

`Unconn.` is the number of required connections still open; `DRV` counts
error-level KiCad DRC records excluding missing-connection records (the
scorer's combined `drc_errors` field counts both, so `drc_errors` is 6 for
D3-C). All 237 D2/D3-A/D3-B boards route every connection with zero
error-level KiCad DRC records; D3-C has one non-clean board with the
breakdown below. This table is the v0.2.5 baseline (main after issues #40-#48; `Cargo.toml`
was 0.2.5 at the rerun). v0.3.0 did not change routing defaults or SES
geometry, so it also describes v0.3.0; the v0.4.0 dense-bus changes and the
current D3-C 10/10 result are recorded in the later sections.
The post-release defect-fix regression on the D* baseline (see below) keeps
every Clean Pass, DRC and unconnected count unchanged; D2* geometry is
identical, D3-A*/D3-B* change mean wirelength slightly, and D3-C* trades
longer copper and more vias for much lower wall time on the long boards.
D2/D3-A/D3-B remain at 100% Clean Pass with unchanged split potentials and
routability; the dense-component routing order, local clearance import and
via-geometry margin moved their mean wirelength/via/time values slightly (see
the table), and D3-C is new. The formerly trapped-pad D3-A board
`0024_memsarray_mems_modules` is resolved by the automatic pad-escape neckdown
retry under the strict default via rules; no `via_in_pad` opt-in is needed.
The harness and exact reproduction commands are in
[`bench/pcbworld/README.md`](../bench/pcbworld/README.md).

### D3-C (10-board subset) results

| Board | CP | Pot. | Rout. | Unconn. | DRV | WL (mm) | Vias | Time (s) | Notes |
|-------|----|-----:|------:|--------:|----:|--------:|-----:|---------:|-------|
| 0400_laptimer58_Chickadee | yes | 109.38 | 1.000 | 0 | 0 | 664.7 | 71 | 5.1 | 1 round, 2 passes |
| 0423_induction-hob_temperature-sender | yes | 118.29 | 1.000 | 0 | 0 | 518.6 | 50 | 1.5 | 1 round, 1 pass |
| 0448_uedaino_uedaino | yes | 131.44 | 1.000 | 0 | 0 | 1318.7 | 83 | 2.2 | 1 round, 2 passes |
| 0473_data-manager_data-manager | yes | 129.73 | 1.000 | 0 | 0 | 986.7 | 81 | 309.2 | retry, refinement accepted, 3 rounds; pad-escape neckdown left 193 reduced-width traces |
| 0496_kitspace_f-91w | no | 106.03 | 0.928 | 6 | 0 | 561.4 | 79 | 571.4 | retry, 1 of 2 refinements accepted, 4 rounds; 6 unrouted under the 45-degree rule; neckdown retry did not improve |
| 0520_RGBMatrixPanelCPLD-PhotonBackpack_RGBMatrixPanel_CPLD_negative | yes | 118.68 | 1.000 | 0 | 0 | 987.7 | 55 | 3.2 | 1 round, 1 pass |
| 0546_ozinverter_ozinverterkicad | yes | 190.04 | 1.000 | 0 | 0 | 1852.8 | 11 | 5.6 | retry; refinement skipped; 3 rounds |
| 0571_Brushless_ESC_Brushless_ESC | yes | 213.24 | 1.000 | 0 | 0 | 1028.7 | 126 | 21.7 | 3 rounds; all connections routed |
| 0599_RGBMatrixPanelCPLD-PhotonBackpack_RGBMatrixPanel_CPLD | yes | 184.20 | 1.000 | 0 | 0 | 1421.3 | 102 | 315.6 | 1 round, 2 passes; pad-escape neckdown left 5 reduced-width traces |
| 0626_TOBS_HybridChargeController | yes | 282.72 | 1.000 | 0 | 0 | 1879.8 | 119 | 12.8 | 2 rounds |

Notes: `retry` = same-grid sequential retry was used; `refinement` = automatic
finer-grid refinement attempt (accepted only where stated); `neckdown N` = the
completed route still had unrouted connections, the automatic pad-escape retry
re-routed affected classes at 90% width, and N traces kept a reduced width
after legal widening; `rounds` = negotiation rounds used. Three boards (0473,
0496, 0546) used the sequential retry; refinement was attempted on those three
and accepted on 0473 (one level) and 0496 (one of two levels) while 0546
skipped its only level; the other seven boards used neither. The pad-escape
neckdown fallback improved 0473 (193 reduced traces) and 0599 (5 reduced
traces); on 0496 it ran but did not beat the 77/83 result. All boards used GPU
obstacle maps (the `gpu:` log line reports 1-26 maps per board); a CPU-fallback
run would give different wall times.

The only D3-C failure is:

- **0496_kitspace_f-91w** left 6 of 83 connections unrouted (Rout. 0.928) after
  four rounds, one sequential retry and two refinement attempts (one accepted),
  with no non-unconnected DRC error; the board has 61 nets and 163 pads and
  took 571.4 s.

For context, PCBRouteAgent (Opus 5.5) passes 4/10 of this subset, Freerouting
3/10, the evaluated RL/PCBWorld-Haiku baselines 0/10, and the reference layouts
9/10; self-reported post-PCBWorld runs appear in the cross-protocol table below.
The v0.2.5 baseline's 9/10 local result matched the local reference layouts
(9/10) and the 90% TraceMaker self-report and was above the 80% fluxpcb
self-report and the paper-era methods on this subset; the 0.4.0 run reaches
10/10 (see Nested facing-row fan below). The 10-board subset's mean wirelength
(1122.0 mm) and via count (77.7) are not comparable with the 292-board full
D3-C split.

### D* placement-search validation

The D* splits pin key immovable parts so the opt-in placement
micro-adjustment can be validated without changing the macro placement plan.
`bench/pcbworld/prepare_d_star.py` copies the base splits and adds only
placement locks (DSN `(lock_type position)` and KiCad `(locked yes)`):
D2* fixes one deterministic anchor per net because its synthetic boards
contain only single-pad `SamplePad` footprints; D3-A*/D3-B*/D3-C* fix
mechanical, interface and module parts by reference prefix or footprint
keyword and every part with at least 40 pins. Counts are D2* 128 boards /
654 fixed / 1096 movable, D3-A* 99 / 400 / 438, D3-B* 10 / 92 / 109 and
D3-C* 10 / 128 / 385. Fifteen D3-A* boards and one D3-B* board have no
movable part and act as controls; one D3-A* board has no fixed part.
Reproduction, exact rules and the zero-component lists are in
[bench/pcbworld](../bench/pcbworld/README.md#d-placement-search-validation).

Baseline D2*/D3-A*/D3-B* rows run the D* DSN/PCB with placement search
disabled; the D3-C* baseline reuses the default D3-C run because the added
locks do not change routing or KiCad DRC. Search rows use the same router
defaults plus `--placement` (search defaults:
`radius_um=200`, `step_um=100`, `max_candidates=8`, `max_rounds=2`,
translations only, `max_movable_pins=40`, `evaluation=quick`). Both use stock
KiCad 9.0.8 and the paper-era reward. D3-C* heavy boards were split across
three concurrent harness invocations with identical settings and merged for
wall-clock time in the 0.4.0 run. The rows below were refreshed with the
multi-pin attach binary; the D3-C* `0496` row is the 0.4.0 placement row
because its routing is gated pin-only and identical (same SES apart from
`host_version`). The combined validation section below refreshes these search
rows for the current main; only `board_00090` (+0.075 mm) and `0473` (-8.52%)
differ.

| Split | Boards | Fixed | Baseline CP | Search CP | Mean WL baseline → search | Mean vias baseline → search | Fallbacks | Moved boards | Mean time baseline → search |
|-------|-------:|------:|------------:|----------:|---------------------------:|----------------------------:|----------:|-------------:|----------------------------:|
| D2* | 128 | 654 | 128/128 | 128/128 | 342.157 → 341.571 mm | 3.727 → 3.648 | 2 | 126 | 1.37 → 7.29 s |
| D3-A* | 99 | 400 | 99/99 | 99/99 | 121.011 → 120.219 mm | 2.687 → 2.556 | 10 | 70 | 1.16 → 4.43 s |
| D3-B* | 10 | 92 | 10/10 | 10/10 | 425.832 → 423.831 mm | 15.500 → 15.800 | 2 | 7 | 5.34 → 37.12 s |
| D3-C* | 10 | 128 | 10/10 | 10/10 | 1147.995 → 1137.689 mm | 78.800 → 78.300 | 4 | 6 | 106.96 → 312.83 s |

All four splits kept their Clean Pass counts (D2* 128/128, D3-A* 99/99, D3-B*
10/10, D3-C* 10/10), zero error-level KiCad DRC records and zero unconnected
connections; split potential/routability stayed unchanged. Across the 247
boards, fixed/locked components were never moved, every displacement was at
most 200 µm, all accepted moves were translations (no rotation or side
change), and at most two components moved per board; no validation constraint
or fixed-set violation was found. The search moved 126 D2* boards (252
components; 2 fallbacks), 70 D3-A* boards (125 components; 10 fallbacks), 7
D3-B* boards (13 components; 2 fallbacks) and 6 D3-C* boards (12 components;
4 fallbacks). D3-B* trades 0.3 more vias per board for 2.0 mm less wirelength;
the other splits move both measures down. The D3-C* `0496` row is the 0.4.0
placement row: the wide-crossing-bus gate makes its base routing identical
(same SES apart from `host_version` and the same 1,327,860,928 nodes), so its
placement trials are unchanged; the other nine D3-C* boards were rerun in
parallel. Placement search is disabled by default, so the default base results
above are unchanged. Its wall-time overhead is material on dense boards
(D3-C* mean 312.8 s versus 106.96 s base; `0496` 2094 s including placement
trials); `max_candidates`, `max_rounds` and `time_budget_ms` bound that search
cost.

A post-0.3.0 defect-fix regression on branch
`fix/schema2pcb-clearance-defects` (class-local `smd_smd`, exact-boundary
clearance, board-edge blocking, crowded-pad half-pitch halos, passable pin
cells and via target-layer trace checks) reran the D* baseline rows with the
same harness and KiCad 9.0.8. Clean Pass, error-level DRC and unconnected
counts were unchanged everywhere: D2* 128/128, D3-A* 99/99, D3-B* 10/10 and
D3-C* 9/10 (`0496` still 77/83 with 6 unconnected/DRC). D2* wirelength and via
counts were identical (342.029 mm, 3.766 vias). D3-A* moved mean wirelength
from 121.914 to 121.852 mm and mean vias from 2.889 to 2.899; 11 boards changed
in wirelength/via counts (e.g. `0077` 49.058 -> 49.145 mm, `0081` -4.95 mm,
`0092` +3.02 mm) and `0043` changed in track count only. D3-B* moved mean
wirelength from 435.123 to 430.600 mm and
mean vias from 16.400 to 16.500 (`0006` -45.28 mm/+1 via, `0005` +0.05 mm;
`0009` changed in track count only).
D3-C* moved mean wirelength from 1122.047 to 1179.086 mm and mean vias from
77.700 to 83.200 while mean wall time fell from 124.8 to 84.4 s: `0473` now
routes 92/92 at the base 50 um grid in 5.7 s instead of 309 s with refinement
and 193 reduced-width escapes, and `0599` falls from 315.6 to 23.2 s, while
`0496` takes 762 s instead of 571 s. The benchmark reward config has zero
wirelength/via penalties, so `potential_gain` and the reported Clean
Pass/DRC outcome are unchanged; the coarse-grid win trades longer D3-C copper
and more vias for much lower wall time on the long boards.

### Full base-split regression on the fix branch

The complete four-split PCBWorld benchmark (all 247 base-split boards, not D*)
was rerun from branch head `b7ba9fa` with the same harness and KiCad 9.0.8.
Obstacle-map rasterization fell back to CPU because the container had no GPU
adapter, and the D2/D3-A/D3-B run overlapped the D3-C run; wall times are
therefore not comparable to the GPU rows above. Clean Pass, error-level DRC
and unconnected totals matched the post-fix expectation exactly:

| Split | Boards | Clean Pass | Unconn. | DRV | Routability | Pot. | Mean WL | Mean vias | Mean time |
|-------|-------:|------------|--------:|----:|-------------|------|---------|-----------|-----------|
| D2, synthetic | 128 | 128/128 (100%) | 0 | 0 | 1.000 | 17.25 | 342.029 mm | 3.766 | 1.25 s |
| D3-A, real | 99 | 99/99 (100%) | 0 | 0 | 1.000 | 23.73 | 121.852 mm | 2.899 | 0.94 s |
| D3-B, real | 10 | 10/10 (100%) | 0 | 0 | 1.000 | 66.05 | 430.600 mm | 16.5 | 3.27 s |
| D3-C, real (10-board subset) | 10 | 9/10 (90%) | 6 | 0 | 0.993 | 158.38 | 1179.086 mm | 83.2 | 85.9 s |

The D2 rows are field-identical to the pre-fix baseline (`reference/pcbworld_data_d_star/rurouting_results_d2_baseline`).
The D3-A rows are field-identical to the immediate parent commit `0c32739`
(0 differences across 99 boards); compared with the pre-fix D* baseline they
match the post-fix changes above. `0496` is still the only non-clean board
(77/83, 6 unconnected and 6 DRC records); `0473` routes 92/92 in 6.1 s,
`0599` routes 141/141 in 23.1 s, and `0496` took 777 s under the CPU/concurrent
run. A D* D3-A spot check (`current_dstar_d3a`) gave the same 121.852 mm and
2.899 vias as the base run; the D* placement-search runs were not repeated
because placement search is disabled by default and unchanged.

### Dense-bus layer planning

This section records the v0.3.0-era layer-planning run; the structured repair
and nested fan below supersede its `0496` result. The automatic layer planner,
routing order and local window repair for
dense-component buses (see
[Router algorithm](router.md#routing-algorithm)) were validated with the same
harness and a full 247-board base-split rerun into the
`rurouting_results_window2_*` result directories. The D2/D3-A/D3-B run again
overlapped the D3-C run on CPU rasterization, so wall times are indicative
only. 241 of 247 boards are field-identical to the fix-branch run above, and
Clean Pass, unconnected and DRV counts are unchanged on every split except
`0496`:

| Split | Boards | Clean Pass | Unconn. | DRV | Routability | Pot. | Mean WL | Mean vias | Mean time |
|-------|-------:|------------|--------:|----:|-------------|------|---------|-----------|-----------|
| D2, synthetic | 128 | 128/128 (100%) | 0 | 0 | 1.000 | 17.25 | 342.029 mm | 3.766 | 1.36 s |
| D3-A, real | 99 | 99/99 (100%) | 0 | 0 | 1.000 | 23.73 | 121.806 mm | 2.949 | 1.14 s |
| D3-B, real | 10 | 10/10 (100%) | 0 | 0 | 1.000 | 66.05 | 430.600 mm | 16.5 | 5.19 s |
| D3-C, real (10-board subset) | 10 | 9/10 (90%) | 2 | 0 | 0.998 | 159.15 | 1173.669 mm | 82.5 | 98.3 s |

D2 and D3-B change no field. Four D3-A boards change wirelength/via counts
with Clean Pass unchanged: `0033` routes 9/9 in 81.100 mm with 2 vias instead
of 103.782 mm with 0 vias, `0048` routes 13/13 in 96.870 mm with 6 vias
instead of 77.647 mm with 8 vias, `0049` routes 13/13 in 74.926 mm with 10
vias instead of 74.497 mm with 7 vias, and `0098` routes 24/24 in 76.804 mm
with 6 vias instead of 78.307 mm with 4 vias. On D3-C only `0496` and `0546`
change: `0496` routes 81/83 instead of 77/83, with unconnected records falling
from 6 to 2, at 627.9 mm and 82 vias instead of 640.5 mm and 94 vias; the two
remaining connections are `/LCD_COM3` and `/LCD_SEG7`. `0546` routes 144/144
in 1811.3 mm with 16 vias instead of 1852.8 mm with 11 vias. `0496` took
876 s under the concurrent CPU run. The D* placement-search runs were not
repeated because placement search is disabled by default and unchanged.

### Structured dense-bus lane repair

This section records the 82/83 state before the nested facing-row fan; the next
section closes the last board. When the negotiation rounds and the local
window repair still leave at most two
connections open on a board with a crossing dense bus, the router re-plans the
bus as a unit on ordered lane guides (see
[Router algorithm](router.md#routing-algorithm)): pad-layer front lanes,
opposite-layer trunk lanes and wrap fans with staggered entry-via slots,
routed in lane order with strict layer locks. Foreign routes that still clear
the new bus keep their exact copper, the displaced connections are re-routed
around it, and any that still fail are recovered first with the committed bus
links protected and then by an unprotected re-negotiation; the repair commits
only when the board ends with fewer open connections, is tracked as
`dense_bus_recovered`, and keeps the finer-grid refinement path.

A full 247-board base-split rerun (`rurouting_results_busfix_d2`,
`rurouting_results_busfix_d3a`, `rurouting_results_busfix_d3b`,
`rurouting_results_busfix_d3c`) used the same harness and KiCad 9.0.8. The
D2/D3-A/D3-B run again overlapped the D3-C and D3-C* runs on CPU rasterization,
so wall times are indicative only. Against the previous dense-bus run
(`window2_*`), 245 of 247 boards are field-identical, there are no Clean Pass,
unconnected or DRC regressions, and the only metric change is `0496`:

| Split | Boards | Clean Pass | Unconn. | DRV | Routability | Pot. | Mean WL | Mean vias | Mean time |
|-------|-------:|------------|--------:|----:|-------------|------|---------|-----------|-----------|
| D2, synthetic | 128 | 128/128 (100%) | 0 | 0 | 1.000 | 17.25 | 342.029 mm | 3.766 | 1.47 s |
| D3-A, real | 99 | 99/99 (100%) | 0 | 0 | 1.000 | 23.73 | 121.806 mm | 2.949 | 1.23 s |
| D3-B, real | 10 | 10/10 (100%) | 0 | 0 | 1.000 | 66.05 | 430.600 mm | 16.5 | 4.59 s |
| D3-C, real (10-board subset) | 10 | 9/10 (90%) | 1 | 0 | 0.999 | 159.37 | 1172.107 mm | 82.1 | 106.8 s |

The D2 row is field-identical to `rurouting_results_window2_d2` and the D3-B
row to `rurouting_results_window2_d3b`. D3-A is field-identical on 98 of 99
boards; `0024` only changes SES track segmentation (track_count 643 -> 59;
wirelength 22.121427 -> 22.121491 mm; vias and Clean Pass unchanged) because
non-optimizer copper paths now drop collinear vertices. On D3-C, nine boards
are field-identical and `0496` routes 82/83 instead of 81/83: unconnected and
DRC records fall from 2 to 1 (the remaining record is the missing connection,
so there is no error-level non-connectivity DRC), wirelength falls from 627.864
to 612.244 mm, vias from 82 to 78, and track_count rises from 411 to 476. The
closed connections are `/LCD_COM3` and `/LCD_SEG7`; the repair moves
`/Net-(C1-Pad1)` and `/LCD_SEG13` to longer paths and displaces `/P3`, which
remains the single open connection (U1-19 to P3-1). Its pin sits in a pocket
sealed by the U1 pad row and exposed pad, the bus entry-via rows, the
`/Net-(P4-Pad1)` pad-layer diagonal and `/B_LIGHT`; any pad-layer escape must
cross the U2 pad/source-via row through the narrow left band already occupied
by `/Net-(P4-Pad1)`, `/B_LIGHT`, `/LED_2`, `/B_MODE`, `/Net-(P10-Pad1)`,
`/Net-(C1-Pad1)` and `/LCD_SEG13`. Closing it needs a coordinated re-route of
that left-corridor cluster; the `0496` netlist remains routable under the
default 45-degree and via rules, so the remaining gap is search quality rather
than a physical or rule limit. A standalone default harness run on `0496`
gives the same 82/83, 612.244 mm, 78 vias and 476 tracks in 989 s at the
140 um refined grid (2 refinements accepted, 1 sequential retry); its single
unconnected record is `/P3` and there is no non-connectivity DRC.

The D3-C* placement-search rerun (`rurouting_results_busfix_d3c_placement`, merged
from concurrent identical-settings parts) keeps Clean Pass at 9/10 against the
recorded baseline (`rurouting_results_d3c_placement`): `0496` routes 82/83
instead of 77/83 and unconnected/DRC records fall from 6 to 1; mean wirelength
moves from 1116.655 to 1158.974 mm, mean vias from 77.700 to 81.900 and mean
wall time from 664.5 to 346.6 s. The `0496` placement search moved no
components and fell back to its baseline route, now the same 82/83, 612.244 mm
and 78 vias as the default run (2191 s including placement trials). All ten
boards keep their Clean Pass outcome; 12 components moved across the split, all
translations of at most 200 um, and fixed/locked parts never moved. Three
boards are field-identical to the recorded baseline (`0423`, `0448`, `0571`)
and seven differ (the `0496` route above, plus wirelength, via, track or
placement changes on `0400`, `0473`, `0520`, `0546`, `0599`, `0626`) because
the branch's routing defaults changed after that baseline was recorded (the
coarse-grid/defect-fix batch and dense-bus planning/order/window); compared
with the current branch's default D3-C run, the placement search improves
wirelength on six boards (`0400`, `0423`, `0473`, `0520`, `0546`, `0599`) and
falls back to the default route on four (`0448`, `0496`, `0571`, `0626`). The
D3-C* parts overlapped the 247-board run and each other, so their wall times
are indicative only; placement search is disabled by default.

### Nested facing-row fan

The lane planner now also packs the four facing-row back links of a dense
corridor as a nested fan (see
[Router algorithm](router.md#routing-algorithm)): the outer source via drops
onto its lane row, the innermost source via moves into the target row at the
previous source column, and the middle lanes dip under the source-via row and
the previous dip before settling on their lane. The fan removes the source-via
fence that previously sealed the corridor beside the package, so the protected
recovery can route the side pins and the opposite-side links that used that
corridor. The 247-board base-split rerun (`rurouting_results_fan_d2`,
`rurouting_results_fan_d3a`, `rurouting_results_fan_d3b`,
`rurouting_results_fan_d3c`) used the same harness and KiCad 9.0.8 with CPU
obstacle-map rasterization (the GPU adapter was unavailable in the container);
wall times are indicative only. Against the previous dense-bus run
(`busfix_*`), 246 of 247 boards are field-identical,
there are no Clean Pass, unconnected or DRC regressions, and only `0496`
changes:

| Split | Boards | Clean Pass | Unconn. | DRV | Routability | Pot. | Mean WL | Mean vias | Mean time |
|-------|-------:|------------|--------:|----:|-------------|------|---------|-----------|-----------|
| D2, synthetic | 128 | 128/128 (100%) | 0 | 0 | 1.000 | 17.25 | 342.029 mm | 3.766 | 1.29 s |
| D3-A, real | 99 | 99/99 (100%) | 0 | 0 | 1.000 | 23.73 | 121.806 mm | 2.949 | 1.05 s |
| D3-B, real | 10 | 10/10 (100%) | 0 | 0 | 1.000 | 66.05 | 430.600 mm | 16.5 | 3.89 s |
| D3-C, real (10-board subset) | 10 | 10/10 (100%) | 0 | 0 | 1.000 | 160.05 | 1173.994 mm | 83.3 | 101.3 s |

D2, D3-A and D3-B are field-identical to the `busfix_*` run. On D3-C, nine
boards are field-identical and `0496` routes 83/83 instead of 82/83:
unconnected and DRC records fall from 1 to 0, wirelength rises from 612.244
to 631.113 mm, vias from 78 to 90, and track_count from 476 to 526. The final
layout routes `/Net-(C1-Pad1)` directly under the QFN on B.Cu and moves
`/P3` and `/Net-(P4-Pad1)` to the left corridor with vias; `/LCD_COM3` and
`/LCD_SEG7` stay closed. A standalone default harness run on `0496`
(`root0496/run_fanonly`) gives the same 83/83, 631.113 mm, 90 vias and 526
tracks in 914 s at the 140 um refined grid (2 refinements accepted, 1
sequential retry), with no unconnected connection and no error-level DRC. The
explicit 14 um run gives the same SES geometry in 9m23s.

The D3-C* placement-search rerun (`rurouting_results_fan_d3c_placement`,
merged from concurrent identical-settings parts) reaches 10/10 Clean Pass, up
from 9/10 in `rurouting_results_busfix_d3c_placement`: only `0496` changes
(83/83 instead of 82/83; unconnected/DRC 1 -> 0; 612.244 -> 631.113 mm; 78 ->
90 vias; 476 -> 526 tracks), and the other nine boards are field-identical.
Mean wirelength moves from 1158.974 to 1160.861 mm, mean vias from 81.900 to
83.100, and mean wall time from 346.6 to 341.9 s (`0496` 2191 -> 2094 s
including placement trials). 12 components moved across the split, all
translations of at most 200 um, fixed parts never moved, and four boards
(including `0496`) fell back to their baseline placement. Against the recorded
pre-branch baseline (`rurouting_results_d3c_placement`), 10/10 compares with
9/10: mean wirelength 1116.655 -> 1160.861 mm, mean vias 77.700 -> 83.100,
mean wall time 664.5 -> 341.9 s; three boards stay field-identical (`0423`,
`0448`, `0571`) and seven differ because the branch's routing defaults changed
after that baseline (the coarse-grid/defect-fix batch and dense-bus
planning/order/window). Placement search is disabled by default. The D3-C*
parts overlapped the 247-board run and each other, so wall times are
indicative only.

### Multi-pin attach

Main-round A* searches for spanning-tree connections of multi-pin nets now
include the pad cells of every pin in the connection's current connected
component as sources (see [Router algorithm](router.md#routing-algorithm)).
The extension is disabled for guided dense-bus links, in the last-mile window
and dense-bus repairs, and on boards whose crossing dense bus has at least
eight crossing links. In the base 247 that excludes only `0033` and `0496`:
`0033` is attach-neutral and field-identical, and `0496` keeps its exact
0.4.0 routing (same 1,327,860,928 A* nodes; the SES differs only in the host
version string). The 247-board base rerun used the same harness and KiCad
9.0.8 with CPU obstacle-map rasterization and overlapped the D* runs, so wall
times are indicative only:

| Split | Boards | Clean Pass | Unconn. | DRV | Routability | Pot. | Mean WL | Mean vias | Mean time |
|-------|-------:|------------|--------:|----:|-------------|------|---------|-----------|-----------|
| D2, synthetic | 128 | 128/128 (100%) | 0 | 0 | 1.000 | 17.25 | 342.157 mm | 3.727 | 1.37 s |
| D3-A, real | 99 | 99/99 (100%) | 0 | 0 | 1.000 | 23.73 | 121.011 mm | 2.687 | 1.16 s |
| D3-B, real | 10 | 10/10 (100%) | 0 | 0 | 1.000 | 66.05 | 425.832 mm | 15.5 | 5.34 s |
| D3-C, real (10-board subset) | 10 | 10/10 (100%) | 0 | 0 | 1.000 | 160.05 | 1147.995 mm | 78.8 | 106.96 s |

Against the 0.4.0 rows (section above), mean wirelength/vias move from
342.029/3.766 to 342.157/3.727 (D2), 121.806/2.949 to 121.011/2.687 (D3-A),
430.600/16.5 to 425.832/15.5 (D3-B) and 1173.994/83.3 to 1147.995/78.8 (D3-C).
There are no Clean Pass, unconnected or error-level DRC regressions; 53 of the
247 boards change copper and 194 are field-identical (including `0033` and
`0496`). A* nodes fall 16.5% on D2 and rise 3.4% on D3-A, 30.9% on D3-B and
9.2% on the nine non-wide-bus D3-C boards; `0496` nodes are unchanged. The
D* placement rows below were rerun with the same binary; `0496` reuses the
0.4.0 D3-C* row because the wide-bus gate makes its routing identical.

### Copper-cell mid-trace attach (opt-in)

`--router.attach.copper` (MCP `copper_attach`, default false) extends the
multi-pin source set with passable grid cells inside routed same-net trace and
via copper of the connection's component; the dependency rules and board gates
are in [Router algorithm](router.md#routing-algorithm). It is not enabled by
default: the evaluated slice below improves wirelength slightly but raises vias
and fixture search work, and the full 247-board validation is still pending.

D3-B (all 10 boards, one flag-on harness run compared with the current-main
`finalmain_d3b` row; wall time overlapped other validation work and is
indicative only):

| Mode | Clean Pass | Unconn. | DRC | Mean WL | Mean vias | Mean time | A* nodes |
|------|------------|--------:|----:|---------|-----------|-----------|----------|
| current main (off) | 10/10 | 0 | 0 | 425.832 mm | 15.5 | 6.72 s | 75,980,807 |
| `--router.attach.copper=true` | 10/10 | 0 | 0 | 424.959 mm | 16.1 | 5.34 s | 76,739,499 |

All ten rows change copper; there are no Clean Pass, unconnected or DRC
regressions. Mean wirelength falls 0.872 mm (-0.20%) while mean vias rise 0.6
(+3.9%) and A* nodes rise 1.0%. Per board, wirelength moves from -7.24 mm
(`0007`) to +13.53 mm (`0009`); via changes are `0004` 18 -> 15, `0005`
10 -> 9, `0006` 10 -> 13, `0007` 2 -> 4, `0008` 18 -> 19, `0009` 48 -> 49
and `0010` 13 -> 16, with the other three boards unchanged. The mixed
wirelength/via result and the fixture overhead below are why the option stays
off by default; the lead runs the full base-247 and D* validation before any
default promotion.

Failure fixtures (direct CLI, same release binary, default options vs
`--router.attach.copper=true`):

| Fixture | Mode | Routed | Passes | A* nodes | DRC violations |
|---------|------|--------|-------:|----------|---------------:|
| `Issue508-SMD-routing-issue-demo` | main / off | 4/6 | 11 | 7,227,286 | 0 |
| `Issue508-SMD-routing-issue-demo` | copper on | 4/6 | 11 | 7,227,286 | 0 |
| `PCBench-retroreflectors-CONGFLOCK` | main / off | 5/10 | 12 | 182,088 | 9 |
| `PCBench-retroreflectors-CONGFLOCK` | copper on | 5/10 | 16 | 254,982 | 9 |
| `Issue558-dev-board` | main / off | 94/94 | 18 | 157,072,866 | 0 |
| `Issue558-dev-board` | copper on | 94/94 | 19 | 161,996,584 | 0 |

The SMD demo is unchanged; CONGFLOCK keeps the same routed count and the same
nine existing findings while taking four more passes and 40% more nodes;
Issue558 keeps 94/94 and zero DRC with one more pass and 3.1% more nodes
(119 s vs 113 s wall). A candidate binary with the flag off produced identical
routed counts, passes, node counts and DRC on all three fixtures; on D3-B
`0001`, `0002`, `0003` and `0005` its SES and DRC JSON were byte-identical to
main with the same passes and A* nodes.

### Present-congestion negotiation (opt-in, dense-bus gated)

`--router.autorouter.present_congestion` is experimental and default-off
(weight 8, load cap 16, history step 0). It is automatically gated off on
boards with a crossing dense-bus group (`present_congestion_dense_bus_gate`,
any `bus_group` link; 0033/0048/0049/0496 in the 247). Gated runs are
byte-identical to flag-off and report `present_congestion_gated: true`
(`present_congestion: false`, `effective_options.present_congestion: false`).
The flag-off baseline is `finalmain_*`/`finalbase_*`; validation jobs overlapped
on a loaded host, so wall times are indicative only.

Dense-bus gating (all four crossing-bus boards in the 247):

| Board | Crossing links | Gate | Flag-on result vs flag-off |
|---|---:|---|---|
| 0496 | 18 | yes | byte-identical SES, 901,444,922 A* nodes, 83/83 Clean Pass, 0 unconnected/DRC, 631.113378 mm / 90 vias / 526 tracks |
| 0033 | 8 | yes | byte-identical SES, 611,475 A* nodes, 9/9 clean |
| 0048 | 4 | yes | byte-identical SES, 8,972,745 A* nodes, 13/13 clean |
| 0049 | 4 | yes | byte-identical SES, 5,849,077 A* nodes, 13/13 clean |

Before the gate, `0496` regressed when the feature was active: flag-off was
83/83 Clean Pass, 631.113378 mm / 90 vias / 526 tracks; flag-on (weight 8,
history 10) was 79/83 with 4 unconnected and 4 DRC errors, 659.786795 mm / 93
vias / 432 tracks and 415,508 overuse deposits; `history_step=0` gave 82/83
(1 unconnected/DRC, 613.686241 mm / 84 vias / 511 tracks) and `weight=0`
reproduced 79/83 (417,078 deposits). Overuse history dominated; present cost
alone still lost one connection. The dense-bus gate now makes flag-on identical
to flag-off on `0496` and the other crossing-bus boards.

Full base-split evaluation with the pre-change default (history step 10): D2
128/128 field-identical (all 128 logs had 0 overuse deposits); D3-C 10/10, where
only `0473` (1276.900736 vs 1276.700736 mm, +0.2 mm) and `0626` (1870.562525 vs
1866.594253 mm, +3.97 mm, tracks 570 vs 571) differ and `0496` is gated
identical; the completed 32-board D3-A subset was SES-identical. The full D3-A
and D3-B harness queues were stopped under host load after the gate/P2 evidence
was sufficient.

`0626` present-only vs history matrix (same binary and harness):

| Config | WL mm | Vias | Tracks | A* nodes | Result |
|---|---:|---:|---:|---:|---|
| off | 1866.594253 | 118 | 571 | 32,699,175 | 210/210 clean |
| history 10 (old default) | 1870.562525 | 118 | 570 | 32,843,959 | 210/210 clean |
| present-only (new default) | 1866.594253 | 118 | 571 | 32,699,173 | identical to off |
| history-only (weight 0) | 1870.562525 | 118 | 570 | 32,843,959 | same as history 10 |
| present weight 20, history 0 | 1866.594253 | 118 | 571 | 32,699,170 | identical to off |
| history 4 | 1869.840342 | 118 | 568 | 32,779,589 | 210/210 clean |

Overuse history caused the only 247-visible geometry regression (`0626`);
present cost alone was neutral there. The default history step was therefore
lowered to 0 (present-only), with overuse feedback still available through
`--router.autorouter.present_congestion_history_step`.

Default present-only configuration, SES identity vs main:

| Slice | Boards checked | SES-identical | Notes |
|---|---:|---:|---|
| D2 sample | 16 | 16 | plus D2 full 128/128 identical with history 10 (0 deposits) |
| D3-A sample (incl. `0083`, gated `0033`/`0048`/`0049`) | 13 | 13 | gated boards report `present_congestion_gated: true` |
| D3-B all | 10 | 10 | |
| D3-C non-`0496` | 9 | 8 | only `0473` differs (+0.2 mm, 1 pass, 16,867,737 nodes); `0626` now identical |
| `0496` | 1 | 1 | gated; 83/83 Clean Pass |

Failure fixtures (direct CLI, KiCad 9.0.8; default present-only vs flag-off):

| Fixture | Flag-off | Flag-on (present-only) | History-10 note |
|---|---|---|---|
| `Issue508-SMD-routing-issue-demo` | 4/6, 0 DRC, 7,227,286 nodes, 2,316,592 WL units / 2 vias | 4/6, 0 DRC, identical SES/nodes/WL/vias | history 10: same copper, 3,199 deposits, 7,222,065 nodes |
| `PCBench-retroreflectors-CONGFLOCK` | 5/10, 9 DRC, 12 passes, 182,088 nodes, 25,400 WL units / 1 via | 5/10, 9 DRC, identical SES/nodes/WL/vias | history 10: same copper, 16 passes, 184,930 nodes, 10,577 deposits |
| `Issue558-dev-board` | 94/94, 0 DRC, 18 passes, 157,072,866 nodes, 9,142,039 WL units / 73 vias / 167 wires | 94/94, 0 DRC, 18 passes, 127,072,084 nodes (-19%), 9,760,193 WL units (+6.8%) / 78 vias / 172 wires | history 10: 128,436,402 nodes, 9,778,630 WL units / 79 vias / 173 wires |

`BGA_Escape_Test_HARD_v2` was not completed (host load; runs were capped and
stopped); other BGA fixtures were skipped under the same load. No fixture
improved its routed count; SMD/CONGFLOCK copper was unchanged, and Issue558
traded fewer A* nodes for more wirelength and vias.

`0473` weight sensitivity (why defaults are weight 8 and load cap 16):

| Config (flag-on unless noted) | Passes / rounds | A* nodes | WL / vias / tracks | Time |
|---|---:|---:|---|---|
| off | 1 / 1 | 16,807,361 | 1276.700736 / 100 / 419 | 6.36 s harness (6.37 direct) |
| weight 20, history 10 | 17 / 3 | 337,067,482 | 1237.891748 / 84 / 376 | 164.89 s |
| weight 20, history 0 | 19 / 4 | 375,516,401 | not scored; same optimizer weighted cost as above | 217 s direct |
| weight 0, history 10 | 1 / 1 | 16,807,361 | baseline geometry | about 6 s direct |
| weight 8, history 10 | 1 / 1 | 16,867,737 | 1276.900736 / 100 / 419 | 8.99 s harness (6.23 direct) |
| weight 8, history 0 (default) | 1 / 1 | 16,867,737 | 1276.900736 / 100 / 419 | about 6 s direct |
| weight 4, history 0 | 1 / 1 | 16,837,635 | baseline-like | 14 s direct |

Weight 20 in round-0 soft searches changed the soft path/rip set enough to
leave connections open and enter extra rounds; disabling history (weight 20,
history 0) still exploded, while weight 8/4 stayed at one pass. Defaults are
weight 8 and load cap 16. Present-only still changes `0473` by +0.2 mm; no
board or fixture improves, so `present_congestion` remains default-off and
experimental, with dense-bus boards gated to flag-off.
### Coarse G-Cell corridor guidance A/B

Coarse G-Cell guidance (`--router.gcell.enabled`, see [Router algorithm](router.md#coarse-g-cell-corridor-guidance)) is opt-in and disabled by default; this A/B is validation evidence, not a new default. The baseline is the merged main tree (`ecc8cc7`, binary `rurouting-main-merged`) and the candidate enables `gcell_enabled=true` with default options (corridor factor 0.5, layer-specific corridors) on otherwise identical trees. Per-board figures come from direct CLI runs scored with KiCad 9.0.8; wall times are indicative under a loaded host, while routed counts, A* nodes, passes and weighted route cost are deterministic.

| Board | Split | Mode | Routed | Passes | A* nodes | WL (mm) | Vias | Clean Pass |
|---|---|---|---:|---:|---:|---:|---:|:---:|
| 0473 | D3-C | baseline | 92/92 | 1 | 15.40M | 1271.12 | 100 | yes |
| 0473 | D3-C | G-Cell | 92/92 | 1 | 14.48M | 1151.79 | 90 | yes |
| 0599 | D3-C | baseline | 141/141 | 2 | 44.85M | 1517.29 | 109 | yes |
| 0599 | D3-C | G-Cell | 141/141 | 6 | 92.30M | 1514.71 | 127 | yes |
| 0626 | D3-C | baseline | 210/210 | 3 | 32.48M | 1868.99 | 116 | yes |
| 0626 | D3-C | G-Cell | 210/210 | 3 | 33.42M | 1926.78 | 130 | yes |
| 0083 | D3-A | baseline | 17/17 | 11 | 84.54M | 542.09 | 15 | yes |
| 0083 | D3-A | G-Cell | 17/17 | 11 | 74.33M | 436.79 | 16 | yes |
| 0099 | D3-A | baseline | 14/14 | 1 | 0.26M | 149.24 | 0 | yes |
| 0099 | D3-A | G-Cell | 14/14 | 1 | 0.67M | 195.05 | 0 | yes |

Weighted route cost after the optimizer follows the same direction: 0473 15.02M -> 13.44M (-10.5%), 0083 6.164M -> 5.258M (-14.7%), 0599 17.97M -> 17.73M (-1.3%), 0626 22.31M -> 22.70M (+1.7%) and 0099 1.68M -> 2.17M (+29.3%). Those five per-board rows are direct CLI runs with only the unrouted DSN (`-de <dsn>`), not the benchmark-harness triplet, so their absolute wirelength and node counts are not directly comparable with the harness rows above. Repeating `0473` with the harness triplet (`dsn+project+pcb`) keeps 92/92 in 1 pass for both: the baseline reports 16,807,361 A* nodes and weighted cost 15.056M (harness wirelength 1276.70 mm), and the candidate 16,123,560 nodes and 14.222M (-4.1% nodes, -5.5% cost). The direction therefore holds under the standard invocation.

The D3-B harness A/B (10 boards, full harness triplet; baseline `rurouting-main-merged` 10/10 Clean Pass, mean 425.83 mm / 15.5 vias) reaches 10/10 Clean Pass with the candidate and zero regressions: mean wirelength 428.66 mm (+0.7%), mean vias 16.9, mean harness time 6.55 s vs 6.32 s. The run exposed an optimizer defect on `0003_sensorboard_DiffIR`: a trial candidate that reduced to a single fine cell (multi-pin attach sources had included the target pad) was accepted at zero cost and replaced a routed connection's copper with an empty path. Optimizer passes now reject single-cell candidates; `0003` is 32/32 Clean Pass at 191.67 mm. `0496` was not rerun on the merged tree for this A/B.

Tuning at the same baseline: an off-corridor factor of 1.0 (one full coarse-cell traversal per entry) kept 0473 at 92/92 but in 5 passes with 40.87M nodes, 0599 at 3 passes/90.7M nodes and 0626 at 4 passes/56.9M nodes; 0.35/0.25 did not remove 0599's extra passes, and layer-agnostic corridors (`layer_agnostic=true`) at factor 1.0 put 0473 at 12 passes/182.1M nodes. Skipping short corridors (`min_corridor_cells=4`) put 0473 at 15 passes/190.9M nodes. Limiting corridors to round 1 (`max_guided_rounds=1`) gave 0599 7 passes/108.1M nodes and left the other boards essentially unchanged; bus gating was a no-op on boards without dense-bus links. The defaults therefore keep factor 0.5 and layer-specific corridors. Because an enabled variant is not guaranteed non-regressing, G-Cell remains off by default and is intended as a portfolio variant or a per-board opt-in.

### Portfolio auto policy: full-base evidence

Portfolio racing now defaults to the auto policy (`--router.portfolio.enabled`
default true, `--router.portfolio.auto` default true; see
[Router architecture](router.md#portfolio-racing-auto-by-default)). The
evidence below compares the same flag-off baseline (`finalmain_*`, main
`54dfda8`), always mode
(`--router.portfolio.enabled=true --router.portfolio.auto=false
--router.portfolio.variants baseline,gcell --router.portfolio.max_variants 2`, result
directories `reference/scratch/runs/pa_always_*`) and auto mode
(`reference/scratch/runs/pa_auto_*`). Always-mode data completed D2 (128),
D3-B (10) and the nine non-wide-bus D3-C boards; D3-A was stopped at 80 of 99
boards when host load stalled the last DRCs. The auto validation slice covers
all of D3-B, the first four D3-C boards, the D3-A hard subset (`0048`, `0049`,
`0050`, `0051`, `0083`) and 28 D2 boards. `0496` was not rerun: both the
wide-bus and excessive-pass gates keep it on baseline (38 passes on 3.96M
cells), so its auto row equals the reused baseline row.

Always mode versus flag-off:

- **D2 (128)**: clean 128/128 both; mean wirelength 345.891 vs 342.158 mm
  (+1.1%), mean vias 3.492 vs 3.727 (-6.3%), mean time 2.589 vs 1.656 s
  (+56%). Weighted cost favored G-Cell on 89 boards, but many of those wins
  traded KiCad wirelength; auto skips every D2 board (small-board gate).
- **D3-B (10)**: clean 10/10 both; mean time 12.79 vs 6.72 s (+90%) because
  `0004` and `0008` took 17 passes under G-Cell and regressed (+9.03% and
  +0.07% weighted cost). G-Cell won `0003` (WL 201.152 -> 191.670 mm), `0005`
  (WL 227.219 -> 201.829 mm, vias 10 -> 13) and `0010` (WL 811.289 -> 808.924
  mm, vias 13 -> 5); baseline kept the other seven.
- **D3-C (9)**: clean 9/9 both; mean time 43.38 vs 10.57 s (+310%) because
  `0520` took 44 s and `0599` 238 s. `0520` traded 10 extra vias and 40 s for
  -1.55% weighted cost; `0599` traded 24 extra vias for -0.58%; `0546`, `0571`
  and `0626` kept baseline. Auto skips `0520` (265 pads), `0546`, `0571`,
  `0599` and `0626` (connections above 100).
- **D3-A (80/99)**: always mode found large gains on small refined boards
  (`0048` -5.85% weighted cost and 10.9 -> 6.8 s; `0051` -16.20% and
  21.0 -> 11.8 s; `0050` -1.19%) and losses the winner rule keeps on baseline
  (`0049` +13.27%, `0052` +78%, `0054` +18%, `0033` +12%). `0024` (11 passes)
  spent about 17 extra seconds with no gain.

Auto validation slice (all clean):

- **D3-B (10/10 clean)**: mean wirelength 422.108 vs 425.832 mm (-0.87%),
  mean vias 15.0 vs 15.5, mean time 7.60 vs 6.72 s (+13.0%). Auto raced G-Cell
  on 8 boards, selected it on `0003`, `0005` and `0010`, and skipped `0004`
  and `0008` (over-worked medium boards).
- **D3-C (first four boards, all clean)**: G-Cell selected on `0400` (weighted
  cost 8.079M -> 7.058M, -12.64%), `0423` (5.998M -> 5.623M, -6.24%) and
  `0473` (15.056M -> 14.222M, -5.54%); baseline kept `0448` (+2.03% G-Cell
  candidate).
- **D3-A hard subset (all clean)**: G-Cell selected on `0048` (-5.85%), `0050`
  (-1.19%), `0051` (-16.20%) and `0083` (weighted cost 6.202M -> 5.300M,
  -14.54%; nodes 90.3M -> 72.2M); baseline kept `0049` (+13.27% G-Cell
  candidate). Baseline negotiation of at least 15 passes lifted the G-Cell
  small-board gate for this class.
- **D2 sample (28 boards)**: every board skipped G-Cell with `small board with
  few connections`, and all 28 SES files were byte-identical to the flag-off
  baseline.

The full auto 246-board run plus the `0496` row, and the refreshed D* rows,
were completed in the Phase 3 integrated validation below; D2* is unchanged
because auto leaves D2 on baseline.

### Portfolio racing validation (earlier opt-in slice)

`--router.portfolio.enabled` runs the configured options (`baseline`, with
the opt-in G-Cell corridor planner disabled) and the `gcell` variant
sequentially and keeps the champion by `(routed descending, repair_recovered
ascending, route_cost ascending, variant_index ascending)`; see
[Router architecture](router.md#portfolio-racing-opt-in). Validation ran each
slice through the PCBWorld harness (router, SES conversion, KiCad 9.0.8 DRC,
scoring) with `--router.portfolio.variants baseline,gcell
--router.portfolio.max_variants 2`. Result directories are
`reference/scratch/runs/portfolio_{d2,d3a,d3b,hard}_{main_off,portfolio_off,
baseline_only,race,gcell_only}` with the summary in
`reference/scratch/runs/portfolio_validation_report.txt`.

| Board | main/flag-off WL mm | vias | G-Cell-only WL mm | vias | Race winner | Race WL mm | vias | Clean Pass | race s | main s |
|-------|---------------------|------|-------------------|------|-------------|------------|------|------------|--------|--------|
| `0083_DustSensorShield_DustSensorShield` | 543.724 | 15 | 437.579 | 19 | gcell | 437.579 | 19 | yes | 51.962 | 27.006 |
| `0473_data-manager_data-manager` | 1276.701 | 100 | 1227.799 | 88 | gcell | 1227.799 | 88 | yes | 11.303 | 5.558 |
| `0599_RGBMatrixPanelCPLD-PhotonBackpack_RGBMatrixPanel_CPLD` | 1529.214 | 107 | 1518.750 | 131 | gcell | 1518.750 | 131 | yes | 63.615 | 13.037 |
| `0626_TOBS_HybridChargeController` | 1866.594 | 118 | 1941.422 | 132 | baseline | 1866.594 | 118 | yes | 26.527 | 10.981 |

The smaller slices behaved the same way: on D2 (4 boards) and D3-A (3
boards) the flag-off build, the portfolio build with the option off and the
baseline-only portfolio produced byte-identical SES files (4/4 and 3/3), the
race was clean (4/4 and 3/3), baseline won all three D3-A boards and D2
`board_00000`, and G-Cell won D2 `board_00083`, `board_00090` and
`board_00106`. On D3-B (4 boards) flag-off identity was 4/4, the race was
clean 4/4, G-Cell won `0003_sensorboard_DiffIR` (201.152 -> 191.670 mm, 15
vias) and baseline won `0001`, `0002` and `0004`. Across all 15 boards the
race reported 0 unconnected and 0 error-level DRC records, matched the
baseline/G-Cell cost ordering on every board, and produced the same SES bytes
as the winning variant's standalone run.

The interaction with GPU hybrid search was checked separately on D2
`board_00000`, D3-B `0003` and hard `0473` with `--router.gpu.search_enabled=true
--router.gpu.search_min_nodes=0`: flag-off and baseline-only SES stayed
byte-identical to main, and the race with GPU search on produced the same
champion and SES bytes as with GPU search off. The G-Cell candidate's GPU
searches fell back on coarse guidance (`coarse_guidance`), e.g. on `0473` 99 of
164 searches versus 182 fields and 0 fallbacks for baseline; per-variant
`gpu_search_*` counters and totals appear in `routing.portfolio`.

Two caveats belong with these numbers. The weighted `route_cost` is the
router's optimizer cost (Manhattan trace length plus the base grid pitch times
`optimizer_via_penalty_pitches` per via), so a G-Cell cost win can trade
higher KiCad Euclidean wirelength for fewer vias or more axis-aligned geometry
(for example D2 `board_00090`: 397.553 vs 387.969 mm but 4 vs 6 vias). And
selection compares router-reported `routed`/`repair_recovered`/`route_cost`
without rerunning connectivity or DRC on the emitted SES: before G-Cell's
optimizer single-cell guard, the D3-B `0003` G-Cell candidate reported 32/32
routed at a lower weighted cost while leaving one net physically disconnected;
the guard rejects single-cell optimizer candidates, after which `0003` was
clean. `0496` was not re-run as a portfolio race because each variant takes
10+ minutes; its G-Cell candidate is not a reliable cost winner, and the
baseline fallback keeps the rule safe by construction.

### Combined validation after the opt-in feature set

The unreleased opt-in stages — G-Cell corridor guidance, present-congestion
negotiation, GPU hybrid search and portfolio racing — default to off. The SES
round-trip verifier recorded here was later made default-on for routed runs
(`verify_ses=auto`; see
[Usage](usage.md#independent-ses-verification)). A release build of `main` after the runtime,
optimizer, reachability, G-Cell, SES-DRC, PathFinder, GPU hybrid search and
portfolio merges was run with default options through the same harness and
KiCad 9.0.8 scorer. All
five base runs are field-identical, SES-byte-identical and A* node-identical
to the combined baseline recorded after multi-pin attach, GPU policy, parallel
optimizer and reachability; no default routing changed.

| Split | Boards | Clean Pass | Unconn. | DRV | Mean WL | Mean vias |
|-------|-------:|------------|---------|-----|---------|-----------|
| D2 | 128 | 128/128 | 0 | 0 | 342.158 mm | 3.727 |
| D3-A | 99 | 99/99 | 0 | 0 | 121.011 mm | 2.687 |
| D3-B | 10 | 10/10 | 0 | 0 | 425.832 mm | 15.500 |
| D3-C | 10 | 10/10 | 0 | 0 | 1147.722 mm | 78.800 |

`0496` alone stays at 83/83 Clean Pass, 0 unconnected and 0 error-level KiCad
DRC, 631.113378 mm, 90 vias, 526 tracks, 901,444,922 A* nodes and 30 GPU maps;
its SES is byte-identical to the 0.4.0 recording. Wall times were measured
under a loaded shared host (mean D2 1.57 s, D3-A 1.77 s, D3-B 5.21 s, `0496`
739.97 s) and are not a clean speed comparison; the earlier quiet-host numbers
remain in the sections above.

The D* placement rows were refreshed on the combined binary as well; 245 of
247 rows are field-identical to the multi-pin attach rows, and the two expected
geometry changes remain: `D2*` `board_00090` +0.075 mm and `D3-C*` `0473`
-103.635 mm (-8.52%, 98 -> 92 vias, 412 -> 394 tracks). The `0496` row is reused
because base routing and its SES are byte-identical. Spot checks on the full
feature-set main matched these rows for D2* `00090`, D3-A* `0083`, D3-B*
`0003` and D3-C* `0473`, and a full-feature default-off `0496` run reproduced
the identical SES.

| Split | Boards | Clean Pass | Mean WL baseline -> search | Mean vias baseline -> search | Fallbacks | Moved boards |
|-------|-------:|------------|---------------------------:|----------------------------:|----------:|-------------:|
| D2* | 128 | 128/128 | 342.158 -> 341.571 mm | 3.727 -> 3.648 | 2 | 126 |
| D3-A* | 99 | 99/99 | 121.011 -> 120.219 mm | 2.687 -> 2.556 | 10 | 70 |
| D3-B* | 10 | 10/10 | 425.832 -> 423.831 mm | 15.500 -> 15.800 | 2 | 7 |
| D3-C* | 10 | 10/10 | 1147.722 -> 1127.325 mm | 78.800 -> 77.700 | 4 | 6 |

D* search wall times (10.40 s, 7.68 s, 53.11 s, 305.65 s) were collected while
other jobs loaded the host and are directional only; compare these rows on
Clean Pass, geometry and fallback/moved counts.

### Gated G-Cell on the full base 247

The structural and cost gates decide which boards plan when `gcell_enabled=true`: wide crossing dense-bus boards skip (`0496`, `0033`), small/easy boards with fewer than 24 connections and a fine grid under 3,000,000 cells skip (all 128 D2 boards and 97 of 99 D3-A boards, including `0099`), and guides are dropped after coarse negotiation when it exceeds `gcell_max_plan_iterations` (2), does not converge or exhausts its expansion budget (`0599`, `0626`). Skipped boards run the unguided rounds and are baseline-identical by construction; SES bytes were verified identical on `0033`, `0099`, D2 `board_00000`, `0599` and `0626` (`0496` was not rerun under the gate and keeps its unchanged baseline row). Baseline rows are `finalbase_*` on main `580a8fd`/`54dfda8` (the two differ only in docs); gated rows run `--router.gcell.enabled=true`. Wall times were collected on a heavily loaded shared host and are directional; node counts and geometry are deterministic.

| Split | Boards | Gated | Clean Pass | Mean WL base -> gated (mm) | Mean vias base -> gated | Mean nodes base -> gated | Total wall s base -> gated |
|---|---:|---:|---|---:|---:|---:|---:|
| D2 | 128 | 0 (all skipped) | 128/128 | 342.158 -> 342.158 | 3.727 -> 3.727 | 4.40M -> 4.40M | 200.4 -> 200.4 |
| D3-A | 99 | 2 (`0083`, `0098`) | 99/99 | 121.011 -> 119.968 | 2.687 -> 2.707 | 1.99M -> 1.78M | 175.2 -> 172.9 |
| D3-B | 10 | 10 | 10/10 | 425.832 -> 428.657 | 15.500 -> 16.900 | 7.60M -> 8.51M | 52.1 -> 94.7 |
| D3-C (9, non-0496) | 9 | 9 (2 cost-gated) | 9/9 | 1205.123 -> 1198.456 | 77.556 -> 79.000 | 18.73M -> 23.77M | 89.6 -> 100.9 |
| `0496` | 1 | 0 (wide bus) | 1/1 | 631.113 -> 631.113 | 90.000 -> 90.000 | 901.44M -> 901.44M | 740.0 -> 740.0 |
| **All 247** | **247** | **21** | **247/247** | **289.522 -> 288.975 (-0.19%)** | **6.826 -> 6.943 (+1.72%)** | **7.72M -> 7.86M (+1.76%)** | **1257 -> 1309 (+4.1%)** |

DRC and unconnected stay 0 on every board. The gates remove the known structural failures (`0496`/`0033`, `0099`, `0599`/`0626`) and keep the big wins: `0083` 543.72 -> 437.58 mm (-19.5%, nodes 90.3M -> 69.3M), `0400` 678.52 -> 594.96 mm (-12.3%, vias 77 -> 63), `0473` 1276.70 -> 1227.80 mm (-3.8%, vias 100 -> 88), `0423` 520.40 -> 498.81 mm, `0003` 201.15 -> 191.67 mm, `0005` 227.22 -> 201.83 mm and `0010` vias 13 -> 5. Gated G-Cell is still mixed overall: mean wirelength improves only 0.19% while vias (+1.7%), nodes (+1.8%) and wall time (+4.1%) worsen, and several boards regress badly (`0520`: passes 1 -> 8, nodes 13.71M -> 71.65M, vias 40 -> 50; `0448`: vias 74 -> 101, WL +2%; `0546`: vias 13 -> 23; `0571`: WL +5%; D3-B `0004`: WL +14% and 17 -> 19 passes; `0006`: vias 10 -> 18). G-Cell therefore stays **default off**; the portfolio auto policy (baseline first, deterministic auto gate, champion by routed/repair/cost) is the mechanism to harvest the wins without those regressions.

Failure fixtures (direct CLI, `--router.max_threads=4`, DRC from `-drc`):

| Fixture | Routed base -> gated | Passes | A* nodes | DRC base -> gated | Wall s base -> gated | Gate |
|---|---|---:|---:|---|---:|---|
| `Issue508-SMD-routing-issue-demo` | 4/6 -> 4/6 | 11 -> 9 | 7.23M -> 5.42M | 0 -> 0 | 5.9 -> 3.7 | guided |
| `PCBench-retroreflectors-CONGFLOCK` | 5/10 -> 5/10 | 12 -> 12 | 0.18M -> 0.18M | 9 -> 9 | 1.2 -> 1.3 | small-board skip |
| `Issue558-dev-board` | 94/94 -> 94/94 | 18 -> 18 | 150.53M -> 150.53M | 0 -> 0 | 103.6 -> 98.8 | cost-gate skip |

`Issue508` is the only fixture where G-Cell kept guides; it reached the same 4/6 routed with two fewer passes and 25% fewer A* nodes. The other two skipped and reproduced their baseline routing and DRC. `BGA_Escape_Test_HARD_v2` (300 nets, 2031 pads, six layers) exceeded the 300 s per-run fixture limit on baseline and was stopped; the two small BGA garland fixtures were not reached.

### Phase 3 integrated defaults (PR #85)

The Phase 3 integration PR merges the default-promotion and roadmap-tail work
on top of the opt-in feature set: GPU hybrid search auto default (`prune`,
400k node threshold), portfolio racing auto default, SES verification auto
default, repair oscillation detection on with alternate window variants
opt-in, G-Cell gates and present-congestion gating (both stay opt-in/off),
copper-cell mid-trace attach (opt-in), BGA escape (opt-in) and explicit
diff-pair metadata (auto only when metadata is present). The full validation
below ran on integration tree `6cfd8d9` with release binary
`rurouting-phase3-6cfd8d9` (sha256 `b2f8a6ac...`); the later `5900dae`
commit only corrects an MCP description sentence, the usage job example and
adds a DSN unit test, so routing behavior is unchanged. Evidence and reports
are under `reference/scratch/runs/finalp3_*`, `reference/scratch/finalp3/`,
`reference/scratch/finalp3_audit/`,
`reference/scratch/reviewer/phase3_review.md`,
`reference/scratch/bga_diffpair/POSTMERGE_VALIDATION.md` and
`reference/scratch/gpu_search/review/AUTO_GATE_REPORT.md`.

**Base splits (default options): all 247 boards (including `0496`) are 100%
Clean Pass with 0 unconnected and 0 DRC.** Geometry changes exactly on the
portfolio-auto G-Cell winners (D3-A `0048`/`0050`/`0051`/`0083`, D3-B
`0003`/`0005`/`0010`, D3-C `0400`/`0423`/`0473`); D2 and `0496`
rows/SES are identical to the previous main. Four D3-A boards
(`0003`/`0061`/`0074`/`0094`) change only the quoted logo image-name line
in SES (UTF-8 quoted-string fix) and keep the previous route geometry. Every
other board is raw-SES identical, with GPU-auto node reductions only (and the
new additive verification diagnostics).

| Split | Boards | Clean Pass | DRC/unconn. | Mean WL mm (before -> after) | Mean vias | Mean tracks | A* nodes before -> after |
|-------|-------:|-----------:|------------:|------------------------------|----------:|------------:|--------------------------:|
| D2 | 128 | 128/128 | 0/0 | 342.158 -> 342.158 | 3.727 | 20.859 | 563.37M -> 290.22M (-48.5%) |
| D3-A | 99 | 99/99 | 0/0 | 121.011 -> 119.746 | 2.687 -> 2.707 | 30.505 -> 30.535 | 197.31M -> 133.86M (-32.2%) |
| D3-B | 10 | 10/10 | 0/0 | 425.832 -> 422.108 | 15.500 -> 15.000 | 112.1 -> 111.6 | 75.98M -> 56.76M (-25.3%) |
| D3-C non-0496 | 9 | 9/9 | 0/0 | 1205.123 -> 1188.007 | 77.556 -> 74.889 | 375.7 -> 379.1 | 168.59M -> 116.82M (-30.7%) |
| `0496` | 1 | 1/1 | 0/0 | 631.113 -> 631.113 | 90.0 | 526.0 | 901.44M -> 586.98M (-34.9%) |
| **Total 247 (including `0496`)** | 247 | 247/247 | 0/0 | - | - | - | 1906.70M -> 1184.63M (-37.9%) |

Changed rows (before -> after): D3-A `0048` 66.278859 -> 62.636325 mm;
`0050` 95.887065 -> 97.313097 mm, vias 8 -> 6; `0051` 100.882871 ->
84.042103 mm; `0083` 543.724476 -> 437.579192 mm, vias 15 -> 19. D3-B
`0003` 201.151724 -> 191.670253 mm; `0005` 227.219136 -> 201.829436 mm,
vias 10 -> 13; `0010` 811.288552 -> 808.923534 mm, vias 13 -> 5. D3-C
`0400` 678.515192 -> 594.955183 mm, vias 77 -> 63; `0423` 520.397550 ->
498.813457 mm, vias 50 -> 52; `0473` 1276.700736 -> 1227.799253 mm, vias
100 -> 88. `0496` is 83/83 Clean Pass with unchanged 631.113378 mm / 90 vias
/ 526 tracks and a byte-identical SES; 586,978,017 A* nodes vs 901,444,922
before. Mean wall times in these runs are load-confounded (host load up to
~50 with concurrent splits); the clean 25-board GPU sample measured CPU
-15.4%, and scored `0496` wall-time evidence is in the GPU section.

The D* placement splits were refreshed end to end (including `0496`
placement): D2* 128/128, D3-A* 99/99, D3-B* 10/10 and D3-C* 10/10 are all
Clean Pass with 0 unconnected / 0 DRC.

| Split | Boards | Clean Pass | Changed geometry rows | Mean WL mm (before -> after) | Mean vias | A* nodes before -> after |
|-------|-------:|-----------:|-----------------------|------------------------------|----------:|--------------------------:|
| D2* | 128 | 128/128 | none | 341.571 -> 341.571 | 3.648 | 558.38M -> 287.05M (-48.6%) |
| D3-A* | 99 | 99/99 | `0048`, `0050`, `0083` | 120.219 -> 119.119 | 2.556 -> 2.566 | 187.29M -> 113.47M (-39.4%) |
| D3-B* | 10 | 10/10 | `0003`, `0005`, `0010` | 423.831 -> 421.253 | 15.8 -> 14.9 | 80.90M -> 56.03M (-30.7%) |
| D3-C* | 10 | 10/10 | `0400`, `0423` | 1127.325 -> 1118.905 | 77.7 -> 76.7 | 1505.56M -> 709.97M (-52.8%) |

D* notes: D3-A* `0048` 65.972646 -> 62.330112 mm, `0050` 95.291588 ->
95.746550 mm with vias 8 -> 5, `0083` 542.908454 -> 437.192170 mm with vias
15 -> 19; `0051` stays raw-identical (expected-but-unchanged; base D3-A
`0051` changed, so this is a placement/routing interaction, not a
regression). D3-B* `0003` 199.960302 -> 193.255684 mm, `0005` 226.195478 ->
201.829436 mm with vias 10 -> 13 and placement fallback False -> True (moved
2 -> 0, total split fallbacks 2 -> 3), `0010` 801.145321 -> 806.429200 mm
with vias 16 -> 5. D3-C* `0400` 656.881127 -> 594.096604 mm, `0423`
519.265700 -> 497.851635 mm; all other D3-C* rows including `0473` and
`0496` match the combined placement baseline (`0496` 0 moved, fallback
true, 631.113378 mm / 90 vias / 526 tracks). Placement trials/accepted are
unchanged on D2* (2048/256), D3-A* (1013/148) and D3-B* (132/17); D3-B*
`0005` falling back to baseline rather than moving two components is the
expected consequence of the auto G-Cell route now winning on that board.

**Verification and audit.** Independent SES verification passed on every
expected geometry-changing board and on `0496` (0 mismatches, 0 DRC; audit
coverage 15/15 base expected boards and 15/15 D* expected boards, no pending
rows); the
four formerly failing D3-A boards (`0003`/`0061`/`0074`/`0094`) now exit
0 under default `-do` with `verified: true` and 0 mismatches, and their SES
differs from the previous record only in the logo image-name line. Standalone
verification of D* placement SES reports only the expected
`placement_lock_mismatch` (placement search freezes components; lock counts
match the combined baseline) with clean DRC/copper. `0496` pure-route still
exits 0 with its unchanged DFM findings under `verify_ses=auto`. Two runs
(`finalp3_d3c` `0626` and D3-C* `0599`) were killed by the container cgroup
OOM under concurrent validation load; isolated/canonical reruns completed
clean and match the baseline, and the canonical D3-C 9/9 and D3-C* 10/10 rows
are clean. A single non-reproducible `0473` exit-139-after-output (all
outputs and verification already passed; 5/5 repeats and the canonical run
exited 0) is recorded as residual flake risk. Evidence:
`finalp3_comparison.txt`, `finalp3_report.md`,
`finalp3_audit/summary.md`, `phase3_review.md`.

**Post-merge option checks.** BGA escape stays opt-in `off`: default-mode SES
on the three bounded BGA fixtures is raw-byte identical to the baseline
(`garland` 38/38, `partial` 5/24, `PocketBone` 193/195, 0 DRC), while
`auto` keeps the pre-merge garland regressions (37/38 and 3/24). Diff-pair
metadata is never inferred: without metadata `routing.diff_pairs` is empty
and base behavior is unchanged; the synthetic fixture reproduces pre-merge
numbers (3/3 clean, skew 1002.4 -> 8.3 um, min gap 300 um, coupling 76.4%).
On `Priority-net-classes-adc-pair-4layer.dsn` with explicit TXN/TXP metadata
the merged defaults route 47/47 clean and meet the skew target via meander
(skew 2394.5 -> 74.9 um; gap constraint ok), but the two lanes are not kept
adjacent (min gap 2349.5 um, coupling 0.0%) because the follower guide is soft
and the merged winner route differs from the pre-merge branch evidence
(459.89 mm / 56 vias / coupling 22.8%); coupled dual-net negotiation remains
unimplemented and pair quality is reported as routing-context dependent.
Copper-cell attach stays opt-in `off` (default-off identity on fixtures and
D3-B; opt-in D3-B 10/10 clean, WL 425.832 -> 424.959 mm, vias 15.5 -> 16.1).


## Published PCBWorld-Bench results

The table below is the PCBWorld paper's main **Table 3** (`@5` protocol:
five rollouts per board, best rollout selected), from arXiv:2607.05915v5.
It covers D2, D3-A (99 boards) and D3-B (10 boards); the paper does not publish
D3-C scores in Table 3. Each cell is `CP / Pot. / Rout. / Time (s)`. These rows
were not rerun locally except where noted.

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

The paper also publishes a **single-rollout (`@1`)** rescore of D2/D3-A/D3-B
(Table 24) and **full-split** results for D3-B (287 boards) and D3-C (292
boards) in Table 4 (CP@5) and Table 30 (`CP@1`, `CP@5`, `Rout.@1`, `Rout.@5`).
The full D3-C split is not the 10-board `hard.test` subset used below; its
numbers are included separately for context:

| Method | n | CP@1 | CP@5 | Rout.@1 | Rout.@5 |
|--------|---:|---:|---:|---:|---:|
| Freerouting | 263 | 0.285 | 0.484 | 0.806 | 0.823 |
| OrthoRoute | 274 | 0.000 | 0.000 | 0.300 | 0.300 |
| KiCadRoutingTools | 266 | 0.082 | 0.082 | 0.659 | 0.659 |
| PPO | 292 | 0.009 | 0.020 | 0.274 | 0.391 |
| PPO (w/o finish) | 292 | 0.005 | 0.010 | 0.268 | 0.365 |
| Random | 292 | 0.000 | 0.000 | 0.151 | 0.242 |
| Greedy | 292 | 0.003 | 0.003 | 0.240 | 0.246 |
| PPO-guided Greedy | 292 | 0.004 | 0.007 | 0.162 | 0.240 |

`n` is the number of D3-C boards with a result; missing results count as zero.
Table 4 rounds CP@5 to Freerouting 0.48, PPO 0.02 and PPO w/o finish 0.01.

## Cross-protocol PCBWorld results

Published and self-reported results now span several PCBWorld protocols. The
consolidated table below records the source, type and protocol for each row;
`not reported` means the source did not evaluate that split (or did not report
it), not zero. D3-C here is the fixed 10-board `hard.test` subset (two-layer,
more than 100 pads), the same set PCBRouteAgent uses. Do not compare rows
across protocols as if they were one leaderboard: the protocol column records
`@1` vs `@5`, time budget, retries/angle repair/neckdown, and the DRC referee.

Budget and referee summary: the PCBWorld paper rows (Table 3 `@5`, Table 24
`@1`) report per-rollout time but no fixed wall-clock budget, and their
referee is PCBWorld's official KiCad 9 Engine. PCBRouteAgent reports no fixed
wall-clock budget (it uses 12 replans per board, at most four per connection
and five batch rounds, plus 32k/64k output-token limits) and states that it
scores boards with PCBWorld's KiCad-based board evaluator. Koppar does not state a
wall-clock cap, uses one attempt per board and a KiCad 10.0.4 referee. DeepPCB uses 3 minutes
per attempt and its own KiCad DRC scorer; ProtoFlow uses a 30-minute cap per
attempt and KiCad DRC; TraceMaker uses 120 s per board and KiCad 10.0.6;
fluxpcb uses 900 s per cell (plus 120 s finishing) and KiCad DRC (version not
stated in its PCBWorld note); rurouting uses the default router (no time
budget) and the stock KiCad 9.0.8 AppImage, not PCBWorld Engine.

| Method | Source / type | Protocol | D2 | D3-A (99) | D3-B (10) | D3-C (10) |
|--------|---------------|----------|----|-----------|-----------|-----------|
| Reference | PCBWorld paper Table 3 | human reference, @5, KiCad 9 engine | n/a | 1.00 | 1.00 | not reported |
| Freerouting | PCBWorld paper Table 3 | @5, KiCad 9 engine | 1.00 | 0.80 | 0.78 | not reported |
| OrthoRoute | PCBWorld paper Table 3 | @5, KiCad 9 engine | 0.01 | 0.02 | 0.00 | not reported |
| KiCadRoutingTools | PCBWorld paper Table 3 | @5, KiCad 9 engine | 1.00 | 0.74 | 0.20 | not reported |
| GPT-5.4 | PCBWorld paper Table 3 | @5, LLM agent | 0.96 | 0.65 | 0.00 | not reported |
| GPT-5.4-mini | PCBWorld paper Table 3 | @5, LLM agent | 0.58 | 0.28 | 0.00 | not reported |
| GPT-5.4-nano | PCBWorld paper Table 3 | @5, LLM agent | 0.55 | 0.30 | 0.00 | not reported |
| Qwen3.5-397B | PCBWorld paper Table 3 | @5, LLM agent | 0.33 | 0.34 | 0.00 | not reported |
| PPO | PCBWorld paper Table 3 | @5, RL | 1.00 | 0.86 | 0.45 | not reported |
| GRPO | PCBWorld paper Table 3 | @5, RL | 1.00 | 0.85 | 0.10 | not reported |
| PPO (terminal) | PCBWorld paper Table 3 | @5, RL | 0.92 | 0.82 | 0.38 | not reported |
| PPO (w/o finish) | PCBWorld paper Table 3 | @5, RL | 1.00 | 0.94 | 0.42 | not reported |
| Freerouting | PCBRouteAgent paper Tables 1-4 | PCBWorld @1 means for D2/D3-A/D3-B; D3-C local @1 | 1.000 | 0.750 | 0.640 | 0.300 |
| Reference | PCBRouteAgent paper Table 4 | PCBWorld @1 reference for D3-A/D3-B; D3-C local @1 | n/a | 1.000 | 1.000 | 0.900 |
| PCBWorld agent (Claude Haiku 5.5) | PCBRouteAgent local reproduction | local evaluator, @1 | 0.633 | 0.343 | 0.000 | 0.000 |
| PPO | PCBRouteAgent paper Tables 1-4 | PCBWorld @1 means for D2/D3-A/D3-B; D3-C local @1 | 0.980 | 0.680 | 0.210 | 0.000 |
| PCBRouteAgent (Claude Haiku 5.5) | preprint arXiv:2611.08175v2 | local evaluator, @1; D3-B includes retries/angle repair | 1.000 | 0.929 | 0.800 | 0.100 |
| PCBRouteAgent (Claude Opus 5.5) | preprint arXiv:2611.08175v2 | local evaluator, @1; D3-B includes retries/angle repair; D3-C local | 1.000 | 0.949 | 1.000* | 0.400 |
| Koppar | self-reported blog | KiCad 10.0.4 referee, 1 attempt/board, no retries/settings | not reported | 1.000 | 1.000 | not reported |
| DeepPCB | self-reported case study | 3 min/attempt; D3-A 1 attempt/board, D3-B 3 attempts/board all counted | not reported | 0.929 | 0.800 | not reported |
| ProtoFlow Studio (Claude Opus 5.5) | self-reported vendor report/page | 30 min/attempt cap; D3-A 1 attempt/board, D3-B 3 attempts/board | not reported | 1.000 | 1.000 | not reported |
| TraceMaker | self-reported GitHub bench record | 120 s/board, 1 attempt; KiCad 10.0.6 referee, CPU-only | not reported | 0.980 | 1.000 | 0.900 |
| fluxpcb | self-reported GitHub research | 900 s/cell, 3 runs/board; Freerouting 2.5.0 + rule-based repair, KiCad DRC | not reported | 1.000 | 1.000 | 0.800 |
| **rurouting** | this repo, local, 0.4.0 | defaults: 20 threads, CPU maps (GPU unavailable in the container), 45-degree rule, strict via DFM, pad-escape neckdown; stock KiCad 9.0.8 referee | **1.000** | **1.000** | **1.000** | **1.000** |

`*` The D3-B PCBRouteAgent result includes retries of unscored model-response
failures and up to five guarded angle-repair passes; the paper states it is not
a strict first-attempt `@1` estimate. The same guarded angle repair is applied
to other splits (and one result per board is scored); only D3-B's retry part is
explicitly flagged by the authors as beyond a clean `@1` protocol.

Protocol notes for the non-paper rows:

- **PCBRouteAgent** (arXiv:2611.08175v2, preprint): one scored board per
  instance; published D2/D3-A/D3-B baseline values in its Tables 1-4 use
  PCBWorld's `@1` means, while PCBWorld-Haiku rows are local reproductions and
  D3-C is entirely local evaluation. The D3-B result includes retries of
  unscored model-response failures and up to five guarded angle-repair passes
  (accepted only when connectivity, DRC and wirelength do not worsen), so it is
  not a strict first-attempt estimate; other splits also use guarded angle
  repair. No fixed wall-clock budget is reported; replanning and token budgets
  are as summarized above.
- **Koppar** (2026-10-22, updated 2026-12-04): prepared both sets with
  PCBWorld's pipeline, one attempt per board, no retries or per-board
  settings, but scored with **KiCad 10.0.4** rather than PCBWorld's KiCad
  9.0.8. Median 4.7 s (D3-A) and 6.5 s (D3-B) per board in October; 5.0/7.6 s
  in the December rerun. Its page lists DeepPCB 0.929/0.800 and the PCBWorld
  `@1` baselines alongside.
- **DeepPCB** (2026-09-28): its standard routing model, not tuned; every
  attempt scored after **3 minutes** of engine time (the benchmark sets no time
  limit; DeepPCB chose 3 minutes after seeing the curve); D3-A uses one attempt
  per board (92/99), D3-B averages three attempts per board (24/30, all
  counted). First clean pass median 38 s / 46 s; 6-mil tracks rounded to
  0.152 mm are restored by the KiCad write-back. D2/D3-C not reported.
- **ProtoFlow** (vendor page published 2026-10-13, updated 2026-10-19; Zenodo
  technical report 2026-10-31): ProtoFlow Studio with Claude Opus 5.5; each
  attempt capped at **30 minutes**; D3-A one attempt per board (99/99), D3-B
  three attempts per board (30/30); median 32 s / 46 s; at 3 minutes 0.929 /
  0.933; one D3-A board re-run after a file-save fix (the comparison table
  keeps the original one-attempt score). D2/D3-C not reported.
- **TraceMaker** (2026-10-16, GitHub bench record `m17-pcbworld-d3`):
  `bench/run.py --set pcbworld-d3-test --time 120 --jobs 3 --threads 8`,
  one run per board, CPU-only binary; judged by `kicad-cli` **10.0.6**
  (`kicad/kicad:10.0.6`), errors added against the input plus connectivity.
  Its Freerouting 2.1.0 re-run (3 runs/board, same judge) scored 0.670/0.500/
  0.200 mean `@1` (best-of-3 0.737/0.500/0.300) on D3-A/D3-B/D3-C, another
  illustration of protocol sensitivity.
- **fluxpcb** (2026-11-25, code `02a65b3`): 900 s per cell (+120 s finishing),
  6 workers, **3 independent runs per board**; detailed router Freerouting
  2.5.0 (2 threads, 15 passes, 240 s cap; timeout retry with 8 threads) plus
  rule-based repair operators and a transaction gate, no LLM; judged by KiCad
  DRC error-level violations plus zero unconnected. D3-C 24/30 (every-run
  8/10); the two failing boards are `0496` (budget) and `0599` (27 errors +
  28 opens). D2 not reported.
- **rurouting** (this repo): 0.4.0 local default release build on this
  20-logical-CPU container, CPU obstacle-map rasterization (the GPU adapter was
  unavailable in the container), 45-degree rule, strict via DFM defaults
  (via-in-pad/touching off), optimizer, four negotiation rounds, automatic grid
  refinement, and the automatic pad-escape neckdown retry; scored with the
  stock KiCad 9.0.8 AppImage and this repo's `score.py` (not PCBWorld Engine).
  D3-C neckdown/retry disclosure is in the D3-C section above. D2/D3-A/D3-B
  rows are from the same 0.4.0 rerun.

### D3-C (10-board subset) detailed comparison

PCBRouteAgent's Table 4 provides the other published multi-metric D3-C
(10-board) comparison; its protocol is local `@1` evaluation with the
PCBWorld KiCad evaluator. The rurouting row is the mean of the local per-board
results above (time is reported per board in that table; peers did not report
time).

| Method | CP | Pot. | Rout. | DRV | WL (mm) | Via |
|--------|---:|---:|---:|---:|---:|---:|
| Reference | 0.900 | 147.80 | 0.938 | 8.80 | 1391.0 | 44.00 |
| Freerouting | 0.300 | 132.80 | 0.918 | 32.00 | 1304.0 | 21.40 |
| OrthoRoute | 0.000 | 0.60 | 0.063 | 139.90 | 80.0 | 17.80 |
| KiCadRoutingTools | 0.000 | 115.60 | 0.778 | 30.50 | 1086.0 | 57.40 |
| PCBWorld (Haiku 5.5) | 0.000 | 31.00 | 0.199 | 94.60 | 330.9 | 4.30 |
| PCBWorld (PPO) | 0.000 | 52.20 | 0.403 | 72.70 | 1075.0 | 5.00 |
| PCBWorld (GRPO) | 0.000 | 44.80 | 0.353 | 79.00 | 886.0 | 8.30 |
| PCBWorld (PPO terminal) | 0.000 | 56.20 | 0.412 | 69.50 | 1072.0 | 1.50 |
| PCBRouteAgent (Haiku 5.5) | 0.100 | 135.99 | 0.915 | 9.80 | 1352.4 | 17.30 |
| PCBRouteAgent (Opus 5.5) | 0.400 | 141.80 | 0.949 | 6.30 | 1410.5 | 21.30 |
| **rurouting (local, 0.4.0)** | **1.000** | **160.05** | **1.000** | **0.00** | **1173.994** | **83.3** |

The rurouting DRV mean is the mean non-unconnected error-level DRC count
(0 records over 10 boards); open connections are counted separately as
`Unconn.` in the per-board table. The 0.4.0 run reaches **1.000** Clean Pass
(10/10), above the local reference's **0.900**. Notice that the **Reference**
CP on this 10-board subset is **0.900**
(DRV 8.80; Rout. 0.938), not 1.00: the reference layouts themselves do not
pass the strict zero-error Clean Pass criterion on all ten boards. The
PCBRouteAgent paper's D3-B result uses retries/angle repair; its D3-C rows are
all local evaluations.

Protocol sensitivity is large enough that headline Freerouting numbers differ
by harness: 1.00/0.80/0.78 on D2/D3-A/D3-B under PCBWorld Table 3 (`@5`);
0.98/0.75/0.64 under PCBWorld `@1`; 1.000/0.750/0.640 under PCBRouteAgent's
local `@1`; 0.670/0.500/0.200 (D3-A/D3-B/D3-C mean `@1`, 120 s/board, KiCad
10.0.6) in TraceMaker's re-run; and D3-C 0.300 in PCBRouteAgent's local
evaluation. Compare rows within a protocol column, not across it.

## Different benchmarks (not PCBWorld protocol)

These use different datasets, acceptance criteria or task definitions and are
not included in the PCBWorld tables above:

- **Koppar's 8-board and 25-board open-hardware benchmarks**
  (Koppar-AI/autorouter-bench; 1200 s cap, KiCad 10.0.4 referee): PCB routing
  on 8 and 25 public boards, not PCBWorld splits.
- **PrimePCB** (arXiv:2612.31262; `evolvent-ai/PrimePCB`): end-to-end
  placement and routing on 50 tasks with manufacturing, SPICE, mechanical and
  craft criteria.
- **Arcanum Labs' DeepPCB** (arXiv:2612.22897; `arx-lab/deeppcb`): 14 layout
  tasks from 11 open-source designs, placement and routing with 107
  engineering criteria. This is distinct from the vendor DeepPCB PCBWorld
  case study above.
- **PCBInnoBench** (NeurIPS 2026 Evaluations & Datasets): LLM agents on
  real-world PCB design and upgrade workflows.
- **CADET** (arXiv:2611.16913): uses PCBWorld's 99 D3-A boards but a custom
  D3-B split of 283 two-layer boards into 142 reference / 141 test boards, not
  the official 10-board D3-B subset. Its D3-B test CP is 67.2% (BC+RL, `@1`)
  versus 38.0% for RL-only, and D3-A CP is 89.5%; D3-C is not reported.
- **gpuroute** (PyPI self-reported): its `109/109` clean claim uses its own
  benchmark wrapper and "KiCad-7" strict checks rather than the PCBWorld
  KiCad 9 protocol; D3-C is not reported.

## Local fixture performance

The implementation uses integer geometry, precomputed per-class obstacle maps,
reused A* buffers, a sweep-line DRC and the release profile from the template
(thin LTO, one codegen unit, abort on panic, stripped symbols). Obstacle maps
are rasterized with row-wise segment corridors, reused by the optimizer and
fanout stage, and built per class on the `rayon` worker pool. A* uses a
reusable monotone `radix-heap` queue with packed 64-bit keys, packed search
state and grouped via links. The initial round skips history-cost lookups.
Default builds use `radix-heap`, `rayon` and `serde_json`; the default `gpu`
feature also adds `wgpu` 31.0.1 and `pollster` 1.0.3, with no CUDA toolkit. A
`--no-default-features` build omits `wgpu` and `pollster`. `smallvec`/
`arrayvec`, `rustc-hash`/`foldhash`/`ahash`, indexed priority-queue crates and
`mimalloc`/jemalloc were evaluated but not added: after buffer and map reuse,
per-search small allocations and hash lookups are not hot, and C allocators
complicate static musl and cross-platform builds.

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

On the validation container's NVIDIA GeForce RTX 2060 (driver 620.70.06,
Vulkan 1.4.357), earlier GPU runs attempted the GPU on every eligible map. On
the D3-B benchmark board `0004_MOD-MPU9150_mod-mpu9150`, two default-thread
runs took 15.34/15.51 s with the CPU-only build and 13.95/14.11 s with the GPU
feature (26 obstacle maps rasterized), with byte-identical SES output. On small
boards the one-time GPU device and pipeline initialization (about 0.23-0.30 s
per process) can exceed the map work; in a 12-board sample the GPU was faster
only on that large board. A* and DRC still run on the CPU.

The GPU map path now uses an `auto` policy by default: the first
`gpu_min_builds` (default 8) map builds of a route stay on the CPU, and later
rebuilds attempt the GPU only when the map has 1M-20M layer-cells and fits
`gpu_max_elements`/`gpu_max_tiles`. `--router.gpu.policy always` restores the
unconditional attempt for A/B runs, and `off` or `--router.gpu.enabled=false`
keeps CPU always. On a paired 43-board sample across D2/D3-A/D3-B/D3-C, GPU map
rasterization was a net loss (+5.2 s map time, slower on 39 boards and faster
only on four repair-heavy boards with 86-177 rebuilds) while the optimizer
candidate search, not map building, dominated routing time (76-81% of A* nodes
on D2/D3-C). The auto policy keeps single-build boards on the CPU and limits
GPU use to rebuild-heavy boards in the favorable size window; the
`--router.gpu.min_builds`, `gpu_auto_min_elements` and
`gpu_auto_max_elements` options override the thresholds.

### GPU hybrid search

GPU hybrid search is enabled by default through `gpu_search_policy=auto`, which
runs the exact GPU cost-to-go field only on boards with at least 2,500,000 grid
layer-cells or 40 connections. `--router.gpu.search_enabled true` (MCP
`gpu_search_enabled: true`) or `--router.gpu.search_policy=always` selects
`always` (every search above `gpu_search_min_nodes`);
`--router.gpu.search_enabled=false` or `search_policy=off` disables the search
and restores flag-off routing. `gpu_search_mode` selects `prune` (default) or
`path` (experimental). The paired runs below used the RTX 2060 validation host
(load
~20-40, benchmark DSN + `.kicad_pro` + `.kicad_pcb` inputs, default threads,
`--router.gpu.enabled=true --router.gpu.search_enabled=true
--router.gpu.search_min_nodes=400000`), i.e. explicit `always`; the table is
path mode. Wirelength and
vias come from the SES; each mode ran once, so wall times are directional and
host-load dependent. Flag-off runs are byte-identical to the `main` baseline on
these boards (SES, routing stats and DRC JSON).

| Board | Mode | Wall | A* nodes | GPU attempts/fields/routes/uploads/fallbacks | WL mm | Vias | Routed | Internal DRC | SES vs off |
|-------|------|------|----------|----------------------------------------------|-------|------|--------|--------------|------------|
| `0473` | CPU | 9.16 s | 16.81M | — | 1276.70 | 100 | 92/92 | 0 | baseline |
| `0473` | path | 6.84 s | 12.21M | 13/13/12/12/0 | 1266.12 | 100 | 92/92 | 0 | differs |
| `0083` | CPU | 28.40 s | 90.34M | — | 543.72 | 15 | 17/17 | 0 | baseline |
| `0083` | path | 20.24 s | 34.03M | 49/49/47/32/0 | 511.27 | 16 | 17/17 | 0 | differs |
| `0626` | CPU | 13.38 s | 32.70M | — | 1866.59 | 118 | 210/210 | 0 | baseline |
| `0626` | path | 16.02 s | 22.04M | 14/14/10/8/0 | 1866.59 | 118 | 210/210 | 0 | identical |
| `0599` | CPU | 14.27 s | 47.46M | — | 1529.21 | 107 | 141/141 | 0 | baseline |
| `0599` | path | 29.48 s | 40.42M | 39/36/32/28/3 (`budget` 3) | 1667.79 | 143 | 141/141 | 0 | differs |
| `0496` | CPU | 747.9 s | 901.44M | — | 631.114 | 90 | 83/83 | 96 | baseline |
| `0496` | path | 580.1 s | 481.99M | 382/355/315/372/27 (`budget` 27) | 620.098 | 95 | 78/83 | 92 | differs |

Two alternating-order repeats confirmed deterministic outcomes and the same
picture: `0473` and `0626` wall times are load-noise dominated, `0083` is
faster (26.8-27.3 s -> 20.3-26.0 s), and `0599` is consistently slower
(13.3-13.9 s -> 24.9-27.6 s) with the same node/SES/fallback counts. Path mode
lowers wirelength on `0473` and `0083` (at +1 via on `0083`), leaves `0626`
byte-identical, and on `0599` changes the negotiation structure (3 passes vs 2)
and raises wirelength/vias. `0496` is the hardest case: the flag-off baseline
routes 83/83 in 38 passes (901.4M nodes, pitch 140 refinement accepted 2/2, 40
optimizer candidates), while path mode routes only 78/83 (5 unrouted) in 34
passes (482.0M nodes, pitch 190 refinement accepted 1/2, 73 optimizer
candidates); wall is ~168 s shorter and internal router DRC is 92 vs 96. Both
internal counts are non-clean on this input; the benchmark's Clean Pass is
scored by the KiCad harness, not the router's `-drc` count. The path-mode
regression is therefore the routed count and negotiation/refinement outcome,
not a DRC increase.

Prune mode (the default) keeps CPU A* tie order and paths. On captured replays
of the hottest searches (24 per board, 359 searches total) prune returned
identical paths and costs 24/24 on `0599`, `0626`, `0473` and `0496`; projected
search wall time at the 400000-node trigger fell from 25.75 to 7.89 s on
`0496`, 15.99 to 5.82 s on `0599`, 12.77 to 5.96 s on `0626` and 5.94 to
4.90 s on `0473` (the 400000-node prefix dominates `0473`). Full-board prune
flag-on runs (default `on@400000`) reproduced the flag-off SES and DRC JSON
byte-for-byte on `0626`, `0473`, `0599`, `0083` and `0496`, with CPU A* nodes
falling from 32.70M to 22.57M (`0626`), 16.81M to 12.52M (`0473`), 47.46M to
25.83M (`0599`, 2 `budget` fallbacks, 14 uploads), 90.34M to 36.08M (`0083`) and
901.44M to ~603M (`0496`; independent runs 603.94M/41 fallbacks and
602.54M/40 fallbacks with identical routing, so budget-boundary counters are
directional); on `0599` prune was faster than flag-off in the paired run
(13.75 s vs 16.18 s) while path mode had been about 1.9x slower.
`0496` prune finished in 38 passes at pitch 140 with the same optimizer result
(weighted cost 7035560 -> 7026460), SES and DRC byte-identical to flag-off
(491 attempts/450 fields/386 prunes/469 uploads/41 fallbacks
[`budget`:33, `lane_guide`:8]; wall 725.2 s vs 747.9 s off; both internal DRC
counts are 96 because the input itself is non-clean internally). Independent
D2/D3 samples (`board_00000`, `board_00003`, `0024_memsarray`, `0001_maytal`,
`0004_MOD`) were also SES-identical with DRC 0 at `on@400k` and `on@0`.
Under explicit `always`/`on@0`, small boards can still be slower from one-time
engine initialization (for example
`board_00000` solo 1.18 -> 1.63 s, and an anomalous 14.4 s run under concurrent
GPU load that did not reproduce); `gpu_search.ms` is diagnostic and includes
initialization and contention. After syncing main (PathFinder present
congestion + SES verifier + G-Cell + the PathFinder follow-up), the merged
binary reproduced the same prune flag-on/off SES and DRC JSON identity on
`0626`/`0473`/`0599`/`0083` (A* nodes 22.57M/12.52M/25.83M/36.08M; 2 `budget`
fallbacks on `0599`), and flag-off SES matched `main` on `two_pin` and D2
`board_00000`. Present-congestion and G-Cell coarse-guided searches fall back
to CPU with reasons `present_congestion`/`coarse_guidance`, and router tests
assert the CPU routing identity for each.

#### Auto policy (default) validation

On the current-main binary (`rurouting-final-580a8fd`), a paired direct-CLI
pass over the 247-board base (D2 128, D3-A 99, D3-B 10 and D3-C 10, the last
being the nine non-`0496` boards plus `0496`) compared off against prune on at
explicit `always`@400k. Every board's SES was byte-identical (247/247; `0496`
sha256 `ae8eb900...` identical) and `0496` also matched DRC JSON. CPU A* nodes:

| Split | Boards | Boards with attempts | Nodes off | Nodes on@400k | Saved |
|-------|-------:|---------------------:|----------:|--------------:|------:|
| D2 | 128 | 120 | 563.4M | 290.2M | 48.5% |
| D3-A | 99 | 11 | 197.3M | 136.7M | 30.7% |
| D3-B | 10 | 5 | 76.0M | 57.4M | 24.5% |
| D3-C (9) | 9 | 9 | 168.6M | 120.9M | 28.3% |
| `0496` | 1 | 1 | 901.4M | 603.9M | 33.0% |

The `auto` board gate (`states >= 2,500,000 || connections >= 40`) was chosen
from these rows and a threshold sweep: all 128 D2 boards pass (minimum 2.594M
layer-cells; 48.5% node savings), all D3-C boards pass (the 79-92 connection
arm covers `0473`/`0400`/`0423` at 1.0-2.3M states), `0496` and `0083` pass by
size, and only six low-value D3-A boards (`0035`, `0051`, `0077`, `0085`,
`0086`, `0091`; 1.66M of 697.5M saved nodes, 0.24%, for eight attempts) fail
the gate. It therefore covers 157 of the 247 boards (128 D2, 12 D3-A, 7
D3-B, 9 non-`0496` D3-C and `0496`), 140 with attempts, i.e. 695.9M of the
697.5M saved nodes. A D2 12-board `gpu_search_min_nodes` sweep measured CPU
seconds off 43.13 -> 400k 32.74 -> 1M 37.78 -> 2M 41.55 -> 4M 42.61, so the
gate keeps 400k. An independent clean alternating 25-board sample (9 D2, 6
D3-A, 5 D3-B, 5 D3-C) measured CPU seconds 202.69 -> 171.54 (-15.4%) and wall
188.26 -> 155.09 s, with SES identical 25/25; D2 alone was -16.7% CPU despite
one GPU-wait wall outlier. Under explicit `always`, small boards can still pay
one-time engine initialization (see path-mode samples above; `auto` skips
those boards before initialization). `0496` scored prune runs (independent
runs, merged binary) stayed Clean Pass with identical DRC 0, WL 631.113 mm and
90 vias, SES `ae8eb900...`; wall 757.86 s vs 747.9 s off at host load 10-12
(775 s vs 1025 s in the independent on-only scored run).

An auto-default direct-CLI rerun on the merged branch (HEAD `2f4771d`, release
`rurouting-gpu-auto-2f4771d`, sha256 `b3671d2a...`) over the same 247 boards
was SES-byte-identical to both off and always-on for 247/247; an independent
gpu-profiler run agreed on the 246-board non-`0496` base (246/246 SES,
attempts and nodes identical, 0 exit diffs). Auto-default nodes were 290.22M
(D2, 323 attempts/174 prunes), 139.06M (D3-A, 62/57), 57.46M (D3-B, 35/30),
120.94M (D3-C-9, 92/70, 2 `budget` fallbacks) and 602.54M (`0496`,
491 attempts/451 fields/387 prunes/40 fallbacks, matching the independent
scored prune run; the paired always-on run's 603.94M/41 fallbacks differed by
one budget-boundary fallback with identical SES): base 607.68M vs 1005.26M
off (-39.55%) and 605.21M always-on (+2.47M), 247-board total 1210.22M vs
1906.70M off (-36.5%) and 1209.16M always (+0.09%). The six excluded D3-A
boards made 0 attempts. The +2.47M nodes vs always come from the gate being
evaluated per route attempt/grid: coarse or retry grids below the threshold
are skipped, so `0024` (auto 1 attempt/3.556M nodes vs always 5/2.855M) and
D3-B `0004` (9 attempts/16.018M vs 11/15.913M) offload only their refined
grid and report `auto_skipped` in merged `reasons` alongside enabled attempts;
SES stayed identical for both. Four D3-A boards (`0003`, `0061`, `0074`,
`0094`) exit 1 under the merged main because the default SES verification
(PR #79) reports a non-ASCII placement-image mismatch; the same exits occur
with `verify_ses=false` disabled (exit 0, identical SES) and with the
pre-GPU verify-default binary, so they are not caused by GPU search.

`gpu_search` reports `uploads`, fallback `reasons` and the effective `policy`
(boards skipped by `auto` report `auto_skipped` and are not counted as
fallbacks); the [performance notes](performance-notes.md#gpu-hybrid-search)
explain the mechanism (single-engine serialization, path tie order, GPU work
budget, upload reuse) and why `auto` gates small boards while `path` mode
remains experimental.

The v0.2.5 rerun (main after issues #40-#48; v0.3.0 keeps routing defaults and
SES geometry unchanged) finished D2 128/128, D3-A 99/99, D3-B 10/10 and D3-C
9/10 Clean Pass. D2/D3-A/D3-B remain
at 100% with zero error-level DRC records; the new dense-component order,
local clearance import and via-geometry margin moved their mean wirelength and
via counts slightly (342.0/121.9/435.1 mm and 3.77/2.89/16.4 vias) while split
potentials and routabilities are unchanged. Mean wall time was 1.34 s (D2),
1.00 s (D3-A), 2.93 s (D3-B) and 124.8 s (D3-C), with GPU obstacle maps on
every board. D3-C is the fixed 10-board subset, not the full 292-board split;
its per-board results and its single failure are in the D3-C section above. In
0.4.0 the nested facing-row fan closes that last board: the 247-board
base-split rerun is D2 128/128, D3-A
99/99, D3-B 10/10 and D3-C 10/10 with zero error-level DRC, and the D3-C*
placement rerun is 10/10; see Nested facing-row fan above.

The full 237-board rerun on the v0.2.4 codebase finished with D2 128/128,
D3-A 99/99 and D3-B 10/10 Clean Pass and zero error-level DRC records. The run
used GPU obstacle maps on the NVIDIA GeForce RTX 2060 (Vulkan). Mean wall time
was 1.36 s (D2), 1.50 s (D3-A) and 4.41 s (D3-B); the v0.2.3 record used CPU
maps after GPU device creation failed, so those times are not directly
comparable. The default 45-degree rule raised mean wirelength from 325.0 to
341.5 mm on D2, from 117.0 to 122.8 mm on D3-A and from 418.0 to 437.8 mm on
D3-B; potential and routability are unchanged. The formerly trapped-pad D3-A
board `0024_memsarray_mems_modules` is resolved by the automatic pad-escape
neckdown retry, which reroutes the affected class at 90% width and widens all
legal segments; no via-in-pad or other policy relaxation is used. See
[Performance notes](performance-notes.md) for the pad-escape explanation.

The previous v0.2.3 rerun finished with 128/128, 99/99 and 10/10 Clean Pass and
zero error-level DRC violations. The default GPU-capable build attempted GPU
rasterization on every map, but that rerun container could not create a GPU
device (`Not enough memory left`), so all boards fell back to CPU obstacle
maps. Every split's mean potential gain, routability, unconnected count and DRC
count matched the previous v0.2.0 results, and mean wall time was 1.34 s (D2),
1.09 s (D3-A) and 3.05 s (D3-B); these times are from the CPU-fallback
container and are not directly comparable to the earlier GPU run. Four boards
changed geometry relative to the v0.2.0 run: `0010_cat-trainer_teensy_base_pcb`
wirelength 771.119 -> 771.286 mm after the issue #6 protected/net-class via
fixes, `0006_NiMH-Charger_NiMH Charger` 785.202 -> 783.398 mm, D3-A
`0052_breakout-boards_50-to-100` 116.238 -> 136.002 mm and
`0083_DustSensorShield_DustSensorShield` 580.969 -> 613.921 mm. All four keep
Clean Pass, routability and potential unchanged.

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
pruning/cycle build (single-thread, 20 s timeout), no fixture that completed in
the baseline changed exit code, routed count or DRC count; 33 baseline-timeout
fixtures completed within 20 s (baseline timeouts 57 -> 24 over the same run)
and total wall time on the 176 fixtures completed by both fell about 21.5%. On
the 100 fixtures still unrouted or timed out after that pruning/cycle pass, the
final refinement/conflict-guard build had zero regressions, completed 28
baseline timeouts, and improved all four `DAC2020_bm06` variants from 52/57 to
57/57. A 20-fixture default-thread comparison also had zero regressions,
including the `bm06` and `Issue558` completion gains above.

### Failed-set oscillation and alternate window repair

This increment was measured against the `finalmain` baseline (main `54dfda8`)
with a release build and the same harness/container. Failure fixtures ran plain
default routing (`-de ... -do ... -drc ...`); the determinism-relevant counter is
A* nodes, since wall clocks are load-sensitive. Routed counts and DRC are
unchanged on every fixture: default window rounds now stop when their promoted
order repeats, and oscillation detection only acts on non-improving repeated or
alternating failed sets.

| Fixture | Routed (base -> new) | New-copper / fixed-input DRC | A* nodes (base -> new) |
|---------|----------------------|------------------------------|------------------------|
| `Issue508-SMD-routing-issue-demo.dsn` | 4/6 -> 4/6 | 0 / 0 -> 0 / 0 | 7,227,286 -> 5,115,624 (-29%) |
| `PCBench-retroreflectors-CONGFLOCK.dsn` | 5/10 -> 5/10 | 0 / 9 -> 0 / 9 | 182,088 -> 91,194 (-50%) |
| `Issue508-DAC2020_bm06.dsn` | 82/89 -> 82/89 | 0 / 0 -> 0 / 0 | 63,453,166 -> 49,448,954 (-22%) |
| `Issue558-dev-board.dsn` | 94/94 -> 94/94 | 0 / 0 -> 0 / 0 | 157,072,166 -> 153,556,332 (-2.2%) |
| `PCBench-SMDBreakouts-smd-breakout-quad.dsn` | 64/64 -> 64/64 | 0 / 0 -> 0 / 0 | 1,284,583 -> 1,284,583 (identical) |
| `Issue508-DAC2020_bm07.dsn` | 86/86 -> 86/86 | 0 / 0 -> 0 / 0 | 35,316,205 -> 35,316,205 (identical) |
| `Bga-escape-false-positive-garland-4layer.dsn` | 38/38 -> 38/38 | 0 / 0 -> 0 / 0 | 32,688,591 -> 32,688,591 (identical) |

`BGA_Escape_Test_HARD_v2.dsn` and `Bga-partial-escape-garland-4layer.dsn` did not
complete within a 300 s cap under the concurrent load and are not part of the
comparison.

Oscillation spin configuration (`stagnation_round_limit=0`,
`negotiation_rounds=10`, alternates off) versus the baseline binary:

| Fixture | Rounds (base -> new) | Passes | A* nodes | Routed / DRC |
|---------|----------------------|--------|----------|--------------|
| SMD demo | 10 -> 3 | 39 -> 11 | 18,514,553 -> 5,115,624 | 4/6, 0 DRC both |
| CONGFLOCK | 10 -> 3 | 40 -> 12 | 282,363 -> 91,194 | 5/10, 9 fixed-input DRC both |

The new runs report `negotiation_stopped: "oscillation"` (pattern `repeated`,
2 matches at round 3, 2 and 5 failed connections). With
`oscillation_detection=false` CONGFLOCK returns to 10 rounds and 40 passes. At
the default `stagnation_round_limit=2`, both fixtures stop with the existing
`"stagnation"` reason at round 3, matching the baseline.

Opt-in alternate window repair (`window_repair_alternates=true`) attempted 22
trials on the SMD demo, 25 on CONGFLOCK and 27 on `bm06` and recovered zero
connections on any fixture; A* nodes rose from 5,115,624 to 19,285,961 (SMD),
91,194 to 364,824 (CONGFLOCK), 49,448,954 to 73,493,372 (`bm06`) and
153,556,332 to 163,085,438 (`Issue558`, alternates ran on a coarse attempt).
`bga_fp` entered no repair. The opt-in default is therefore off; the variants
and their `routing.window_repair_variants` counters remain available.

A pre-merge D3-B split run (10 boards, same harness and KiCad 9.0.8)
was 10/10 Clean Pass and field-identical to `finalmain_d3b` (mean wall 6.72 ->
5.94 s under load). The D3-C hard-board run reached `0400`, `0423`, `0448` and
`0473` clean (`0473` 92/92 Clean Pass) before being stopped for the PR; full
247/D* validation, including `0496`, `0599`, `0626` and `0083`, runs as the
post-merge validation.

## Scoring method

For each board `score.py` does the following:

1. Runs `kicad-cli pcb drc --format json --severity-all` on the routed board and
   on the bare input board with the matching project rules.
2. Treats KiCad's `unconnected_items` as error-severity "Missing connection
   between items" records and promotes `track_dangling`, `via_dangling` and
   `net_conflict` warnings. This matches `drc_severity_mode:
   errors_and_promoted`. The unconnected list is the ratsnest MST edge count,
   so `pad_groups(net) = 1 + open_edges(net)`; `routability` and `success`
   therefore match the official pad-group definition, and the pad-group total
   includes single-pad nets as well as routable nets.
3. Counts a DRC record against every net it mentions, or `<orphan>` when it
   names none, matching `DRCUtils` for the reward's log-per-net term.
4. Reads board metadata from KiCad: Edge.Cuts bbox, pad-net count, board net
   count, track/via counts and wirelength.
5. Evaluates the potential terms in `PotentialReward.potential` order:
   completion log/pad-group bonus, unconnected penalty, DRC penalty, optional
   net completion/clean terms, clean-completion bonus, wirelength and via.

`Unconn.` in the tables is the number of open required connections; KiCad
also reports each missing connection as an error-level record, so the scorer's
combined `drc_errors` count includes them while the `DRV` column in the D3-C
tables excludes missing-connection records. Pre-existing bare-board DRC
records contribute to the initial potential; they are not subtracted from the
routed clean-pass count, which requires zero error-level records on the routed
board itself.

The local DRC kernel is the stock KiCad 9.0.8 AppImage. It is not PCBWorld
Engine's patched fork of that version. The official Engine lifts KiCad's
per-type DRC report caps and patches PNS determinism. No board in this run hit
the cap (the D3-C preparation's `make_guide` log reports `truncated: false` on
every trial). All 237 D2/D3-A/D3-B final boards have zero error-level DRC
records; one D3-C board does not, as detailed above. Treat the numbers as a
reproducible local comparison, not as an official leaderboard submission made
by the PCBWorld authors.

## Dataset preparation

The harness consumes already-prepared datasets; it does not fetch PCBench or
build the Engine. The local setup followed the official scripts:

- **D2**: `tools/datagen/synthetic_generator/generate_synthetic_boards.py`
  with `--n 128 --seed 9999 --mode grid` and the official `generate_2layer_v2.sh`
  task flags (`c+w` pitch, 80-120 mm boards, 0.3 mm clearance/trace, 2.4 mm
  pads, 1.2/0.6 mm vias, two layers, 4-6 nets, 2-5 pads/net, four-pitch
  separation, legacy seed); the raw test files match the generator output
  bit-for-bit and the 128 names match `d2a.json`'s test split. Each board was
  loaded and saved once with KiCad 9 `pcbnew` to obtain the v9 `.kicad_pcb`
  and sibling `.kicad_pro`, then `engine/pcbnew_prep/make_dsn_orp_synth.py`
  produced the DSN/ORP files.
- **D3-A / D3-B**: the official `tools/datagen/pcbench_prep/` chain
  (`convert_v9.py`, `drc_fix_v9.py`, `make_guide.py --stem processed_v9
  --suffix _guide_v3`, `sort_prefix.py`, `make_dsn_orp.py`) over the PCBench
  `PCBs/` directories named by `configs/datasets/d3.json`. Three source boards
  (`kitspace_sop8breakout` and the two `rufs*` boards) had duplicate
  `Edge.Cuts` segments and were repaired with `dedupe_outline.py` before
  `drc_fix_v9.py`; the resulting D3-A set is all 99 boards. Local D3-A folders
  are renumbered `0001`-`0099` by `sort_prefix.py` after excluding the
  out-of-split corpus board `0096`, so their numeric prefix differs from the
  official `d3.json` easy list while the name suffix maps one-to-one. D3-B was
  processed in a separate root with the official medium list, so its local
  numbering is `0001`-`0010`. The upstream dataset README notes that a PCBench
  rebuild can differ from the paper snapshot in per-net track widths and
  netclass defaults on some boards; these local numbers use the rebuilt
  corpus.

- **D3-C**: the fixed 10-board `hard.test` list from `d3.json` (two-layer
  boards with more than 100 pads; the same set as PCBRouteAgent's
  `configs/board_lists/d3c_test.txt`), prepared with the same official
  `pcbench_prep` chain for those ten PCBench folders. `sort_prefix.py` numbers
  the whole 1182-board corpus, so for this subset the folders were mapped to
  their official `<NNNN>_<name>` ids from `d3.json` before `make_dsn_orp.py`.
  The local preparation used the prebuilt stock KiCad 9.0.8 AppImage for
  `kicad-cli` and `pcbnew`: `make_guide` reported `truncated: false` on every
  DRC trial for all ten boards, so the stock per-type DRC caps did not affect
  the guide widths. This 10-board subset is distinct from PCBWorld's full
  292-board D3-C split (2-8 layers).

- **D\* placement-search splits**: `bench/pcbworld/prepare_d_star.py` derives
  D2*, D3-A*, D3-B* and D3-C* as byte-preserving copies of the base data with
  key mechanical/interface/module components (and D3 parts with at least 40
  pins) locked in both DSN and KiCad PCB files; D2* fixes one deterministic
  anchor per net because its synthetic boards contain only single-pad
  footprints. The generated copies and manifests stay under the git-ignored
  `reference/pcbworld_data_d_star/`. Exact rules, zero-component boards and
  reproduction commands are in
  [bench/pcbworld](../bench/pcbworld/README.md#d-placement-search-validation).

Because the data roots are large and generated from external repositories,
they are intentionally kept out of Git.
