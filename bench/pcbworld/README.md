# PCBWorld-Bench reproduction harness

This directory runs rurouting over prepared PCBWorld-Bench splits (D2, D3-A,
D3-B and the fixed 10-board D3-C subset) and their D* placement-search
variants, and scores the result without building PCBWorld's GPL Engine:

- `run.py` routes each board with the released rurouting defaults, converts
  the SES with PCBWorld's own
  `methods/baselines/rule_based/_converters/ses_to_kicadpcb.py`, and writes
  per-board rows plus an aggregate summary.
- `score.py` implements the official scoring rubric locally: KiCad 9.0.8's
  `kicad-cli` supplies DRC records, `pcbnew` supplies board metadata, and the
  reward terms are evaluated from the paper-era
  `experiments/kdd/configs/reward/drc_dense_promoted.yaml`.
- `dedupe_outline.py` removes exact duplicate `Edge.Cuts` primitives. Three
  PCBench D3-A boards (`kitspace_sop8breakout` and the two `rufs*` boards)
  carry duplicates; the local inputs use the deduplicated copies so every
  board has one canonical outline. The helper skips non-shape `Edge.Cuts`
  markers such as `PCB_TARGET`. Older stock KiCad 9.0.2 rejected these files
  as `invalid_outline`; the 9.0.8 AppImage used for the recorded run accepts
  both forms. Point `--boards-root` at a root prepared for exactly the split
  you intend to score: the runner walks every board folder under that root.
