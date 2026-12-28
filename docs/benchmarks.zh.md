# 基准与性能

> [English](benchmarks.md) | 简体中文

本页记录测量结果。内部布线设计见[布线器架构](router.zh.md),工具命令见
[bench/pcbworld/README.zh.md](../bench/pcbworld/README.zh.md)。这些数字背后的
机制见[性能说明](performance-notes.zh.md)。

## PCBWorld-Bench

这里保留了覆盖 PCBWorld-Bench 全部三个官方 split 的本地运行:D2(128 个合成
2 层板,官方 `generate_2layer_v2` 任务参数,seed 9999)、D3-A(全部 99 个小型
真实 `PCBench` 板)和 D3-B(全部 10 个中型真实 `PCBench` 板)。数据由官方链路
生成或预处理。split 成员与官方测试列表一致(D2 为 `d2a.json` 的 128 板
test split;D3-A 为 `d3.json` 的 99 板 easy 列表,D3-B 为 10 板 medium
列表)。D3-A 中有 3 个板(`kitspace_sop8breakout` 与两个 `rufs*` 板)的
`Edge.Cuts` 含重复线段,使用 `bench/pcbworld/` 的辅助脚本修复;另有
`firefly-jar_solar_lamp` 也带一条重复图元,但保持不变。这些修复只移除重复
图元,不改变几何。

每个板都用匹配的无走线 `.kicad_pcb` 与 `.kicad_pro` 补充文件从 DSN 布线,
采用默认配置:`45_degree` 角度规则、严格过孔 DFM 默认值(`via_in_pad` 与
`via_touching_pad` 关闭,250 um 钻孔间距)、优化器、四轮协商、自动网格细化、
20 个逻辑 CPU,并启用默认 GPU 障碍图栅格化(CPU 回退)。SES 用 PCBWorld 的
`ses_to_kicadpcb.py` 转回 KiCad 板,再用 stock KiCad 9.0.8 AppImage 评分。
Clean Pass 表示所有连接布通且无 error 级 DRC 违规。Routability 为已布通必需
连接比例。Potential gain 使用论文时期的 `drc_dense_promoted` 奖励和
`bench/pcbworld/score.py` 的独立等效评分器。

| Split | 板数 | Clean Pass | DRC 错误 | Routability | Pot. | 平均线长 | 平均过孔 | 平均时间 |
|-------|------|------------|----------|-------------|------|----------|----------|----------|
| D2,合成 | 128 | 128/128 (100%) | 0 | 1.00 | 17.25 | 341.5 mm | 3.80 | 1.44 s |
| D3-A,真实 | 99 | 98/99 (98.99%) | 2 | 0.998 | 23.66 | 122.7 mm | 2.87 | 1.61 s |
| D3-B,真实 | 10 | 10/10 (100%) | 0 | 1.00 | 66.05 | 437.8 mm | 17.7 | 4.72 s |

全部 236 个通过的板都布通了所有连接,且 error 级 KiCad DRC 记录为 0。唯一
失败的是 D3-A 的 `0024_memsarray_mems_modules`,它有两个连接未布通,因为其
SMD 焊盘只能通过盘内过孔逃逸;2 条 DRC 记录就是这两个缺失连接,而非间距违规。
显式启用 `via_in_pad` 与 `via_touching_pad` 后,该板以 10/10、0 DRC 记录通过。
复现工具与精确命令见
[`bench/pcbworld/README.zh.md`](../bench/pcbworld/README.zh.md)。

下面的已发表 peer 行取自 PCBWorld v1.2.2 / arXiv:2607.05915 Table 3,未在
本地重跑。每个单元格为 D2、D3-A、D3-B 三列对应的
`CP / Pot. / Rout. / Time (s)`。本地行是 `v0.2.4` 代码库的重跑;默认构建
在该容器的 NVIDIA GeForce RTX 2060 上通过 Vulkan 栅格化了障碍图。更早的
`v0.2.3` 记录因容器无法创建 GPU 设备而使用 CPU 障碍图,因此两轮记录的时间列
不能直接比较。它使用论文奖励,不是官方排行榜提交。本地时间是 20 逻辑 CPU
容器上的进程墙钟时间,不能与论文的引擎和硬件环境直接比较。

