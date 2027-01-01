# PCBWorld-Bench 复现工具

这个目录负责在准备好的 PCBWorld-Bench split（D2、D3-A、D3-B 以及固定的
10 板 D3-C 子集）及其 D* 布局搜索变体上运行 rurouting，并在不编译 PCBWorld
的 GPL Engine 的情况下评分：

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
- `prepare_d_star.py` 从基础 split 派生 D* 布局搜索验证集（D2*、D3-A*、
  D3-B*、D3-C*）：复制板子与 DSN，在 DSN 和每个复制的 `.kicad_pcb` 中锁定
  关键不可动元件，并为每个 split 写出 manifest。见
  [D* 布局搜索验证](#d-布局搜索验证)。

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

## 运行 split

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

# D3-C:d3.json hard.test 的固定 10 板子集(独立数据根)
uv run --python "$KICAD9/bin/python3.11" --with pyyaml \
  bench/pcbworld/run.py --dataset d3c \
  --pcbworld-root reference/pcbworld \
  --boards-root reference/pcbworld_data_d3c/pcbench/exacad_sorted \
  --dsn-root reference/pcbworld_data_d3c/pcbench/exacad_sorted_dsn \
  --out reference/pcbworld_data_d3c/rurouting_results_d3c --split-name d3c
```

`--dataset d3c` 是 PCBench 目录布局的别名,并按 `d3c_boards.txt` 校验发现的
板 id;把这 10 块板放在独立根目录中(缺失或多余的板会让运行失败)。D3-C 成员
是 `reference/pcbworld/configs/datasets/d3.json` 中的 `hard.test` 列表(与
PCBRouteAgent 的 `configs/board_lists/d3c_test.txt` 相同):超过 100 焊盘的
两层板。PCBWorld 的完整 D3-C split 有 292 块板(2-8 层);10 板子集是单独的
评测集,其数字不能与论文完整 D3-C split 的数字直接比较。

用官方 `tools/datagen/pcbench_prep/` 链处理这 10 个 PCBench 文件夹即可准备
D3-C 根目录;在 `make_dsn_orp.py` 之前要把它们映射到 `d3.json` 中官方的
`<NNNN>_<name>` 文件夹 id(全语料的 `sort_prefix.py` 不能用于 10 板子集)。
本地记录的准备与评分都使用预编译的 KiCad 9.0.8 AppImage;`make_guide` 的
每次试验都报告 `truncated: false`,因此 stock 9.0.8 的 DRC 截断没有影响
guide 宽度。若重跑出现 `truncated: true`,改用 Engine 的无截断 `kicad-cli`。
准备与评分边界见[基准与性能](../../docs/benchmarks.zh.md)。

`--skip-route` 复用已有 SES 重新评分,并保留上次 `results.json` 中的布线时间和
布线计数。若 `--out` 下已存在布局输出(`adjusted/` 与 `placements/`),
`--skip-route` 也会复用调整后的板与报告指标;否则回退到原始板。加
`--reward-config
reference/pcbworld/configs/reward/pcbworld_reward.yaml` 可查看较新的 shipped
potential,而不是论文口径。

每个输出目录包含 `ses/`、`routed/`、`results.json`、`results.tsv` 和
`summary.json`;使用 `--placement` 时还包含 `placements/` 与 `adjusted/`。
布线时间是 rurouting 子进程墙钟时间,不包含转换和 DRC 评分。

当前 0.4.0 默认运行 D2 128/128、D3-A 99/99、D3-B 10/10、D3-C 10/10
Clean Pass;记录中的 v0.2.5 基线(D3-C 9/10)与 0.4.0 的分轮表见
[基准与性能](../../docs/benchmarks.zh.md)。原先被困焊盘的
`0024_memsarray_mems_modules` 由自动焊盘逃逸降宽回退布通,不需要显式启用
`via_in_pad`。无法保持网类标称宽度的走线会由 CLI 的 `neckdown` 行报告。

## D* 布局搜索验证

D* split 是基础 split 的副本:其中关键的不可动元件已被锁定,因此 rurouting
的布局微调只能移动真正可自由移动的器件,同时保留宏观布局方案。
`prepare_d_star.py` 将它们生成到 `reference/pcbworld_data_d_star/`(与其他
`reference/` 数据一样被 git 忽略)。

### 准备 D* split

在仓库根目录运行(只需要 Python 3 标准库,不需要 KiCad 或 PyYAML):

```bash
# 规范生成:D2* 使用逐网络锚点,D3* 使用下面的规则
python3 bench/pcbworld/prepare_d_star.py

# 只重新生成一个 split(目标已存在时需要 --force)
python3 bench/pcbworld/prepare_d_star.py --splits d2 --force

# 可选变体
python3 bench/pcbworld/prepare_d_star.py --splits d2 --d2-anchors none --force
python3 bench/pcbworld/prepare_d_star.py --large-part-pins 32 --force
```

默认输出根目录是 `reference/pcbworld_data_d_star`;`--out` 与 `--repo-root`
可以覆盖。目录布局:

```text
reference/pcbworld_data_d_star/
  d2/boards/board_*.kicad_pcb, .kicad_pro, .kicad_prl   # D2 扁平布局
  d2/dsn/board_*_unrouted.dsn, board_*.orp
  d3a|d3b|d3c/boards/<board>/processed_v9_guide_v3_unrouted.kicad_pcb, ...
  d3a|d3b|d3c/dsn/<board>/processed_v9_guide_v3_unrouted.dsn, ...
  manifests/{d2,d3a,d3b,d3c}.json
  manifests/summary.json
```

`boards`/`dsn` 根目录保留 `run.py` 需要的文件名;基础 split 根目录下的元数据
文件(`pcb_characteristics_exacad_sorted.csv`、`_results.json`)不会复制。
每个 manifest 自包含:`rules`、`counts`、`flags`(`zero_fixed`、`zero_movable`
与预期标记)、`patches`,以及把每块板映射到固定条目(`ref`、`image`、
`reasons`)和 `movable` 引用列表的 `boards`。示例:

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

### 固定元件规则

满足以下任意一条即固定(精确 token 与细化规则见 `prepare_d_star.py` 的
docstring):

1. DSN 的 `(place ...)` 已有 `(lock_type position)`,或 KiCad 封装已有
   `(locked yes)`;
2. D3-A/B/C:参考编号前缀(开头 ASCII 字母,转大写)属于
   `J P JP CON CN USB HDMI SW TP H MH REF FID`;
3. D3-A/B/C:封装 image 名包含机械/接口/模块关键字:`mounting hole`、`hole`、
   `screwhole`、`fiducial`、`logo`、`connector`、`header`、`socket strip`、
   `usb`、`rj45`、`rj12`、`microSD`、`card`、`barrel`、`jack`、`molex`、
   `terminal block`、`wire pad`、`SolderWirePad`、`Connect:1pin`、
   `castellated pad`、`IDC`、`SMA`、`Pogo`、`PicoBlade`、`KK-6410`、
   `Amphenol`、`screw terminal`、`testpoint`、`measurement point`、`button`、
   `switch`、`tactile`、`LCD`、`display`、`OLED`、`rf module`、`ESP32-WROOM`、
   `ESP-12`、`PHOTON`、`antenna`、`shield`、`Arduino`、`FONA`、`NRF24`、
   `Adafruit module`。匹配不区分大小写,基于标点与驼峰拆分后的 token,并允许
   复数/前缀容错。已记录的细化:`hole` 忽略 `through hole`/`thru hole`;
   `header` 也匹配 `PINHEAD`;`testpoint` 也匹配独立的 `TP` 边界;`SMA` 忽略
   `D_SMA*`/`Diode-SMA*` 二极管封装;`NRF24` 也匹配 `nRF24`;
4. D3-A/B/C:DSN library image 的引脚数至少为 `--large-part-pins`(默认 40;
   引脚数 = image 中 `(pin ...)` 条目数);
5. 仅 D2:默认 `--d2-anchors per-net` 下,每个 DSN 网络固定拥有字典序最小
   `<ref>-<pin>` token 的元件,因此每个网络都有一个锚点,整板漂移被限制。
   D2 只有合成的 `SamplePad:*` 封装,因此对 D2 关闭 D3 的前缀/关键字规则
   (`P...` 编号会匹配全部元件)。`--d2-anchors none` 生成空固定集变体。

锁定写入都是纯字节插入:每个固定 DSN `(place ...)` 的右括号前追加
` (lock_type position)`;每个匹配的 `(footprint "<name>"` 头之后、在每个复制的
`.kicad_pcb`(`boards/<board>/` 下的三个工程变体,以及 `dsn/<board>/` 下的
未布线副本)中插入一行 `(locked yes)`。已有锁定保留并计为固定。脚本会重新
解析每个生成的 DSN/PCB,并验证除锁定外的所有字节不变;重跑时可将 D* 文件与其
基础副本 diff 审计。

生成计数(247 板、3302 元件、1274 固定、2028 可移动):

| split | 板数 | 元件数 | 固定 | 可移动 | 零固定 | 零可移动 |
|-------|-----:|-------:|-----:|-------:|-------:|---------:|
| D2* | 128 | 1750 | 654 | 1096 | 0 | 0 |
| D3-A* | 99 | 838 | 400 | 438 | 1 | 15 |
| D3-B* | 10 | 201 | 92 | 109 | 0 | 1 |
| D3-C* | 10 | 513 | 128 | 385 | 0 | 0 |

被标记的板:

- D3-A* 零固定:`0018_Hardware_Playground_hy_adapter`(22 个 `AutoGenerated`
  焊盘 / EasyEDA 封装,没有机械或接口匹配)。
- D3-A* 零可移动:`0003_kitspace_grove_adaptor`、
  `0004_S1G-Mod_JST_Adapter`、`0009_SmartLaserCO2-PCB_WaterCool`、
  `0013_crossover-schiit-stack_xover4schiit`、`0016_breakout-boards_avr-isp-x2`、
  `0019_CubeSAT-Reaction-Wheel_Edison_Motor_Servo`、`0027_ID-FIX_scanConnect`、
  `0029_espeverywhere__autosave-espeverywhere_breakout`、
  `0033_breakout-boards_swd-to-wires`、`0043_breakout-boards_swd-and-uart`、
  `0052_breakout-boards_50-to-100`、`0053_mechkeys_lfk78-jtag`、
  `0063_stlinkv2_breakout_stlink_breakout`、`0079_Inkjet_InkjetBreakout`、
  `0080_kitspace_RPi_shield`(仅连接器/机械件的板)。
- D3-B* 零可移动:`0007_raspberrypi-3-usb-hub_usb_hub`(21 个器件全部是
  连接器或其他可锚定件)。
- D2* 与 D3-C* 没有被标记的板。

零可移动的板仍作为对照参与验证(搜索不能移动任何器件);零固定的板则可以
移动任意器件。

### 布局搜索运行

`--placement` 让 `run.py` 传入以下路由器参数(精确接口):

```text
--router.placement.enabled true
--placement_report <out>/placements/<board>.json
--adjusted_dsn <out>/adjusted/<board>.dsn
--adjusted_pcb <out>/adjusted/<board>.kicad_pcb
```

使用同一个工具运行 D* split(按上文“依赖”准备好 KiCad 9.0.8 的 `PATH`):

```bash
# D2*:每个网络固定一个锚点的 D2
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

# D3-B*:同上,改用 --boards-root .../d3b/boards 与 --dsn-root .../d3b/dsn
# D3-C*:--dataset d3c,改用 .../d3c/boards 与 .../d3c/dsn(会校验 d3c_boards.txt)
```

`--router-arg` 追加额外路由器参数用于调优;每个路由器参数重复一次该选项
(以 `-` 开头的参数用 `--flag=value` 形式):

```bash
  ... --split-name d2 --placement \
  --router-arg=--router.placement.max_candidates --router-arg=8 \
  --router-arg=--router.placement.max_movable_pins --router-arg=0
```

路由器自身默认 `--router.placement.max_movable_pins 40`:超过 40 个引脚的
器件保持原位,除非在 `--router.placement.movable_components` 中显式列出;
DSN/KiCad 锁定与 `--router.placement.fixed_components` 是硬固定。D* 固定规则
锁定了 >= 40 引脚以及机械/接口器件,两层规则一致;传
`--router-arg=--router.placement.max_movable_pins --router-arg=0` 可关闭路由器
的自动保护,或用 `--router.placement.fixed_components` /
`movable_components` 覆盖单个引用。

### 布局输出与指标

当路由器写出 `adjusted/<board>.kicad_pcb` 时,工具会把板工程复制到
`adjusted/<board>.kicad_pro`,并把调整后的 PCB 作为 SES 转换与 `score_board`
的基准板(布线工程文件也会一并复制),使 SES 坐标、DRC 与评分对应调整后的布局。
调整后的 DSN 保存在 `adjusted/<board>.dsn`。若调整后的 PCB 不存在(搜索关闭或
失败),则使用原始板,行为与基线运行一致。`--skip-route` 在存在布局输出时复用
它们(报告缺失时保留上次布局指标);否则回退到原始板。请为不同模式使用独立的
`--out`:布局输出按板 id 命名,新的 `--placement` 运行会在布线前删除本板旧的
布局输出。

布局指标从 `placements/<board>.json` 读取:`moved_components`(数组,记录为
计数)、`max_displacement_um`、`trials`(数组,记录为计数)、`accepted_trials`
与 `fallback_to_baseline`。它们追加到每行 `Row`/`results.tsv`:
`moved_components`、`max_displacement_um`、`trials`、`accepted_trials`、
`fallback_to_baseline`(没有报告时默认 `0`/`0.0`/`0`/`0`/`false`;既有列的顺序
与含义不变)。`summary.json` 新增 `mean_moved_components`、
`total_moved_components`、`mean_max_displacement_um`、`max_displacement_um`、
`mean_trials`、`total_trials`、`mean_accepted_trials`、
`total_accepted_trials`、`mean_fallback_to_baseline`、`total_fallback_to_baseline`;
均值基于 `ok` 行,总计/最大值基于所有行,没有报告时均为零。

## 评分与数据准备

精确评分方法、KiCad DRC 边界说明和数据准备步骤见
[基准与性能](../../docs/benchmarks.zh.md)。本 README 只覆盖工具运行与输出。