- `prepare_d_star.py` derives the D* placement-search validation splits
  (D2*, D3-A*, D3-B*, D3-C*) from the base splits: it copies the boards and
  DSNs, locks the key immovable components in both the DSN and every copied
  `.kicad_pcb`, and writes per-split manifests. See
  [D* placement-search validation](#d-placement-search-validation).

The benchmark results, scoring method, dataset preparation and caveats are
documented in [Benchmarks and performance](../../docs/benchmarks.md). This
page covers how to run the harness.

## Requirements

- A built `target/release/rurouting` (`cargo build --release`). The default
  build includes the `gpu` feature and attempts GPU rasterization; use
  `cargo build --release --no-default-features` for a CPU-only baseline.
- A PCBWorld checkout with its `experiments/kdd/` reward configs and the SES
  converter. No Engine library or Python training dependencies are needed.
- KiCad 9.0.8 tools matching PCBWorld's pinned version. The recorded run used
  the official `kicad-9.0.8-x86_64.AppImage` bundle, which provides both
  `kicad-cli` and a Python 3.11 with the `pcbnew` module:

```bash
tar -xf kicad-9.0.8-x86_64.AppImage.tar
chmod +x kicad-9.0.8-x86_64.AppImage
./kicad-9.0.8-x86_64.AppImage --appimage-extract
export KICAD9="$PWD/squashfs-root"
export PATH="$KICAD9/bin:$PATH"
"$KICAD9/bin/kicad-cli" --version   # 9.0.8
"$KICAD9/bin/python3.11" -c 'import pcbnew; print(pcbnew.GetBuildVersion())'
```

  A PCBWorld Engine build of the patched 9.0.8 tree can be used instead by
  pointing `PATH` and `PYTHONPATH` at its `build_rl/kicad` and
  `build_rl/pcbnew` directories. The Debian 13 `kicad` package is 9.0.2 and
  is not the recorded runtime.
- `uv` to supply PyYAML to the KiCad Python interpreter:

```bash
cargo build --release
uv run --python "$KICAD9/bin/python3.11" --with pyyaml \
  bench/pcbworld/run.py --help
```

## Running the splits

Use the dataset roots prepared by the official PCBWorld scripts. For the
reported run they were:

```bash
# D2: 128 synthetic two-layer test boards
uv run --python "$KICAD9/bin/python3.11" --with pyyaml \
  bench/pcbworld/run.py --dataset d2 \
  --pcbworld-root reference/pcbworld \
  --boards-root reference/pcbworld_data/synthetic/synth_2L_v2/test \
  --dsn-root reference/pcbworld_data/synthetic/synth_2L_v2_dsn/test \
  --out reference/pcbworld_data/rurouting_results_final_d2 --split-name d2

# D3-A: 99 small PCBench boards
uv run --python "$KICAD9/bin/python3.11" --with pyyaml \
  bench/pcbworld/run.py --dataset pcbench \
  --pcbworld-root reference/pcbworld \
  --boards-root reference/pcbworld_data/pcbench/exacad_sorted \
  --dsn-root reference/pcbworld_data/pcbench/exacad_sorted_dsn \
  --out reference/pcbworld_data/rurouting_results_final_d3a --split-name d3a

# D3-B: 10 medium PCBench boards (the local run used a separate data root)
uv run --python "$KICAD9/bin/python3.11" --with pyyaml \
  bench/pcbworld/run.py --dataset pcbench \
  --pcbworld-root reference/pcbworld \
  --boards-root reference/pcbworld_data_d3b/pcbench/exacad_sorted \
  --dsn-root reference/pcbworld_data_d3b/pcbench/exacad_sorted_dsn \
  --out reference/pcbworld_data_d3b/rurouting_results_final_d3b --split-name d3b

# D3-C: the fixed 10-board hard.test subset of d3.json (a separate data root)
uv run --python "$KICAD9/bin/python3.11" --with pyyaml \
  bench/pcbworld/run.py --dataset d3c \
  --pcbworld-root reference/pcbworld \
  --boards-root reference/pcbworld_data_d3c/pcbench/exacad_sorted \
  --dsn-root reference/pcbworld_data_d3c/pcbench/exacad_sorted_dsn \
  --out reference/pcbworld_data_d3c/rurouting_results_d3c --split-name d3c
```

`--dataset d3c` is an alias for the PCBench folder layout and validates the
discovered board ids against `d3c_boards.txt`; keep the 10 boards in their own
root (missing or extra boards fail the run). D3-C membership is the
`hard.test` list in `reference/pcbworld/configs/datasets/d3.json` (the same
list as PCBRouteAgent's `configs/board_lists/d3c_test.txt`): two-layer boards
with more than 100 pads. PCBWorld's full D3-C split has 292 boards (2-8
layers); the 10-board subset is a separate evaluation set and its numbers are
not comparable with the paper's full-split D3-C table.

Prepare the D3-C roots with the official `tools/datagen/pcbench_prep/` chain
for those ten PCBench folders, mapping each to its official `<NNNN>_<name>`
folder id from `d3.json` before `make_dsn_orp.py` (the full-corpus
`sort_prefix.py` cannot be used on a ten-board subset). The local recorded run
used the prebuilt KiCad 9.0.8 AppImage for both preparation and scoring;
`make_guide` reported `truncated: false` on every trial, so the stock 9.0.8
DRC caps did not affect the guide widths. If a rerun reports
`truncated: true`, use the Engine's uncapped `kicad-cli` instead. See
[Benchmarks and performance](../../docs/benchmarks.md) for the preparation
and scoring caveats.

`--skip-route` re-scores existing SES artifacts (it keeps the routing time and
route string from a previous `results.json`). When placement outputs exist
under `--out` (`adjusted/` and `placements/`), `--skip-route` also reuses the
adjusted board and report metrics; without them it falls back to the original
board. Add `--reward-config
reference/pcbworld/configs/reward/pcbworld_reward.yaml` to see the newer
shipped potential instead of the paper one.

Each output directory contains `ses/`, `routed/`, `results.json`,
`results.tsv` and `summary.json`; with `--placement` it also contains
`placements/` and `adjusted/`. Routing time is the rurouting child-process
wall time, excluding conversion and DRC scoring.

The current 0.4.0 default run reports D2 128/128, D3-A 99/99, D3-B 10/10 and
D3-C 10/10 Clean Pass; the recorded v0.2.5 baseline (D3-C 9/10) and the
0.4.0 per-run tables are in
[Benchmarks and performance](../../docs/benchmarks.md). The
formerly trapped-pad board `0024_memsarray_mems_modules` is routed by the
automatic pad-escape neckdown fallback; no `via_in_pad` opt-in is required.
Traces that cannot keep the nominal class width are reported by the CLI
`neckdown` line.

## D* placement-search validation

The D* splits are copies of the base splits in which key immovable components
are locked, so rurouting's placement micro-adjustment can only move the parts
that are actually free to move while preserving the macro placement plan.
`prepare_d_star.py` builds them under `reference/pcbworld_data_d_star/`
(git-ignored, like the other `reference/` data).

### Preparing the D* splits

Run from the repository root (Python 3 standard library only; no KiCad or
PyYAML needed):

```bash
# canonical generation: D2* uses per-net anchors, D3* the rules below
python3 bench/pcbworld/prepare_d_star.py

# regenerate one split (existing split output requires --force)
python3 bench/pcbworld/prepare_d_star.py --splits d2 --force

# optional variants
python3 bench/pcbworld/prepare_d_star.py --splits d2 --d2-anchors none --force
python3 bench/pcbworld/prepare_d_star.py --large-part-pins 32 --force
```

The default output root is `reference/pcbworld_data_d_star`; `--out` and
`--repo-root` override it. Layout:

```text
reference/pcbworld_data_d_star/
  d2/boards/board_*.kicad_pcb, .kicad_pro, .kicad_prl   # flat D2 layout
  d2/dsn/board_*_unrouted.dsn, board_*.orp
  d3a|d3b|d3c/boards/<board>/processed_v9_guide_v3_unrouted.kicad_pcb, ...
  d3a|d3b|d3c/dsn/<board>/processed_v9_guide_v3_unrouted.dsn, ...
  manifests/{d2,d3a,d3b,d3c}.json
  manifests/summary.json
```

The `boards`/`dsn` roots keep the filenames `run.py` expects; base root
metadata files (`pcb_characteristics_exacad_sorted.csv`, `_results.json`) are
not copied. Each manifest is self-contained: `rules`, `counts`, `flags`
(`zero_fixed`, `zero_movable` and expectation markers), `patches`, and
`boards` mapping each board to its fixed entries (`ref`, `image`, `reasons`)
and `movable` reference list. Example:

```json
"boards": {
  "0001_rufs__autosave-simple_kicad_schema_and_pcb_v1": {
    "fixed": [
      {
        "ref": "P1",
        "image": "Pin_Headers:Pin_Header_Straight_1x02",
        "reasons": ["ref_prefix:P", "footprint_keyword:header"]
      }
    ],
    "movable": ["D1", "R1"],
    "fixed_count": 1,
    "movable_count": 2
  }
}
```

### Fixed-component rules

A component is fixed when any of these matches (exact tokens and refinements
are in the `prepare_d_star.py` docstring):

1. its DSN `(place ...)` already has `(lock_type position)`, or its KiCad
   footprint already has `(locked yes)`;
2. D3-A/B/C: its reference prefix (leading ASCII letters, upper-cased) is one
   of `J P JP CON CN USB HDMI SW TP H MH REF FID`;
3. D3-A/B/C: its footprint image contains a mechanical/interface/module
   keyword: `mounting hole`, `hole`, `screwhole`, `fiducial`, `logo`,
   `connector`, `header`, `socket strip`, `usb`, `rj45`, `rj12`, `microSD`,
   `card`, `barrel`, `jack`, `molex`, `terminal block`, `wire pad`,
   `SolderWirePad`, `Connect:1pin`, `castellated pad`, `IDC`, `SMA`, `Pogo`,
   `PicoBlade`, `KK-6410`, `Amphenol`, `screw terminal`, `testpoint`,
   `measurement point`, `button`, `switch`, `tactile`, `LCD`, `display`,
   `OLED`, `rf module`, `ESP32-WROOM`, `ESP-12`, `PHOTON`, `antenna`, `shield`,
   `Arduino`, `FONA`, `NRF24`, `Adafruit module`. Matching is case-insensitive
   over punctuation/camel-case tokens with plural/prefix tolerance. Documented
   refinements: `hole` ignores `through hole`/`thru hole`; `header` also
   accepts `PINHEAD`; `testpoint` also accepts a standalone `TP` boundary;
   `SMA` ignores `D_SMA*`/`Diode-SMA*` diode packages; `NRF24` also accepts
   `nRF24`;
4. D3-A/B/C: the DSN library image has at least `--large-part-pins` pins
   (default 40; pin count is the number of `(pin ...)` entries in the image);
5. D2 only: with the default `--d2-anchors per-net`, each DSN net fixes the
   component owning the lexicographically smallest `<ref>-<pin>` token, so
   every net keeps one anchor and whole-board drift is bounded. D2 has
   synthetic `SamplePad:*` footprints only, so the D3 prefix/keyword rules are
   disabled for it (`P...` references would match everything). `--d2-anchors
   none` builds the empty-fixed-set variant instead.

Locks are written as pure byte insertions: ` (lock_type position)` before the
closing parenthesis of each fixed DSN `(place ...)`, and a `(locked yes)` child
line after each matching `(footprint "<name>"` header in every copied
`.kicad_pcb` (the three project variants under `boards/<board>/` and the
unrouted copy under `dsn/<board>/`). Existing locks are preserved and count as
fixed. The script re-parses every generated DSN/PCB and verifies all
non-lock bytes are unchanged; a rerun can be audited by diffing the D* files
against their base copies.

Generated counts (247 boards, 3302 components, 1274 fixed, 2028 movable):

| split | boards | components | fixed | movable | zero fixed | zero movable |
|-------|-------:|-----------:|------:|--------:|-----------:|-------------:|
| D2* | 128 | 1750 | 654 | 1096 | 0 | 0 |
| D3-A* | 99 | 838 | 400 | 438 | 1 | 15 |
| D3-B* | 10 | 201 | 92 | 109 | 0 | 1 |
| D3-C* | 10 | 513 | 128 | 385 | 0 | 0 |

Flagged boards:

- D3-A* zero fixed: `0018_Hardware_Playground_hy_adapter` (22 `AutoGenerated`
  pads / EasyEDA footprint; no mechanical or interface match).
- D3-A* zero movable: `0003_kitspace_grove_adaptor`,
  `0004_S1G-Mod_JST_Adapter`, `0009_SmartLaserCO2-PCB_WaterCool`,
  `0013_crossover-schiit-stack_xover4schiit`,
  `0016_breakout-boards_avr-isp-x2`,
  `0019_CubeSAT-Reaction-Wheel_Edison_Motor_Servo`, `0027_ID-FIX_scanConnect`,
  `0029_espeverywhere__autosave-espeverywhere_breakout`,
  `0033_breakout-boards_swd-to-wires`, `0043_breakout-boards_swd-and-uart`,
  `0052_breakout-boards_50-to-100`, `0053_mechkeys_lfk78-jtag`,
  `0063_stlinkv2_breakout_stlink_breakout`, `0079_Inkjet_InkjetBreakout`,
  `0080_kitspace_RPi_shield` (connector/mechanical-only boards).
- D3-B* zero movable: `0007_raspberrypi-3-usb-hub_usb_hub` (all 21 parts are
  connectors or other anchorable parts).
- D2* and D3-C* have no flagged boards.

A zero-movable board still takes part in validation as a control (the search
may not move anything); a zero-fixed board can exercise movement of any part.

### Placement-search runs

`--placement` makes `run.py` pass these router flags (the exact interface):

```text
--router.placement.enabled true
--placement_report <out>/placements/<board>.json
--adjusted_dsn <out>/adjusted/<board>.dsn
--adjusted_pcb <out>/adjusted/<board>.kicad_pcb
```

Run the D* splits with the same harness (KiCad 9.0.8 `PATH` as in
[Requirements](#requirements)):

```bash
# D2*: D2 with one fixed anchor per net
uv run --python "$KICAD9/bin/python3.11" --with pyyaml \
  bench/pcbworld/run.py --dataset d2 \
  --pcbworld-root reference/pcbworld \
  --boards-root reference/pcbworld_data_d_star/d2/boards \
  --dsn-root reference/pcbworld_data_d_star/d2/dsn \
  --out reference/pcbworld_data_d_star/rurouting_results_d2_placement \
  --split-name d2 --placement

# D3-A*
uv run --python "$KICAD9/bin/python3.11" --with pyyaml \
  bench/pcbworld/run.py --dataset pcbench \
  --pcbworld-root reference/pcbworld \
  --boards-root reference/pcbworld_data_d_star/d3a/boards \
  --dsn-root reference/pcbworld_data_d_star/d3a/dsn \
  --out reference/pcbworld_data_d_star/rurouting_results_d3a_placement \
  --split-name d3a --placement

# D3-B*: same command with --boards-root .../d3b/boards and --dsn-root .../d3b/dsn
# D3-C*: --dataset d3c with .../d3c/boards and .../d3c/dsn (validates d3c_boards.txt)
```

`--router-arg` appends extra router arguments for tuning; repeat it once per
router argument (use the `--flag=value` form for flags that start with `-`):

```bash
  ... --split-name d2 --placement \
  --router-arg=--router.placement.max_candidates --router-arg=8 \
  --router-arg=--router.placement.max_movable_pins --router-arg=0
```

The router itself defaults to `--router.placement.max_movable_pins 40`:
components with more than 40 pins stay in place unless named in
`--router.placement.movable_components`; DSN/KiCad locks and
`--router.placement.fixed_components` are hard fixed. The D* fixed rules lock
parts with >= 40 pins and mechanical/interface parts, so both layers agree;
pass `--router-arg=--router.placement.max_movable_pins --router-arg=0` to
disable the router's automatic guard, or use
`--router.placement.fixed_components` / `movable_components` to override
individual references.

### Placement outputs and metrics

When the router writes `adjusted/<board>.kicad_pcb`, the harness copies the
board project to `adjusted/<board>.kicad_pro` and uses the adjusted PCB as the
base for SES conversion and for `score_board` (the routed project is copied
alongside), so SES coordinates, DRC and scoring match the adjusted placement.
The adjusted DSN is saved at `adjusted/<board>.dsn`. If the adjusted PCB is
absent (search disabled or failed), the original board is used and the run
behaves like a baseline run. `--skip-route` reuses existing placement outputs
when present (and preserves the prior placement metrics if a report is
absent); otherwise it falls back to the original board. Use a dedicated
`--out` per mode: placement outputs are keyed by board id, and a fresh
`--placement` run removes its own stale placement files before routing.

Placement metrics are read from `placements/<board>.json`: `moved_components`
(array, recorded as a count), `max_displacement_um`, `trials` (array, recorded
as a count), `accepted_trials`, and `fallback_to_baseline`. They are appended
to each `Row`/`results.tsv` row as `moved_components`, `max_displacement_um`,
`trials`, `accepted_trials` and `fallback_to_baseline` (defaults
`0`/`0.0`/`0`/`0`/`false` when no report exists; existing columns keep their
order and meaning). `summary.json` adds `mean_moved_components`,
`total_moved_components`, `mean_max_displacement_um`, `max_displacement_um`,
`mean_trials`, `total_trials`, `mean_accepted_trials`,
`total_accepted_trials`, `mean_fallback_to_baseline` and
`total_fallback_to_baseline`; means use `ok` rows, totals/max use all rows,
and all are zero without reports.

## Scoring and data preparation

For the exact scoring method, KiCad DRC caveats and dataset preparation steps,
see [Benchmarks and performance](../../docs/benchmarks.md). This README stays
focused on running the harness and reading its output.
