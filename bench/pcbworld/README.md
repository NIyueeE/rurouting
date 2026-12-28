# PCBWorld-Bench reproduction harness

This directory runs rurouting over prepared PCBWorld-Bench splits and scores
the result without building PCBWorld's GPL Engine:

- `run.py` routes each board with the released rurouting defaults, converts
  the SES with PCBWorld's own
  `methods/baselines/rule_based/_converters/ses_to_kicadpcb.py`, and writes
  per-board rows plus an aggregate summary.
- `score.py` implements the official scoring rubric locally: KiCad 9's
  `kicad-cli` supplies DRC records, `pcbnew` supplies board metadata, and the
  reward terms are evaluated from the paper-era
  `experiments/kdd/configs/reward/drc_dense_promoted.yaml`.
- `dedupe_outline.py` removes exact duplicate `Edge.Cuts` primitives. Three
  PCBench D3-A boards (`kitspace_sop8breakout` and the two `rufs*` boards)
  carry duplicates that stock KiCad 9.0.2 rejects as `invalid_outline`;
  removing them lets the official preprocessing chain keep all 99 D3-A
  boards. The helper skips non-shape `Edge.Cuts` markers such as `PCB_TARGET`.
  Point `--boards-root` at a root prepared for exactly the split you intend to
  score: the runner walks every board folder under that root.

The benchmark results, scoring method, dataset preparation and caveats are
documented in [Benchmarks and performance](../../docs/benchmarks.md). This
page covers how to run the harness.

## Requirements

- A built `target/release/rurouting` (`cargo build --release`). The default
  build includes the `gpu` feature and attempts GPU rasterization; use
  `cargo build --release --no-default-features` for a CPU-only baseline.
- A PCBWorld checkout with its `experiments/kdd/` reward configs and the SES
  converter. No Engine library or Python training dependencies are needed.
- KiCad 9 system tools: `kicad-cli` on `PATH` and a `python3` that imports
  `pcbnew`. On Debian/Ubuntu: `sudo apt-get install kicad` (9.0.2 in Debian 13).
- `uv` to supply PyYAML to the system interpreter:

```bash
cargo build --release
uv run --python /usr/bin/python3 --with pyyaml \
  bench/pcbworld/run.py --help
```

## Running the three splits

Use the dataset roots prepared by the official PCBWorld scripts. For the
reported run they were:

```bash
# D2: 128 synthetic two-layer test boards
uv run --python /usr/bin/python3 --with pyyaml \
  bench/pcbworld/run.py --dataset d2 \
  --pcbworld-root reference/pcbworld \
  --boards-root reference/pcbworld_data/synthetic/synth_2L_v2/test \
  --dsn-root reference/pcbworld_data/synthetic/synth_2L_v2_dsn/test \
  --out reference/pcbworld_data/rurouting_results_final_d2 --split-name d2

# D3-A: 99 small PCBench boards
uv run --python /usr/bin/python3 --with pyyaml \
  bench/pcbworld/run.py --dataset pcbench \
  --pcbworld-root reference/pcbworld \
  --boards-root reference/pcbworld_data/pcbench/exacad_sorted \
  --dsn-root reference/pcbworld_data/pcbench/exacad_sorted_dsn \
  --out reference/pcbworld_data/rurouting_results_final_d3a --split-name d3a

# D3-B: 10 medium PCBench boards (the local run used a separate data root)
uv run --python /usr/bin/python3 --with pyyaml \
  bench/pcbworld/run.py --dataset pcbench \
  --pcbworld-root reference/pcbworld \
  --boards-root reference/pcbworld_data_d3b/pcbench/exacad_sorted \
  --dsn-root reference/pcbworld_data_d3b/pcbench/exacad_sorted_dsn \
  --out reference/pcbworld_data_d3b/rurouting_results_final_d3b --split-name d3b
```

`--skip-route` re-scores existing SES artifacts (it keeps the routing time and
route string from a previous `results.json`). Add `--reward-config
reference/pcbworld/configs/reward/pcbworld_reward.yaml` to see the newer
shipped potential instead of the paper one.

Each output directory contains `ses/`, `routed/`, `results.json`,
`results.tsv` and `summary.json`. Routing time is the rurouting child-process
wall time, excluding conversion and DRC scoring.

## Scoring and data preparation

For the exact scoring method, KiCad DRC caveats and dataset preparation steps,
see [Benchmarks and performance](../../docs/benchmarks.md). This README stays
focused on running the harness and reading its output.
