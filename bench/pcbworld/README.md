# PCBWorld-Bench reproduction harness

This directory runs rurouting over prepared PCBWorld-Bench splits and scores
the result without building PCBWorld's private GPL Engine:

- `run.py` routes each board with the released rurouting defaults, converts
  the SES with PCBWorld's own
  `methods/baselines/rule_based/_converters/ses_to_kicadpcb.py`, and writes
  per-board rows plus an aggregate summary.
- `score.py` implements the official scoring rubric locally: KiCad 9's
  `kicad-cli` supplies DRC records, `pcbnew` supplies board metadata, and the
  reward terms are evaluated from the paper-era
  `experiments/kdd/configs/reward/drc_dense_promoted.yaml`.
- `dedupe_outline.py` removes exact duplicate `Edge.Cuts` primitives. Three
  PCBench D3-A boards carry duplicates that stock KiCad 9.0.2 rejects as
  `invalid_outline`; removing them lets the official preprocessing chain keep
  all 99 D3-A boards.

The reported Table 3 comparison uses the paper's reward, not the newer
`configs/reward/pcbworld_reward.yaml` shipped in PCBWorld v1.2.2. The harness
defaults to the former; pass `--reward-config` to score with another rule.

## Requirements

- A built `target/release/rurouting`.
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

## What `score.py` mirrors

For each board it:

1. Runs `kicad-cli pcb drc --format json --severity-all` on the routed board and
   on the bare input board with the matching project rules.
2. Treats KiCad's `unconnected_items` as error-severity "Missing connection
   between items" records and promotes `track_dangling`, `via_dangling` and
   `net_conflict` warnings, matching `drc_severity_mode: errors_and_promoted`.
3. Counts a DRC record against every net it mentions (or `<orphan>` when it
   names none), exactly as `DRCUtils` does for the reward's log-per-net term.
4. Reads board metadata from KiCad: Edge.Cuts bbox, pad-net
   count, board net count, track/via counts and wirelength.
5. Evaluates the potential terms in `PotentialReward.potential` order:
   completion log/pad-group bonus, unconnected penalty, DRC penalty, optional
   net completion/clean terms, clean-completion bonus, wirelength and via.

The local DRC kernel is stock KiCad 9.0.2 rather than PCBWorld Engine's patched
KiCad 9.0.8. The official Engine lifts KiCad's per-type DRC report caps and
patches PNS determinism; this harness records no board where the caps matter
and the final reported runs all contain zero error-level DRC records. Treat the
numbers as a reproducible local comparison, not as an official leaderboard
submission made by the PCBWorld authors.

## Reproducing the prepared datasets

The harness consumes already-prepared datasets; it does not fetch PCBench or
build the Engine. The local setup followed the official scripts:

- **D2**: `tools/datagen/synthetic_generator/generate_synthetic_boards.py`
  with `--n 128 --seed 9999 --mode grid` and the official `generate_2layer_v2.sh`
  task flags (`c+w` pitch, 80–120 mm boards, 0.3 mm clearance/trace, 2.4 mm
  pads, 1.2/0.6 mm vias, two layers, 4–6 nets, 2–5 pads/net, four-pitch
  separation, legacy seed). Each board was loaded and saved once with KiCad 9
  `pcbnew` to obtain the v9 `.kicad_pcb` and sibling `.kicad_pro`, then
  `engine/pcbnew_prep/make_dsn_orp_synth.py` produced the DSN/ORP files.
- **D3-A / D3-B**: the official `tools/datagen/pcbench_prep/` chain
  (`convert_v9.py`, `drc_fix_v9.py`, `make_guide.py --stem processed_v9
  --suffix _guide_v3`, `sort_prefix.py`, `make_dsn_orp.py`) over the PCBench
  `PCBs/` directories named by `configs/datasets/d3.json`. Three source boards
  had duplicate `Edge.Cuts` segments and were repaired with
  `dedupe_outline.py` before `drc_fix_v9.py`; the resulting D3-A set is all 99
  boards. D3-B was processed in a separate root so its local numbering starts
  at `0001`.

Because the data roots are large and generated from external repositories,
they are intentionally kept out of Git.