| 方法 | D2 (CP / Pot. / Rout. / Time) | D3-A (CP / Pot. / Rout. / Time) | D3-B (CP / Pot. / Rout. / Time) |
|------|-------------------------------|----------------------------------|----------------------------------|
| Reference | n/a / n/a / n/a / n/a | 1.00 / 23.16 / 1.00 / n/a | 1.00 / 63.96 / 1.00 / n/a |
| Freerouting(规则布线) | 1.00 / 15.47 / 1.00 / 2.69 | 0.80 / 22.71 / 0.91 / 7.09 | 0.78 / 61.06 / 1.00 / 9.94 |
| OrthoRoute(规则布线) | 0.01 / 0.38 / 0.34 / 2.54 | 0.02 / -6.16 / 0.53 / 2.20 | 0.00 / -10.25 / 0.44 / 9.30 |
| KiCadRoutingTools(规则布线) | 1.00 / 15.52 / 1.00 / 0.82 | 0.74 / 20.00 / 0.94 / 0.65 | 0.20 / 40.94 / 0.86 / 3.27 |
| GPT-5.4(LLM) | 0.96 / 16.05 / 1.00 / 94.04 | 0.65 / 19.42 / 0.91 / 231.15 | 0.00 / 34.72 / 0.62 / 865.83 |
| GPT-5.4-mini(LLM) | 0.58 / 12.45 / 0.86 / 33.93 | 0.28 / 14.22 / 0.72 / 56.85 | 0.00 / 30.84 / 0.61 / 422.06 |
| GPT-5.4-nano(LLM) | 0.55 / 12.23 / 0.85 / 63.39 | 0.30 / 14.16 / 0.73 / 100.76 | 0.00 / 30.66 / 0.59 / 510.25 |
| Qwen3.5-397B(LLM) | 0.33 / 9.77 / 0.74 / 47.58 | 0.34 / 14.88 / 0.75 / 81.82 | 0.00 / 25.99 / 0.51 / 222.29 |
| PPO(RL) | 1.00 / 16.24 / 1.00 / 0.43 | 0.86 / 21.46 / 0.95 / 1.83 | 0.45 / 50.20 / 0.85 / 10.77 |
| GRPO(RL) | 1.00 / 14.03 / 1.00 / 1.16 | 0.85 / 18.83 / 0.98 / 3.54 | 0.10 / 30.00 / 0.69 / 11.20 |
| PPO terminal(RL) | 0.92 / 15.61 / 0.98 / 1.37 | 0.82 / 21.02 / 0.95 / 2.58 | 0.38 / 44.33 / 0.81 / 12.60 |
| PPO w/o finish(RL) | 1.00 / 16.21 / 1.00 / 0.88 | 0.94 / 21.78 / 0.99 / 3.05 | 0.42 / 46.45 / 0.87 / 14.44 |
| **rurouting(v0.2.4,本地)** | **1.00 / 17.25 / 1.00 / 1.44** | **0.99 / 23.66 / 0.998 / 1.61** | **1.00 / 66.05 / 1.00 / 4.72** |

在这次本地复现中,默认构建的 Clean Pass 与 Potential gain 在每个 split
上都达到或超过已发表最佳值。D2 耗时仍慢于最快的已发表 D2 基线,不同实现的
本地耗时不能直接横向比较。

## 本地夹具性能

实现使用整数几何、按网类预计算的障碍图、复用的 A* 缓冲区、扫描线 DRC,以及
模板的 release profile(thin LTO、单 codegen unit、panic 时中止、剥离符号)。
障碍图用按行线段走廊栅格化,在优化器和 fanout 阶段复用,并在 `rayon` 线程池
上按网类并行构建。A* 使用复用的单调 `radix-heap` 队列、打包的 64 位键、
打包搜索状态与分组过孔链接;首轮跳过历史代价查询。默认构建新增的运行时依赖
默认构建使用 `radix-heap`、`rayon` 与 `serde_json`;默认启用的 `gpu` feature
另外引入 `wgpu` 31.0.1 与 `pollster` 1.0.3,不依赖 CUDA toolkit。
`--no-default-features` 构建不包含 `wgpu` 与 `pollster`。
`smallvec`/`arrayvec`、`rustc-hash`/`foldhash`/`ahash`、索引优先队列 crate
以及 `mimalloc`/jemalloc 都做过评估但未引入:缓冲区和障碍图复用后,单次搜索的
小型分配与哈希查找已不是热点,而 C 分配器会增加静态 musl 和跨平台构建复杂度。

