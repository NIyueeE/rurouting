# PCBWorld-Bench 复现工具

这个目录负责在准备好的 PCBWorld-Bench split 上运行 rurouting，并在不编译
PCBWorld 的 GPL Engine 的情况下评分：

- `run.py` 使用发布版 rurouting 默认配置逐板布线，用 PCBWorld 自己的
  `methods/baselines/rule_based/_converters/ses_to_kicadpcb.py` 转回 KiCad 板，
  写出逐板结果和汇总。
- `score.py` 在本地复现官方评分口径:KiCad 9.0.8 的 `kicad-cli` 提供 DRC 记录,
  `pcbnew` 提供板级元数据,按论文时期的
  `experiments/kdd/configs/reward/drc_dense_promoted.yaml` 计算奖励项。
- `dedupe_outline.py` 移除完全相同的 `Edge.Cuts` 图元。PCBench 的 D3-A 中有
  3 个板(`kitspace_sop8breakout` 与两个 `rufs*` 板)带重复轮廓段;本地输入
  使用去重后的副本,使每个板只有一份规范轮廓。该脚本会跳过 `PCB_TARGET`
  等非形状 `Edge.Cuts` 标记。较早的 stock KiCad 9.0.2 会以 `invalid_outline`
  拒绝这些文件;本次记录使用的 9.0.8 AppImage 两种形式都能加载。
  `--boards-root` 必须指向只包含目标 split 的已准备根目录:运行器会遍历该
  根目录下的每个板文件夹。

基准结果、评分方法、数据准备与边界说明记录在
[基准与性能](../../docs/benchmarks.zh.md)。本页只说明如何运行工具。

## 依赖

- 已构建的 `target/release/rurouting`(`cargo build --release`)。默认构建包含
  `gpu` feature 并会尝试 GPU 栅格化;做 CPU-only 对照时用
  `cargo build --release --no-default-features`。
- 一个包含 `experiments/kdd/` 奖励配置和 SES 转换器的 PCBWorld checkout。
  不需要编译 Engine,也不需要训练侧的 Python 依赖。
- 与 PCBWorld 固定版本一致的 KiCad 9.0.8 工具。本次记录使用官方
  `kicad-9.0.8-x86_64.AppImage` 包,它同时提供 `kicad-cli` 和带 `pcbnew`
  模块的 Python 3.11:

```bash
tar -xf kicad-9.0.8-x86_64.AppImage.tar
chmod +x kicad-9.0.8-x86_64.AppImage
./kicad-9.0.8-x86_64.AppImage --appimage-extract
export KICAD9="$PWD/squashfs-root"
export PATH="$KICAD9/bin:$PATH"
"$KICAD9/bin/kicad-cli" --version   # 9.0.8
"$KICAD9/bin/python3.11" -c 'import pcbnew; print(pcbnew.GetBuildVersion())'
```

  也可以使用 PCBWorld Engine 打补丁的 9.0.8 构建,把 `PATH` 与 `PYTHONPATH`
  指向其 `build_rl/kicad` 与 `build_rl/pcbnew` 目录。Debian 13 的 `kicad`
  包是 9.0.2,不是记录使用的运行时。
- 用 `uv` 给 KiCad 的 Python 解释器补 PyYAML:

```bash
cargo build --release
uv run --python "$KICAD9/bin/python3.11" --with pyyaml \
  bench/pcbworld/run.py --help
```

## 运行三个 split

数据根目录由官方 PCBWorld 脚本生成。本次报告使用的路径是:

```bash
# D2:128 个合成 2 层测试板
uv run --python "$KICAD9/bin/python3.11" --with pyyaml \
  bench/pcbworld/run.py --dataset d2 \
  --pcbworld-root reference/pcbworld \
  --boards-root reference/pcbworld_data/synthetic/synth_2L_v2/test \
  --dsn-root reference/pcbworld_data/synthetic/synth_2L_v2_dsn/test \
  --out reference/pcbworld_data/rurouting_results_final_d2 --split-name d2

# D3-A:99 个小 PCBench 板
uv run --python "$KICAD9/bin/python3.11" --with pyyaml \
  bench/pcbworld/run.py --dataset pcbench \
  --pcbworld-root reference/pcbworld \
  --boards-root reference/pcbworld_data/pcbench/exacad_sorted \
  --dsn-root reference/pcbworld_data/pcbench/exacad_sorted_dsn \
  --out reference/pcbworld_data/rurouting_results_final_d3a --split-name d3a

# D3-B:10 个中等 PCBench 板(本地使用独立数据根)
uv run --python "$KICAD9/bin/python3.11" --with pyyaml \
  bench/pcbworld/run.py --dataset pcbench \
  --pcbworld-root reference/pcbworld \
  --boards-root reference/pcbworld_data_d3b/pcbench/exacad_sorted \
  --dsn-root reference/pcbworld_data_d3b/pcbench/exacad_sorted_dsn \
  --out reference/pcbworld_data_d3b/rurouting_results_final_d3b --split-name d3b
```

`--skip-route` 复用已有 SES 重新评分,并保留上次 `results.json` 中的布线时间和
布线计数。加 `--reward-config
reference/pcbworld/configs/reward/pcbworld_reward.yaml` 可查看较新的 shipped
potential,而不是论文口径。

每个输出目录包含 `ses/`、`routed/`、`results.json`、`results.tsv` 和
`summary.json`。布线时间是 rurouting 子进程墙钟时间,不包含转换和 DRC 评分。

记录中的 v0.2.4 默认运行 D3-A 为 98/99:剩余板
`0024_memsarray_mems_modules` 的 MIC1 焊盘只能通过盘内过孔逃逸,而默认严格
DFM 策略禁止这样做。用 `--via_in_pad true --via_touching_pad true` 单独运行
该板可恢复 10/10 与 0 DRC 记录。默认运行才是记录中的基准结果;详见
[基准与性能](../../docs/benchmarks.zh.md)。

## 评分与数据准备

精确评分方法、KiCad DRC 边界说明和数据准备步骤见
[基准与性能](../../docs/benchmarks.zh.md)。本 README 只覆盖工具运行与输出。
