# PCBWorld-Bench reproduction harness

This directory runs rurouting over prepared PCBWorld-Bench splits and scores
the result without building PCBWorld's GPL Engine:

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

## Running the three splits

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
```

`--skip-route` re-scores existing SES artifacts (it keeps the routing time and
route string from a previous `results.json`). Add `--reward-config
reference/pcbworld/configs/reward/pcbworld_reward.yaml` to see the newer
shipped potential instead of the paper one.

Each output directory contains `ses/`, `routed/`, `results.json`,
`results.tsv` and `summary.json`. Routing time is the rurouting child-process
wall time, excluding conversion and DRC scoring.

The recorded v0.2.4 default run reports D3-A 98/99: the remaining board,
`0024_memsarray_mems_modules`, can only escape its MIC1 pads through
via-in-pad, which the default strict DFM policy forbids. Routing that board
with `--via_in_pad true --via_touching_pad true` restores 10/10 and zero DRC
records. The default run is the recorded benchmark result; see
[Benchmarks and performance](../../docs/benchmarks.md).

## Scoring and data preparation

For the exact scoring method, KiCad DRC caveats and dataset preparation steps,
see [Benchmarks and performance](../../docs/benchmarks.md). This README stays
focused on running the harness and reading its output.