本容器(20 个逻辑 CPU)上的代表性 release 构建墙钟结果(默认使用可用并行度;
单线程使用 `--router.max_threads=1`):

| 夹具 | 基线单线程 | 优化单线程 | 基线默认 | 优化默认 |
|------|------------|------------|----------|----------|
| `Issue026-J2_reference.dsn` | 0.29 s | 0.18 s | 0.34 s | 0.20 s |
| `Issue508-DAC2020_bm09.dsn` | 6.03 s | 2.43 s | 6.38 s | 1.80 s |
| `Issue027-zMRETestFixture.dsn` | 9.00 s | 3.65 s | 10.10 s | 2.15 s |
| `PCBench-SMDBreakouts-smd-breakout-quad.dsn` | 9.85 s | 7.08 s | 7.46 s | 5.13 s |

`Issue026-J2_reference.dsn`(2 层、24 网络、65 焊盘、33 个连接)在单工作线程
下布通 33/33、0 个 DRC 违规,耗时约 180 ms;默认线程池约 200 ms(约 727,000
个 A* 节点,942 x 511 网格、50 um 间距)。这些是单次抽测,不是正式基准套件;
`just check` 负责保持正确性门禁为绿。

在验证容器的 NVIDIA GeForce RTX 2060(驱动 620.70.06、Vulkan 1.4.357)上,
只要 feature 与可用适配器存在,默认 GPU 路径就会被尝试,没有规模或耗时阈值。
在 D3-B 基准板 `0004_MOD-MPU9150_mod-mpu9150` 上,两次默认线程运行在 CPU-only
构建下为 15.34/15.51 s,启用 GPU feature 后为 13.95/14.11 s(26 张障碍图由
GPU 栅格化),SES 输出逐字节一致。小板的一次性 GPU 设备与 pipeline 初始化
(每进程约 0.23-0.30 s)可能超过建图本身;在 12 块板的抽样中,GPU 只在这块
大板上更快。A* 与 DRC 仍在 CPU 上执行。

`v0.2.4` 代码库的完整 237 板重跑结果为 D2 128/128、D3-A 98/99、D3-B 10/10
Clean Pass。唯一失败是 D3-A 的 `0024_memsarray_mems_modules`;它的 2 条 DRC
记录是两个缺失连接,不是间距违规。该轮在 NVIDIA GeForce RTX 2060(Vulkan)上
使用 GPU 障碍图。平均墙钟时间为 1.44 s(D2)、1.61 s(D3-A)与 4.72 s(D3-B);
`v0.2.3` 记录在 GPU 设备创建失败后使用 CPU 图,因此这些时间不能直接比较。
默认 45 度规则使平均线长从 D2 的 325.0 增至 341.5 mm、D3-A 的 117.0 增至
122.7 mm、D3-B 的 418.0 增至 437.8 mm;D2 与 D3-B 的 potential 与
routability 不变,而 D3-A 因两个未布通连接损失 0.0675 平均 potential。显式
启用 `via_in_pad` 与 `via_touching_pad` 的隔离重跑中,
`0024_memsarray_mems_modules` 以 10/10、0 DRC 记录通过。焊盘逃逸原因见
[性能说明](performance-notes.zh.md)。

