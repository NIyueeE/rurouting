# Benchmarks and performance

> English | [简体中文](benchmarks.zh.md)

This page records measured results. The router design is in
[Router architecture](router.md), and the harness commands are in
[bench/pcbworld/README.md](../bench/pcbworld/README.md). For the mechanisms
behind the numbers, see [Performance notes](performance-notes.md).

## PCBWorld-Bench

Local runs cover all three official PCBWorld-Bench splits: D2 (128 synthetic
two-layer boards, official `generate_2layer_v2` task parameters, seed 9999),
D3-A (all 99 small real `PCBench` boards) and D3-B (all 10 medium real
`PCBench` boards). Boards were generated or preprocessed with the official
chain. Split membership matches the official test lists (D2 is the 128-board
`d2a.json` test split; D3-A is the 99-board easy list and D3-B the 10-board
medium list in `d3.json`). Three D3-A boards (`kitspace_sop8breakout` and the
two `rufs*` boards) had duplicate `Edge.Cuts` segments and were repaired with
the helper in `bench/pcbworld/`. A fourth source board
(`firefly-jar_solar_lamp`) also carries one duplicate primitive but was left
unchanged. These edits only remove duplicate primitives, not geometry.

Each board was routed from its DSN with the matching unrouted `.kicad_pcb` and
`.kicad_pro` supplements under default router settings: the `45_degree` angle
rule, the strict via DFM defaults (`via_in_pad` and `via_touching_pad` off,
250 um hole clearances), optimizer, four negotiation rounds, automatic grid
refinement, 20 logical CPUs, and default GPU obstacle-map rasterization with
CPU fallback. The SES was converted with PCBWorld's `ses_to_kicadpcb.py` and
scored with the stock KiCad 9.0.8 AppImage. Clean Pass means every connection
is routed and no error-level DRC violation remains. Routability is the routed
share of required connections. Potential gain uses the paper-era
`drc_dense_promoted` reward and the independent equivalent scorer in
`bench/pcbworld/score.py`.

| Split | Boards | Clean Pass | DRC errors | Routability | Pot. | Mean WL | Mean vias | Mean time |
|-------|--------|------------|------------|-------------|------|---------|-----------|-----------|
| D2, synthetic | 128 | 128/128 (100%) | 0 | 1.00 | 17.25 | 341.5 mm | 3.80 | 1.44 s |
| D3-A, real | 99 | 98/99 (98.99%) | 2 | 0.998 | 23.66 | 122.7 mm | 2.87 | 1.61 s |
| D3-B, real | 10 | 10/10 (100%) | 0 | 1.00 | 66.05 | 437.8 mm | 17.7 | 4.72 s |

All 236 passing boards route every connection with zero error-level KiCad DRC
records. The single failure, D3-A `0024_memsarray_mems_modules`, leaves two
connections open because its SMD pads can only escape through via-in-pad; its
two DRC records are those two missing connections, not clearance violations.
With `via_in_pad` and `via_touching_pad` explicitly enabled, that board routes
10/10 with zero DRC records. The harness and exact reproduction commands are in
[`bench/pcbworld/README.md`](../bench/pcbworld/README.md).

Published peer rows below are from PCBWorld v1.2.2 / arXiv:2607.05915 Table 3.
They were not rerun locally. Each cell is `CP / Pot. / Rout. / Time (s)` for the
D2, D3-A and D3-B columns. The local row is the v0.2.4 codebase rerun; the
default GPU-capable build rasterized obstacle maps on the container's NVIDIA
GeForce RTX 2060 through Vulkan. The earlier v0.2.3 record used CPU obstacle
maps because the container could not create a GPU device, so the time columns
are not directly comparable across those two records. It uses the paper's
reward and is not an official leaderboard submission. Local times are process
wall time on the 20-logical-CPU container and not directly comparable to the
paper's engine and hardware.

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
| **rurouting (v0.2.4, local)** | **1.00 / 17.25 / 1.00 / 1.44** | **0.99 / 23.66 / 0.998 / 1.61** | **1.00 / 66.05 / 1.00 / 4.72** |

In this local reproduction, the default build matches or beats the published
best Clean Pass and Potential gain in every split. Its D2 runtime is still
slower than the fastest published D2 baselines, and local times are not
directly comparable across implementations.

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
Vulkan 1.4.357), the default GPU path is attempted whenever the feature and a
usable adapter are present; there is no size or timing cutoff. On the D3-B
benchmark board `0004_MOD-MPU9150_mod-mpu9150`, two default-thread runs took
15.34/15.51 s with the CPU-only build and 13.95/14.11 s with the GPU feature
(26 obstacle maps rasterized), with byte-identical SES output. On small boards
the one-time GPU device and pipeline initialization (about 0.23-0.30 s per
process) can exceed the map work; in a 12-board sample the GPU was faster only
on that large board. A* and DRC still run on the CPU.

The full 237-board rerun on the v0.2.4 codebase finished with D2 128/128,
D3-A 98/99 and D3-B 10/10 Clean Pass. The only failure is
`0024_memsarray_mems_modules` on D3-A; its two DRC records are its two missing
connections, not clearance violations. The run used GPU obstacle maps on the
NVIDIA GeForce RTX 2060 (Vulkan). Mean wall time was 1.44 s (D2), 1.61 s
(D3-A) and 4.72 s (D3-B); the v0.2.3 record used CPU maps after GPU device
creation failed, so those times are not directly comparable. The default
45-degree rule raised mean wirelength from 325.0 to 341.5 mm on D2, from 117.0
to 122.7 mm on D3-A and from 418.0 to 437.8 mm on D3-B; D2 and D3-B potential
and routability are unchanged, while D3-A loses the two open connections and
0.0675 mean potential. In an isolated opt-in rerun with `via_in_pad` and
`via_touching_pad` explicitly enabled, `0024_memsarray_mems_modules` routes
10/10 with zero DRC records. See [Performance notes](performance-notes.md) for
the pad-escape explanation.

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

The local DRC kernel is the stock KiCad 9.0.8 AppImage. It is not PCBWorld
Engine's patched fork of that version. The official Engine lifts KiCad's
per-type DRC report caps and patches PNS determinism. No board in this run hit
the cap, and the final boards have no error-level DRC records except the two
missing connections on the single unrouted D3-A board. Treat the numbers as a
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

Because the data roots are large and generated from external repositories,
they are intentionally kept out of Git.
