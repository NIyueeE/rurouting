# PCBWorld-Bench 复现工具

这个目录负责在准备好的 PCBWorld-Bench split 上运行 rurouting，并在不编译
PCBWorld 私有 GPL Engine 的情况下评分：

- `run.py` 使用发布版 rurouting 默认配置逐板布线，用 PCBWorld 自己的
  `methods/baselines/rule_based/_converters/ses_to_kicadpcb.py` 转回 KiCad 板，
  写出逐板结果和汇总。
- `score.py` 在本地复现官方评分口径:`kicad-cli` 提供 DRC 记录,`pcbnew` 提供
  板级元数据,按论文时期的
  `experiments/kdd/configs/reward/drc_dense_promoted.yaml` 计算奖励项。
- `dedupe_outline.py` 移除完全相同的 `Edge.Cuts` 图元。PCBench 的 D3-A 中有
  3 个板带重复轮廓段,本机 KiCad 9.0.2 会以 `invalid_outline` 拒绝它们;去重后
  官方预处理链可以保留全部 99 个 D3-A 板。

README 中 Table 3 对照使用论文 reward,而不是 PCBWorld v1.2.2 当前默认的
`configs/reward/pcbworld_reward.yaml`。本工具默认使用前者;可用
`--reward-config` 切换到其他规则。

## 依赖

- 已构建的 `target/release/rurouting`。
- 一个包含 `experiments/kdd/` 奖励配置和 SES 转换器的 PCBWorld checkout。
  不需要编译 Engine,也不需要训练侧的 Python 依赖。
- KiCad 9 系统工具:`PATH` 上的 `kicad-cli`,以及可 `import pcbnew` 的
  `python3`。Debian/Ubuntu 上可用 `sudo apt-get install kicad`(Debian 13
  版本为 9.0.2)。
- 用 `uv` 给系统解释器补 PyYAML:

```bash
cargo build --release
uv run --python /usr/bin/python3 --with pyyaml \
  bench/pcbworld/run.py --help
```

## 运行三个 split

数据根目录由官方 PCBWorld 脚本生成。本次报告使用的路径是:

```bash
# D2:128 个合成 2 层测试板
uv run --python /usr/bin/python3 --with pyyaml \
  bench/pcbworld/run.py --dataset d2 \
  --pcbworld-root reference/pcbworld \
  --boards-root reference/pcbworld_data/synthetic/synth_2L_v2/test \
  --dsn-root reference/pcbworld_data/synthetic/synth_2L_v2_dsn/test \
  --out reference/pcbworld_data/rurouting_results_final_d2 --split-name d2

# D3-A:99 个小 PCBench 板
uv run --python /usr/bin/python3 --with pyyaml \
  bench/pcbworld/run.py --dataset pcbench \
  --pcbworld-root reference/pcbworld \
  --boards-root reference/pcbworld_data/pcbench/exacad_sorted \
  --dsn-root reference/pcbworld_data/pcbench/exacad_sorted_dsn \
  --out reference/pcbworld_data/rurouting_results_final_d3a --split-name d3a

# D3-B:10 个中等 PCBench 板(本地使用独立数据根)
uv run --python /usr/bin/python3 --with pyyaml \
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

## `score.py` 复现了什么

每个板会:

1. 对已布线板和未布线输入板分别运行
   `kicad-cli pcb drc --format json --severity-all`,使用匹配的工程规则。
2. 把 KiCad 的 `unconnected_items` 视为 error 级 “Missing connection between
   items”,并提升 `track_dangling`、`via_dangling`、`net_conflict` 警告,对应
   `drc_severity_mode: errors_and_promoted`。
3. 对每条 DRC 记录提及的每个网络各计一次(没有网络归入 `<orphan>`),与奖励
   log-per-net 项的 `DRCUtils` 行为一致。
4. 从 KiCad 读取板级元数据:Edge.Cuts bbox、有焊盘的网络数、板级网络数、
   走线/过孔数和线长。
5. 按 `PotentialReward.potential` 的顺序计算:completion log/pad-group 奖励、
   unconnected 惩罚、DRC 惩罚、可选 net completion/clean 项、
   clean-completion 奖励、线长与过孔。

本地 DRC 内核是 stock KiCad 9.0.2,不是 PCBWorld Engine 的 patched KiCad
9.0.8。官方 Engine 解除了 KiCad 按类型限制的 DRC 报告上限并修补了 PNS
确定性;本报告中的板没有触发上限问题,最终结果的所有 error 级 DRC 也为 0。
这些数字应视为可复现的本地对照,不是 PCBWorld 作者官方排行榜提交。

## 数据准备

本工具消费已准备的数据,不会下载 PCBench 或编译 Engine。本地的准备流程沿用
官方脚本:

- **D2**:`tools/datagen/synthetic_generator/generate_synthetic_boards.py`
  使用 `--n 128 --seed 9999 --mode grid` 及官方 `generate_2layer_v2.sh` 的任务
  参数(`c+w` pitch、80–120 mm 板、0.3 mm 间距/线宽、2.4 mm 焊盘、
  1.2/0.6 mm 过孔、两层、4–6 个网络、每网 2–5 个焊盘、four-pitch 分隔、
  legacy seed)。每个板用 KiCad 9 `pcbnew` 加载并保存一次,得到 v9
  `.kicad_pcb` 与同目录 `.kicad_pro`;随后由
  `engine/pcbnew_prep/make_dsn_orp_synth.py` 生成 DSN/ORP。
- **D3-A / D3-B**:对 `configs/datasets/d3.json` 指定的 PCBench `PCBs/` 目录运行
  官方 `tools/datagen/pcbench_prep/` 链路(`convert_v9.py`、
  `drc_fix_v9.py`、`make_guide.py --stem processed_v9 --suffix _guide_v3`、
  `sort_prefix.py`、`make_dsn_orp.py`)。三个源板的 `Edge.Cuts` 有重复线段,
  在 `drc_fix_v9.py` 前用 `dedupe_outline.py` 修复;修复后 D3-A 为全部 99 个板。
  D3-B 在独立根目录处理,所以本地编号从 `0001` 开始。

这些数据根目录很大且由外部仓库生成,因此不纳入 Git。