之前的 `v0.2.3` 重跑结果为 128/128、99/99 与 10/10 Clean Pass、0 条 error
级 DRC 违规。默认构建会尝试 GPU 栅格化,但重跑容器无法创建 GPU 设备
(`Not enough memory left`),所以所有板都回退到 CPU 障碍图。每个 split 的平均
potential gain、routability、未连接数与 DRC 数都与之前 v0.2.0 的结果一致,
平均墙钟时间为 1.34 s(D2)、1.09 s(D3-A)与 3.05 s(D3-B);这些时间来自 CPU 回退
容器,不能与之前的 GPU 运行直接比较。相对 v0.2.0 有 4 个板的几何变化:
`0010_cat-trainer_teensy_base_pcb` 线长 771.119 -> 771.286 mm(issue #6 保护铜/
网类过孔修复)、`0006_NiMH-Charger_NiMH Charger` 785.202 -> 783.398 mm、
D3-A `0052_breakout-boards_50-to-100` 116.238 -> 136.002 mm 与
`0083_DustSensorShield_DustSensorShield` 580.969 -> 613.921 mm。这 4 个板的
Clean Pass、routability 与 potential 均保持不变。

在本地对 167 个 DSN 夹具做单线程对照(每个 15 s 超时):55 个基线退出码为 0
的夹具在退出状态、布通数和 DRC 数上完全一致。基线的 18 个存在未布通连接的
夹具中,两个协商轮让四个 `DAC2020_bm07` 变体(29/30 -> 30/30)、
`SMDBreakouts-smd-breakout-quad`(58/64 -> 64/64)与
`Issue035-ReadPlaceScope`(218/225 -> 225/225,DRC 仍报告同样的 28 个既有
违规)全部布通,并把
`Issue508-SMD-routing-issue-demo` 从 3/6 提升到 4/6。无法获益的板会承担
额外一轮的开销:同一容器内 `DAC2020_bm06` 从约 4.8 s 增至 9.1 s,
`Issue558-dev-board` 从 4.1 s 增至 9.4 s。优化后的构建重新核对了这 55 个和
18 个夹具,退出状态、布通数和 DRC 数均保持一致;固定线程数重复运行产生的
SES 输出完全相同。

在提交 `8bcf306` 之上进行的算法优化复测(同一容器,单次代表性运行;默认使用
20 线程池):

| 夹具 | 基线单线程 | 新单线程 | 基线默认 | 新默认 | 布通数(基线 -> 新) |
|------|------------|----------|----------|--------|---------------------|
| `Issue027-zMRETestFixture.dsn` | 3.6 s | 3.6 s | 2.1 s | 2.2 s | 188/188 -> 188/188 |
| `PCBench-SMDBreakouts-smd-breakout-quad.dsn` | 7.0 s | 2.0 s | 5.8 s | 2.2 s | 64/64 -> 64/64 |
| `Issue508-DAC2020_bm07.dsn` | 1.4 s | 0.6 s | 0.3 s | 0.3 s | 30/30 -> 30/30 |
| `Issue508-DAC2020_bm06.dsn` | 6.1 s | 0.8 s | 6.7 s | 0.9 s | 52/57 -> 57/57 |
| `Issue558-dev-board.dsn` | 6.4 s | 2.0 s | 6.9 s | 6.9 s | 53/59(单线程),53/59 -> 59/59(默认) |
| `Issue035-ReadPlaceScope.dsn` | 7.3 s | 7.1 s | 19.0 s | 9.7 s | 225/225(单线程),219/225(默认) |
| `Issue034-Green14SegLED.dsn` | 18.9 s | 18.8 s | 9.2 s | 9.1 s | 113/113 -> 113/113 |

单线程 `Issue027`/`Issue034` 与优化器占比较高的 `Issue035` 仍受精确的优化器/
A* 计算主导,可达性剪枝与协商改动无法消除这部分工作。在剪枝/循环检测构建对
本地 233 个 DSN 夹具的单线程对照中(每个 20 s 超时),基线已完成的夹具没有
任何退出码、布通数或 DRC 数变化;33 个基线超时夹具在 20 s 内完成(同一运行中
基线超时数 57 -> 24),双方都完成的 176 个夹具总墙钟时间下降约 21.5%。在经
上述剪枝/循环检测后仍未布通或超时的 100 个夹具上,最终加入细网格重试/冲突
保护的版本零回归,完成了 28 个基线超时用例,并把四个 `DAC2020_bm06` 变体从
52/57 提升到 57/57。20 个代表性夹具的默认线程对照同样零回归,包含上述
`bm06`/`Issue558` 的布通提升。

## 评分方法

`score.py` 对每个板执行以下步骤:

1. 对已布线板和未布线输入板分别运行
   `kicad-cli pcb drc --format json --severity-all`,使用匹配的工程规则。
2. 把 KiCad 的 `unconnected_items` 视为 error 级 “Missing connection between
   items”,并提升 `track_dangling`、`via_dangling`、`net_conflict` 警告,
   对应 `drc_severity_mode: errors_and_promoted`。unconnected 列表是 ratsnest
   MST 边数,因此 `pad_groups(net) = 1 + open_edges(net)`;本地
   `routability` 与 `success` 因而与官方 pad-group 定义一致,pad-group 总数
   也包含单焊盘网络与可布线网络。
3. 对每条 DRC 记录提及的每个网络各计一次(没有网络归入 `<orphan>`),与奖励
   log-per-net 项的 `DRCUtils` 行为一致。
4. 从 KiCad 读取板级元数据:Edge.Cuts bbox、有焊盘的网络数、板级网络数、
   走线/过孔数和线长。
5. 按 `PotentialReward.potential` 的顺序计算:completion log/pad-group 奖励、
   unconnected 惩罚、DRC 惩罚、可选 net completion/clean 项、
   clean-completion 奖励、线长与过孔。

本地 DRC 内核是 stock KiCad 9.0.8 AppImage,不是 PCBWorld Engine 的 patched
9.0.8 分支。官方 Engine 解除了 KiCad 按类型限制的 DRC 报告上限并修补了 PNS
确定性;本报告中的板没有触发上限问题,最终结果除唯一未布通 D3-A 板的两个缺失
连接外没有 error 级 DRC 记录。这些数字应视为可复现的本地对照,不是 PCBWorld
作者官方排行榜提交。

## 数据准备

本工具消费已准备的数据,不会下载 PCBench 或编译 Engine。本地的准备流程沿用
官方脚本:

- **D2**:`tools/datagen/synthetic_generator/generate_synthetic_boards.py`
  使用 `--n 128 --seed 9999 --mode grid` 及官方 `generate_2layer_v2.sh` 的任务
  参数(`c+w` pitch、80-120 mm 板、0.3 mm 间距/线宽、2.4 mm 焊盘、
  1.2/0.6 mm 过孔、两层、4-6 个网络、每网 2-5 个焊盘、four-pitch 分隔、
  legacy seed);原始 test 文件与生成器输出逐位一致,128 个名字也与
  `d2a.json` 的 test split 一致。每个板用 KiCad 9 `pcbnew` 加载并保存一次,
  得到 v9 `.kicad_pcb` 与同目录 `.kicad_pro`;随后由
  `engine/pcbnew_prep/make_dsn_orp_synth.py` 生成 DSN/ORP。
- **D3-A / D3-B**:对 `configs/datasets/d3.json` 指定的 PCBench `PCBs/` 目录运行
  官方 `tools/datagen/pcbench_prep/` 链路(`convert_v9.py`、
  `drc_fix_v9.py`、`make_guide.py --stem processed_v9 --suffix _guide_v3`、
  `sort_prefix.py`、`make_dsn_orp.py`)。三个源板(`kitspace_sop8breakout` 与
  两个 `rufs*` 板)的 `Edge.Cuts` 有重复线段,在 `drc_fix_v9.py` 前用
  `dedupe_outline.py` 修复;修复后 D3-A 为全部 99 个板。本地 D3-A 目录在排除
  不属于 split 的语料板 `0096` 后由 `sort_prefix.py` 重新编号为 `0001`-`0099`,
  因而数字前缀与官方 `d3.json` easy 列表不同,但名称后缀一一对应。D3-B 在独立
  根目录用官方 medium 列表处理,所以本地编号为 `0001`-`0010`。上游数据集
  README 指出 PCBench 重建结果可能在部分板的每网线宽与网类默认值上不同于
  论文快照;本地数字使用的是重建后的语料。

这些数据根目录很大且由外部仓库生成,因此不纳入 Git。
