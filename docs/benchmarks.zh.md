# 基准与性能

> [English](benchmarks.md) | 简体中文

本页记录测量结果。内部布线设计见[布线器架构](router.zh.md),工具命令见
[bench/pcbworld/README.zh.md](../bench/pcbworld/README.zh.md)。这些数字背后的
机制见[性能说明](performance-notes.zh.md)。

## PCBWorld-Bench

这里保留了本对比使用的全部四个 PCBWorld-Bench split 的本地运行:D2
(128 个合成 2 层板,官方 `generate_2layer_v2` 任务参数,seed 9999)、D3-A
(全部 99 个小型真实 `PCBench` 板)、D3-B(全部 10 个中型真实 `PCBench` 板)
以及 D3-C(`d3.json` 中固定的 10 板 `hard.test` 子集)。数据由官方链路生成或
预处理。split 成员与官方列表一致(D2 为 `d2a.json` 的 128 板 test split;
D3-A 为 `d3.json` 的 99 板 easy 列表,D3-B 为 10 板 medium 列表;D3-C 为
10 板 `hard.test` 列表,与 PCBRouteAgent 评测的是同一集合)。这里 D3-C 指该
10 板子集,而不是 PCBWorld 完整 292 板 D3-C split(2-8 层);后者的已发表数字
单独列在下方。D3-A 中有 3 个板(`kitspace_sop8breakout` 与两个 `rufs*` 板)
的 `Edge.Cuts` 含重复线段,使用 `bench/pcbworld/` 的辅助脚本修复;另有
`firefly-jar_solar_lamp` 也带一条重复图元,但保持不变。这些修复只移除重复
图元,不改变几何。

每个板都用匹配的无走线 `.kicad_pcb` 与 `.kicad_pro` 补充文件从 DSN 布线,
采用默认配置:`45_degree` 角度规则、严格过孔 DFM 默认值(`via_in_pad` 与
`via_touching_pad` 关闭,250 um 钻孔间距)、优化器、四轮协商、自动网格细化、
20 个逻辑 CPU,并启用默认 auto GPU 障碍图策略(CPU 回退),以及针对仍有未布通
连接的板的自动焊盘逃逸降宽重试。SES 用 PCBWorld 的
`ses_to_kicadpcb.py` 转回 KiCad 板,再用 stock KiCad 9.0.8 AppImage 评分。
Clean Pass 表示所有连接布通且无 error 级 DRC 违规。Routability 为已布通必需
连接比例。Potential gain 使用论文时期的 `drc_dense_promoted` 奖励和
`bench/pcbworld/score.py` 的独立等效评分器。

**当前 0.4.0 结果:**四个 split 均为 100% Clean Pass — D2 128/128、D3-A 99/99、
D3-B 10/10、D3-C 10/10 — error 级 KiCad DRC 记录为 0。紧接下表是保留作对照
的 v0.2.5 基线;0.4.0 的运行(含 D3-C 逐板拆分与 D3-C* 布局重跑)见后文各节。

| Split | 板数 | Clean Pass | Unconn. | DRV | Routability | Pot. | 平均线长 | 平均过孔 | 平均时间 |
|-------|------|------------|---------|-----|-------------|------|----------|----------|----------|
| D2,合成 | 128 | 128/128 (100%) | 0 | 0 | 1.000 | 17.25 | 342.0 mm | 3.77 | 1.34 s |
| D3-A,真实 | 99 | 99/99 (100%) | 0 | 0 | 1.000 | 23.73 | 121.9 mm | 2.89 | 1.00 s |
| D3-B,真实 | 10 | 10/10 (100%) | 0 | 0 | 1.000 | 66.05 | 435.1 mm | 16.4 | 2.93 s |
| D3-C,真实(10 板子集) | 10 | 9/10 (90%) | 6 | 0 | 0.993 | 158.38 | 1122.0 mm | 77.7 | 124.8 s |

`Unconn.` 是仍未布通的必需连接数;`DRV` 统计不含缺失连接记录的 error 级
KiCad DRC 记录(评分器的合并字段 `drc_errors` 同时计入缺失连接,因此 D3-C
的 `drc_errors` 为 6)。全部 237 个 D2/D3-A/D3-B 板都布通所有连接且 error
级 KiCad DRC 记录为 0;D3-C 有 1 个非 Clean 的板,逐板拆分见下。这张表是 `v0.2.5` 基线(issue #40-#48 之后的 main,重跑时 `Cargo.toml`
版本为 0.2.5);`v0.3.0` 未改变布线默认值与 SES 几何,因此它也适用于 v0.3.0;
`v0.4.0` 的密集总线改动与当前 D3-C 10/10 结果记录在后文。发布后的缺陷修复在 D* 基线上的回归见下文:所有 Clean Pass 与 DRC 计数
与未布通数不变;D2* 几何完全一致,D3-A*/D3-B* 平均线长小幅变化,D3-C* 以更长
铜线和更多过孔换取长板墙钟时间大幅下降。
D2/D3-A/D3-B 仍为 100% Clean Pass,split potential 与 routability 不变;
密集元件布线顺序、本地间距导入与过孔几何余量使其平均线长/过孔/时间略有
变化(见上表),D3-C 是新增数据。原先被困焊盘的 D3-A 板
`0024_memsarray_mems_modules` 由
自动焊盘逃逸降宽回退解决,默认严格过孔规则不变,不需要显式启用
`via_in_pad`。复现工具与精确命令见
[`bench/pcbworld/README.zh.md`](../bench/pcbworld/README.zh.md)。

### D3-C(10 板子集)结果

| 板 | CP | Pot. | Rout. | Unconn. | DRV | 线长 (mm) | 过孔 | 时间 (s) | 备注 |
|----|----|-----:|------:|--------:|----:|----------:|-----:|---------:|------|
| 0400_laptimer58_Chickadee | yes | 109.38 | 1.000 | 0 | 0 | 664.7 | 71 | 5.1 | 1 round, 2 passes |
| 0423_induction-hob_temperature-sender | yes | 118.29 | 1.000 | 0 | 0 | 518.6 | 50 | 1.5 | 1 round, 1 pass |
| 0448_uedaino_uedaino | yes | 131.44 | 1.000 | 0 | 0 | 1318.7 | 83 | 2.2 | 1 round, 2 passes |
| 0473_data-manager_data-manager | yes | 129.73 | 1.000 | 0 | 0 | 986.7 | 81 | 309.2 | retry, refinement 接受, 3 rounds;焊盘逃逸降宽留下 193 条降宽走线 |
| 0496_kitspace_f-91w | no | 106.03 | 0.928 | 6 | 0 | 561.4 | 79 | 571.4 | retry, 2 次 refinement 中接受 1 次, 4 rounds;45 度规则下 6 条未布通;降宽重试未改善 |
| 0520_RGBMatrixPanelCPLD-PhotonBackpack_RGBMatrixPanel_CPLD_negative | yes | 118.68 | 1.000 | 0 | 0 | 987.7 | 55 | 3.2 | 1 round, 1 pass |
| 0546_ozinverter_ozinverterkicad | yes | 190.04 | 1.000 | 0 | 0 | 1852.8 | 11 | 5.6 | retry;refinement 未接受;3 rounds |
| 0571_Brushless_ESC_Brushless_ESC | yes | 213.24 | 1.000 | 0 | 0 | 1028.7 | 126 | 21.7 | 3 rounds;全部连接布通 |
| 0599_RGBMatrixPanelCPLD-PhotonBackpack_RGBMatrixPanel_CPLD | yes | 184.20 | 1.000 | 0 | 0 | 1421.3 | 102 | 315.6 | 1 round, 2 passes;焊盘逃逸降宽留下 5 条降宽走线 |
| 0626_TOBS_HybridChargeController | yes | 282.72 | 1.000 | 0 | 0 | 1879.8 | 119 | 12.8 | 2 rounds |

备注:`retry` = 使用了同网格顺序重试;`refinement` = 自动细网格细化尝试
(仅标注处被接受);`neckdown N` = completed 布线后仍有未布通连接,自动焊盘
逃逸重试把受影响网类按 90% 宽度重布后仍有 N 条走线保持降宽;`rounds` = 使用
的协商轮数。3 个板(0473、0496、0546)使用了顺序重试;细化在这 3 个板上都被
尝试,0473(1 层)与 0496(2 层之一)被接受,0546 跳过了唯一的一层;其余 7 个板
两者都未使用。焊盘逃逸降宽回退改善了 0473(193 条降宽走线)与 0599(5 条
降宽走线);在 0496 上它运行了但没有超过 77/83 的结果。所有板都使用了 GPU
障碍图(`gpu:` 行报告每板 1-26 张图);CPU 回退运行的墙钟时间会不同。

D3-C 唯一未通过的是:

- **0496_kitspace_f-91w**:83 条连接中有 6 条未布通(Rout. 0.928);经过
  4 轮、1 次顺序重试与 2 次网格细化尝试(接受 1 次)后仍失败;没有非
  unconnected 的 DRC 错误;该板 61 nets、163 pads,耗时 571.4 s。

作为背景,PCBRouteAgent(Opus 5.5)在该子集通过 4/10,Freerouting 3/10,
被评测的 RL/PCBWorld-Haiku 基线 0/10,参考布局 9/10;自报的 PCBWorld 后续
工作见下一张表。因此 `v0.2.5` 基线的 9/10 本地结果与本地参考布局(9/10)及
TraceMaker 的 90% 自报结果持平,高于 fluxpcb 的 80% 自报结果与论文时期方法;
0.4.0 运行达到 10/10(见下文“嵌套面向行扇出”)。该 10 板
子集的平均线长(1122.0 mm)与过孔数(77.7)不能与完整 292 板 D3-C split 比较。

### D* 布局搜索验证

D* split 固定关键不可动器件,用于在不改变宏观布局规划的前提下验证可选的
布局微调搜索。`bench/pcbworld/prepare_d_star.py` 复制基础 split,只插入
布局锁定(DSN `(lock_type position)` 与 KiCad `(locked yes)`):D2* 因合成板
只有单焊盘 `SamplePad` 封装,为每个网络固定一个确定性锚点;D3-A*/D3-B*/
D3-C* 按位号前缀或封装关键字固定机械、接口与模块器件,并固定所有至少 40
引脚的器件。数量为:D2* 128 板 / 654 固定 / 1096 可移动;D3-A* 99 / 400 /
438;D3-B* 10 / 92 / 109;D3-C* 10 / 128 / 385。15 个 D3-A* 板与 1 个 D3-B*
板没有可移动器件,作为对照;1 个 D3-A* 板没有固定器件。复现命令、精确规则与
零固定/零可移动板列表见
[bench/pcbworld](../bench/pcbworld/README.zh.md#d-布局搜索验证)。

基线 D2*/D3-A*/D3-B* 行使用 D* DSN/PCB 且关闭布局搜索;D3-C* 基线复用默认
D3-C 运行,因为新增锁定不改变布线或 KiCad DRC。搜索行使用相同路由器默认值加
`--placement`(搜索默认值:`radius_um=200`、`step_um=100`、
`max_candidates=8`、`max_rounds=2`、仅平移、`max_movable_pins=40`、
`evaluation=quick`)。两者都使用 stock KiCad 9.0.8 与论文时期 reward。
0.4.0 运行中 D3-C* 重板为墙钟时间拆成三个相同配置的并发 harness 运行后合并。
下表各行使用多引脚 attach 二进制重跑;D3-C* 的 `0496` 行沿用 0.4.0 布局行,
因为宽交叉总线门控使其布线保持纯引脚且完全相同(除 `host_version` 外 SES 相同)。

| Split | 板数 | 固定 | 基线 CP | 搜索 CP | 平均线长 基线 → 搜索 | 平均过孔 基线 → 搜索 | 回退 | 发生移动板数 | 平均时间 基线 → 搜索 |
|-------|-----:|-----:|--------:|--------:|---------------------:|---------------------:|-----:|-------------:|---------------------:|
| D2* | 128 | 654 | 128/128 | 128/128 | 342.157 → 341.571 mm | 3.727 → 3.648 | 2 | 126 | 1.37 → 7.29 s |
| D3-A* | 99 | 400 | 99/99 | 99/99 | 121.011 → 120.219 mm | 2.687 → 2.556 | 10 | 70 | 1.16 → 4.43 s |
| D3-B* | 10 | 92 | 10/10 | 10/10 | 425.832 → 423.831 mm | 15.500 → 15.800 | 2 | 7 | 5.34 → 37.12 s |
| D3-C* | 10 | 128 | 10/10 | 10/10 | 1147.995 → 1137.689 mm | 78.800 → 78.300 | 4 | 6 | 106.96 → 312.83 s |

四个 split 的 Clean Pass 数(D2* 128/128、D3-A* 99/99、D3-B* 10/10、
D3-C* 10/10)、error 级 KiCad DRC 记录数(0)与未布通连接数(0)均保持不变;
split potential/routability 也不变。全部 247 个板中,固定/锁定器件从未被移动,
位移都不超过 200 µm,所有被接受的移动都是平移(无旋转或翻面),每板最多移动
两个器件;未发现任何验证约束或固定集合违规。搜索移动了 126 个 D2* 板(252 个
器件;2 个回退)、70 个 D3-A* 板(125 个器件;10 个回退)、7 个 D3-B* 板
(13 个器件;2 个回退)与 6 个 D3-C* 板(12 个器件;4 个回退)。D3-B* 每板多
0.3 个过孔换取少 2.0 mm 线长;其余 split 的两项指标都下降。D3-C* 的 `0496`
行沿用 0.4.0 布局行:宽交叉总线门控使它的基础布线与 0.4.0 完全相同(除
`host_version` 外 SES 相同,节点数同为 1,327,860,928),因此布局试验也相同;
其余 9 块 D3-C* 板为并行重跑。布局搜索默认关闭,因此上面的默认基础结果不变。
其在重板上的墙钟开销显著(D3-C* 平均 312.8 s,基础 106.96 s;`0496` 含布局
试验 2094 s);`max_candidates`、`max_rounds` 与 `time_budget_ms` 可限制
搜索成本。

发布后在分支 `fix/schema2pcb-clearance-defects` 上的缺陷修复回归(网类局部
`smd_smd`、精确边界间距、板边阻挡、拥挤焊盘半网格余量、可通行引脚单元与
过孔目标层走线检查)用同一 harness 与 KiCad 9.0.8 重跑了 D* 基线行。所有
split 的 Clean Pass、error 级 DRC 与未布通数均不变:D2* 128/128、D3-A*
99/99、D3-B* 10/10、D3-C* 9/10(`0496` 仍为 77/83,6 条未布通/DRC)。D2*
线长与过孔数完全一致(342.029 mm、3.766 个过孔)。D3-A* 平均线长从 121.914
变为 121.852 mm,平均过孔数从 2.889 变为 2.899;11 块板线长/过孔数变化
(例如 `0077` 49.058 -> 49.145 mm,`0081` -4.95 mm,`0092` +3.02 mm),
`0043` 仅 track count 变化。D3-B* 平均线长从
435.123 变为 430.600 mm,平均过孔数从 16.400 变为 16.500(`0006`
-45.28 mm/+1 过孔,`0005` +0.05 mm;`0009` 仅 track count 变化)。D3-C* 平均线长从 1122.047 变为
1179.086 mm,平均过孔数从 77.700 变为 83.200,而平均墙钟时间从 124.8 降到
84.4 s:`0473` 现在在 50 um 基础网格上 5.7 s 内布通 92/92(原来 309 s,
需要 refinement 与 193 条降宽逃逸),`0599` 从 315.6 降到 23.2 s,而 `0496`
从 571 s 增到 762 s。基准 reward 配置的线长/过孔惩罚为 0,因此
`potential_gain` 与报告的 Clean Pass/DRC 结果不变;粗网格收益以 D3-C 更长
铜线和更多过孔换取长板墙钟时间的大幅下降。

### 修复分支上的全量基板回归

在分支当前提交 `b7ba9fa` 上,用同一 harness 与 KiCad 9.0.8 重跑了完整的四
split PCBWorld 基准(全部 247 块基板,非 D*)。容器没有 GPU 适配器,障碍图
回退 CPU,且 D2/D3-A/D3-B 与 D3-C 并发运行,因此墙钟时间不可与上表 GPU 行
直接比较。Clean Pass、error 级 DRC 与未布通总数与修复后预期完全一致:

| Split | Boards | Clean Pass | Unconn. | DRV | Routability | Pot. | Mean WL | Mean vias | Mean time |
|-------|-------:|------------|--------:|----:|-------------|------|---------|-----------|-----------|
| D2, synthetic | 128 | 128/128 (100%) | 0 | 0 | 1.000 | 17.25 | 342.029 mm | 3.766 | 1.25 s |
| D3-A, real | 99 | 99/99 (100%) | 0 | 0 | 1.000 | 23.73 | 121.852 mm | 2.899 | 0.94 s |
| D3-B, real | 10 | 10/10 (100%) | 0 | 0 | 1.000 | 66.05 | 430.600 mm | 16.5 | 3.27 s |
| D3-C, real (10-board subset) | 10 | 9/10 (90%) | 6 | 0 | 0.993 | 158.38 | 1179.086 mm | 83.2 | 85.9 s |

D2 行与修复前基线(`reference/pcbworld_data_d_star/rurouting_results_d2_baseline`)
逐字段一致;D3-A 行与直接父提交 `0c32739` 逐字段一致(99 板 0 差异),相对
修复前 D* 基线的变化与上文修复后结果一致。`0496` 仍是唯一非 clean 板
(77/83,6 条未布通、6 条 DRC);`0473` 在 6.1 s 内布通 92/92,`0599` 在
23.1 s 内布通 141/141,`0496` 在 CPU/并发运行下耗时 777 s。D* D3-A 抽查
(`current_dstar_d3a`)给出与基板相同的 121.852 mm 和 2.899 过孔;放置搜索
默认关闭且未变,因此未重跑 D* 放置搜索。

### 密集总线层规划

本节记录 v0.3.0 时期的层规划运行;下文的结构化修复与嵌套扇出取代了它的
`0496` 结果。密集元件总线的自动层规划、布线顺序与局部窗口修复(见[布线算法](router.zh.md#布线算法))
已用同一 harness 在完整 247 块基板上重跑验证,结果写入
`rurouting_results_window2_*` 目录。D2/D3-A/D3-B 仍与 D3-C 在 CPU 栅格化下
并发运行,因此墙钟时间仅供参考。与上文修复分支运行相比,247 块板中有 241 块
逐字段一致,除 `0496` 外各 split 的 Clean Pass、未布通与 DRV 数均未变化:

| Split | Boards | Clean Pass | Unconn. | DRV | Routability | Pot. | Mean WL | Mean vias | Mean time |
|-------|-------:|------------|--------:|----:|-------------|------|---------|-----------|-----------|
| D2, synthetic | 128 | 128/128 (100%) | 0 | 0 | 1.000 | 17.25 | 342.029 mm | 3.766 | 1.36 s |
| D3-A, real | 99 | 99/99 (100%) | 0 | 0 | 1.000 | 23.73 | 121.806 mm | 2.949 | 1.14 s |
| D3-B, real | 10 | 10/10 (100%) | 0 | 0 | 1.000 | 66.05 | 430.600 mm | 16.5 | 5.19 s |
| D3-C, real (10-board subset) | 10 | 9/10 (90%) | 2 | 0 | 0.998 | 159.15 | 1173.669 mm | 82.5 | 98.3 s |

D2 与 D3-B 无任何字段变化。4 块 D3-A 板线长/过孔变化而 Clean Pass 不变:
`0033` 以 81.100 mm 和 2 个过孔布通 9/9(原为 103.782 mm、0 个过孔),
`0048` 以 96.870 mm 和 6 个过孔布通 13/13(原为 77.647 mm、8 个过孔),
`0049` 以 74.926 mm 和 10 个过孔布通 13/13(原为 74.497 mm、7 个过孔),
`0098` 以 76.804 mm 和 6 个过孔布通 24/24(原为 78.307 mm、4 个过孔)。
D3-C 上仅 `0496` 与 `0546` 变化:`0496` 由 77/83 变为 81/83,未布通记录由
6 降至 2,线长 627.9 mm、82 个过孔(原为 640.5 mm、94 个过孔);剩余 2 条为
`/LCD_COM3` 与 `/LCD_SEG7`。`0546` 以 1811.3 mm 和 16 个过孔布通 144/144
(原为 1852.8 mm、11 个过孔)。`0496` 在并发 CPU 运行下耗时 876 s。放置搜索
默认关闭且未变,因此未重跑 D* 放置搜索。

### 结构化密集总线车道修复

本节记录嵌套面向行扇出之前的 82/83 状态;下一节闭合最后一块板。当协商轮与
局部窗口修复之后,存在交叉密集总线的板仍有不超过两条连接未布通时,
布线器会把总线作为整体,按有序车道引导重新规划(见[布线算法](router.zh.md#布线算法)):
焊盘层正面车道、相对层主干车道与带错开入口过孔槽位的绕行扇出,并按车道顺序、
严格层锁定布线。仍与新总线保持间距的异网走线保留原铜,被挤开的连接绕行重布,
仍然失败的连接先在保护已提交总线连接的前提下恢复,最后再做一次不带保护的重协商;
只有修复结束时未布通连接数减少,修复才提交,并报告为 `dense_bus_recovered`,
同时保留更细网格细化路径。

完整 247 板基板重跑(`rurouting_results_busfix_d2`、
`rurouting_results_busfix_d3a`、`rurouting_results_busfix_d3b`、
`rurouting_results_busfix_d3c`)使用同一 harness 与 KiCad 9.0.8。D2/D3-A/D3-B
仍与 D3-C、D3-C* 在 CPU 栅格化下并发运行,因此墙钟时间仅供参考。与上一次密集
总线运行(`window2_*`)相比,247 块板中有 245 块逐字段一致,Clean Pass、未布通
与 DRC 均无回退,唯一的指标变化来自 `0496`:

| Split | Boards | Clean Pass | Unconn. | DRV | Routability | Pot. | Mean WL | Mean vias | Mean time |
|-------|-------:|------------|--------:|----:|-------------|------|---------|-----------|-----------|
| D2, synthetic | 128 | 128/128 (100%) | 0 | 0 | 1.000 | 17.25 | 342.029 mm | 3.766 | 1.47 s |
| D3-A, real | 99 | 99/99 (100%) | 0 | 0 | 1.000 | 23.73 | 121.806 mm | 2.949 | 1.23 s |
| D3-B, real | 10 | 10/10 (100%) | 0 | 0 | 1.000 | 66.05 | 430.600 mm | 16.5 | 4.59 s |
| D3-C, real (10-board subset) | 10 | 9/10 (90%) | 1 | 0 | 0.999 | 159.37 | 1172.107 mm | 82.1 | 106.8 s |

D2 行与 `rurouting_results_window2_d2` 逐字段一致,D3-B 行与
`rurouting_results_window2_d3b` 逐字段一致。D3-A 的 99 块板中有 98 块逐字段
一致;`0024` 只改变 SES 走线分段(track_count 643 -> 59;线长 22.121427 ->
22.121491 mm;过孔与 Clean Pass 不变),原因是非优化器铜路径现在会去掉共线
顶点。D3-C 的 9 块板逐字段一致,`0496` 由 81/83 变为 82/83:未布通与 DRC
记录由 2 降到 1(唯一剩余记录就是缺失连接,因此没有 error 级非连通性 DRC),
线长由 627.864 降到 612.244 mm,过孔由 82 降到 78,track_count 由 411 升到
476。补上的连接是 `/LCD_COM3` 与 `/LCD_SEG7`;该修复把 `/Net-(C1-Pad1)` 与
`/LCD_SEG13` 移到更长的路径,并挤开 `/P3`,后者成为唯一未布通连接(U1-19 到
P3-1)。它的引脚位于一个被 U1 焊盘行与外露焊盘、总线入口过孔行、
`/Net-(P4-Pad1)` 焊盘层斜线与 `/B_LIGHT` 封住的凹槽中;焊盘层逃逸必须穿过
U2 焊盘/源过孔行之间的狭窄左侧通道,而该通道已被 `/Net-(P4-Pad1)`、
`/B_LIGHT`、`/LED_2`、`/B_MODE`、`/Net-(P10-Pad1)`、`/Net-(C1-Pad1)` 与
`/LCD_SEG13` 占用。闭合它需要对该左侧走廊连接群做协同重布;`0496` 网表在默认
45° 与过孔规则下仍可布通,因此剩余差距在搜索质量,而非物理或规则极限。
在独立的默认 harness 运行中,`0496` 在 140 um 细化网格上得到相同的 82/83、
612.244 mm、78 个过孔与 476 条走线,耗时 989 s(接受 2 次细化、1 次同网格
顺序重试);唯一未布通记录为 `/P3`,没有非连通性 DRC。

D3-C* 布局搜索重跑(`rurouting_results_busfix_d3c_placement`,由相同设置的并发
分段运行合并)相对记录的基线(`rurouting_results_d3c_placement`)保持 Clean Pass
9/10:`0496` 由 77/83 变为 82/83,未布通与 DRC 记录由 6 降到 1;平均线长从
1116.655 变为 1158.974 mm,平均过孔从 77.700 变为 81.900,平均墙钟时间从
664.5 降到 346.6 s。`0496` 的布局搜索未移动器件,并回退到其基线路径;该路径
现在与默认运行相同,为 82/83、612.244 mm 与 78 个过孔(含布局试验耗时 2191 s)。
10 块板的 Clean Pass 结果均不变;全集共移动 12 个器件,全部为不超过 200 um 的
平移,固定/锁定器件从未移动。3 块板与记录基线逐字段一致(`0423`、`0448`、
`0571`),其余 7 块板不同(包括上文 `0496`;另 6 块为 `0400`、`0473`、`0520`、
`0546`、`0599`、`0626`,差异在线长、过孔、走线数或布局结果),原因是该基线
记录之后分支的布线默认值发生了变化(粗网格/缺陷修复批次与密集总线规划/顺序/
窗口);与当前分支的默认 D3-C 运行相比,布局搜索在 6 块板上改善线长(`0400`、
`0423`、`0473`、`0520`、`0546`、`0599`),在 4 块板上回退到默认路径(`0448`、
`0496`、`0571`、`0626`)。D3-C* 的各分段与 247 板运行以及彼此并发,因此墙钟
时间仅供参考;布局搜索默认关闭。

### 嵌套面向行扇出

车道规划现在还会把密集走廊中的四条面向行 back 连接打包为嵌套扇出(见
[路由器算法](router.zh.md#routing-algorithm)):外侧源过孔落到自己的车道行,
最内侧源过孔移到目标行并位于前一源过孔列,中间车道先在源过孔行与前一条下沉
车道下方绕过,再回到自己的车道。扇出去掉了原先封住封装旁走廊的源过孔栅栏,
因此受保护恢复可以布通使用该走廊的侧引脚与另一侧连接。247 板基板重跑
(`rurouting_results_fan_d2`、`rurouting_results_fan_d3a`、
`rurouting_results_fan_d3b`、`rurouting_results_fan_d3c`)使用同一 harness
与 KiCad 9.0.8,并采用 CPU 障碍图栅格化(容器内 GPU 适配器不可用),因此墙钟
时间仅供参考。与上一次密集总线运行(`busfix_*`)相比,247 块板中有 246 块
逐字段一致,Clean Pass、未布通与 DRC 均无回退,只有 `0496` 变化:

| Split | Boards | Clean Pass | Unconn. | DRV | Routability | Pot. | Mean WL | Mean vias | Mean time |
|-------|-------:|------------|--------:|----:|-------------|------|---------|-----------|-----------|
| D2, synthetic | 128 | 128/128 (100%) | 0 | 0 | 1.000 | 17.25 | 342.029 mm | 3.766 | 1.29 s |
| D3-A, real | 99 | 99/99 (100%) | 0 | 0 | 1.000 | 23.73 | 121.806 mm | 2.949 | 1.05 s |
| D3-B, real | 10 | 10/10 (100%) | 0 | 0 | 1.000 | 66.05 | 430.600 mm | 16.5 | 3.89 s |
| D3-C, real (10-board subset) | 10 | 10/10 (100%) | 0 | 0 | 1.000 | 160.05 | 1173.994 mm | 83.3 | 101.3 s |

D2、D3-A 与 D3-B 与 `busfix_*` 逐字段一致。D3-C 的 9 块板逐字段一致,
`0496` 由 82/83 变为 83/83:未布通与 DRC 记录由 1 降到 0,线长由 612.244
升到 631.113 mm,过孔由 78 升到 90,track_count 由 476 升到 526。最终布局把
`/Net-(C1-Pad1)` 直接在 QFN 下方的 B.Cu 上走直,并把 `/P3` 与
`/Net-(P4-Pad1)` 移到左侧走廊并用过孔;`/LCD_COM3` 与 `/LCD_SEG7` 保持
布通。`0496` 的独立默认 harness 运行(`root0496/run_fanonly`)在 140 um
细化网格上得到相同的 83/83、631.113 mm、90 个过孔与 526 条走线,耗时 914 s
(接受 2 次细化、1 次同网格顺序重试),没有未布通连接,也没有 error 级 DRC。
显式 14 um 运行以 9m23s 得到相同的 SES 几何。

D3-C* 布局搜索重跑(`rurouting_results_fan_d3c_placement`,由相同设置的并发
分段合并)Clean Pass 达到 10/10,高于 `rurouting_results_busfix_d3c_placement`
的 9/10:只有 `0496` 变化(83/83 而非 82/83;未布通/DRC 1 -> 0;
612.244 -> 631.113 mm;78 -> 90 个过孔;476 -> 526 条走线),其余 9 块板逐字段
一致。平均线长从 1158.974 变为 1160.861 mm,平均过孔从 81.900 变为 83.100,
平均墙钟时间从 346.6 降到 341.9 s(`0496` 含布局试验由 2191 降到 2094 s)。
全集共移动 12 个器件,全部为不超过 200 um 的平移,固定器件从未移动,4 块板
(含 `0496`)回退到基线布局。与记录的分支前基线
(`rurouting_results_d3c_placement`)相比,10/10 对比 9/10:平均线长
1116.655 -> 1160.861 mm,平均过孔 77.700 -> 83.100,平均墙钟时间
664.5 -> 341.9 s;3 块板保持逐字段一致(`0423`、`0448`、`0571`),其余
7 块不同,原因是该基线记录之后分支的布线默认值发生了变化(粗网格/缺陷修复
批次与密集总线规划/顺序/窗口)。布局搜索默认关闭。D3-C* 的各分段与 247 板
运行以及彼此并发,因此墙钟时间仅供参考。

### 多引脚 attach

多引脚网络的生成树连接在主导通轮中做 A* 搜索时,会把该连接当前连通分量内
所有引脚的焊盘单元加入源集合(见[布线算法](router.zh.md#布线算法))。该扩展对
受引导的密集总线连接、末段窗口与密集总线修复,以及交叉密集总线至少有 8 条
交叉连接的板关闭。在 247 块基础板中,这只排除了 `0033` 与 `0496`:`0033`
不受影响且逐字段一致,`0496` 保持与 0.4.0 完全相同的布线(同样
1,327,860,928 个 A* 节点;SES 仅 host 版本字符串不同)。247 板基础重跑使用相同
harness 与 KiCad 9.0.8,采用 CPU 障碍图栅格化并与 D* 运行重叠,因此墙钟时间仅
供参考:

| Split | 板数 | Clean Pass | 未连通 | DRV | 可布率 | Pot. | 平均线长 | 平均过孔 | 平均耗时 |
|-------|-----:|------------|-------:|----:|--------|------|----------|----------|----------|
| D2(合成) | 128 | 128/128(100%) | 0 | 0 | 1.000 | 17.25 | 342.157 mm | 3.727 | 1.37 s |
| D3-A(真实) | 99 | 99/99(100%) | 0 | 0 | 1.000 | 23.73 | 121.011 mm | 2.687 | 1.16 s |
| D3-B(真实) | 10 | 10/10(100%) | 0 | 0 | 1.000 | 66.05 | 425.832 mm | 15.5 | 5.34 s |
| D3-C(真实,10 板子集) | 10 | 10/10(100%) | 0 | 0 | 1.000 | 160.05 | 1147.995 mm | 78.8 | 106.96 s |

与上文 0.4.0 行相比,平均线长/过孔从 342.029/3.766 变为 342.157/3.727(D2)、
121.806/2.949 变为 121.011/2.687(D3-A)、430.600/16.5 变为 425.832/15.5
(D3-B)、1173.994/83.3 变为 1147.995/78.8(D3-C)。没有 Clean Pass、未连通或
error 级 DRC 回退;247 块板中 53 块铜线发生变化,194 块逐字段一致(包括
`0033` 与 `0496`)。A* 节点数在 D2 下降 16.5%,在 D3-A 上升 3.4%、D3-B
上升 30.9%、9 块非宽总线 D3-C 板上升 9.2%;`0496` 节点数不变。下方 D* 布局
搜索行使用同一二进制重跑;`0496` 复用 0.4.0 的 D3-C* 行,因为宽总线门控使
其布线完全相同。

## 已发表的 PCBWorld-Bench 结果

下表是 PCBWorld 论文主表 **Table 3**（`@5` 协议：每板 5 次 rollout，按论文
评分器选最佳一次），来自 arXiv:2607.05915v5。它覆盖 D2、D3-A（99 板）和
D3-B（10 板）；论文 Table 3 不含 D3-C。每个单元格为
`CP / Pot. / Rout. / Time (s)`。除特别说明外，这些行未在本地重跑。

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

论文还在 Table 24 给出 D2/D3-A/D3-B 的**单次 rollout（`@1`）**重评分，并在
Table 4（CP@5）与 Table 30（`CP@1`、`CP@5`、`Rout.@1`、`Rout.@5`）给出
**完整 split** 的 D3-B（287 板）与 D3-C（292 板）结果。完整 D3-C split 不是
下文使用的 10 板 `hard.test` 子集；其数字单独列出仅作背景：

| 方法 | n | CP@1 | CP@5 | Rout.@1 | Rout.@5 |
|------|---:|---:|---:|---:|---:|
| Freerouting | 263 | 0.285 | 0.484 | 0.806 | 0.823 |
| OrthoRoute | 274 | 0.000 | 0.000 | 0.300 | 0.300 |
| KiCadRoutingTools | 266 | 0.082 | 0.082 | 0.659 | 0.659 |
| PPO | 292 | 0.009 | 0.020 | 0.274 | 0.391 |
| PPO (w/o finish) | 292 | 0.005 | 0.010 | 0.268 | 0.365 |
| Random | 292 | 0.000 | 0.000 | 0.151 | 0.242 |
| Greedy | 292 | 0.003 | 0.003 | 0.240 | 0.246 |
| PPO-guided Greedy | 292 | 0.004 | 0.007 | 0.162 | 0.240 |

`n` 为有结果的 D3-C 板数；缺失的结果按 0 计。Table 4 将 CP@5 四舍五入为
Freerouting 0.48、PPO 0.02、PPO w/o finish 0.01。

## 跨协议的 PCBWorld 结果

已发表与自报结果现在覆盖多种 PCBWorld 协议。下面这张汇总表为每一行记录
来源、类型与协议；`not reported` 表示该来源没有评测（或没有报告）该 split，
而不是 0。这里的 D3-C 是固定的 10 板 `hard.test` 子集（两层、超过 100 焊盘），
与 PCBRouteAgent 使用的是同一集合。不要把不同协议的行当作同一排行榜直接
比较：协议列记录了 `@1` 与 `@5`、时间预算、重试/角度修复/降宽，以及 DRC 裁判。

预算与裁判汇总:PCBWorld 论文行(Table 3 `@5`、Table 24 `@1`)报告每次
rollout 的时间,但没有固定墙钟预算,裁判是 PCBWorld 官方 KiCad 9 Engine。
PCBRouteAgent 没有报告固定墙钟预算(每板 12 次重规划、每连接最多 4 次、
5 个批量轮,以及 32k/64k 输出 token 限制),并说明使用 PCBWorld 的
KiCad-based board evaluator 评分。Koppar 未说明时间上限,每板一次尝试,
裁判为 KiCad 10.0.4。DeepPCB 每次尝试 3 分钟,用本地 KiCad DRC 评分;
ProtoFlow 每次尝试上限 30 分钟,用 KiCad DRC;TraceMaker 每板 120 秒,
裁判为 KiCad 10.0.6;fluxpcb 每格 900 秒(另加 120 秒收尾),用 KiCad DRC
(其 PCBWorld 记录未注明版本);rurouting 使用默认布线器(无时间预算)和
stock KiCad 9.0.8 AppImage,不是 PCBWorld Engine。

| 方法 | 来源 / 类型 | 协议 | D2 | D3-A (99) | D3-B (10) | D3-C (10) |
|------|-------------|------|----|-----------|-----------|-----------|
| Reference | PCBWorld 论文 Table 3 | 人工参考，@5，KiCad 9 引擎 | n/a | 1.00 | 1.00 | not reported |
| Freerouting | PCBWorld 论文 Table 3 | @5，KiCad 9 引擎 | 1.00 | 0.80 | 0.78 | not reported |
| OrthoRoute | PCBWorld 论文 Table 3 | @5，KiCad 9 引擎 | 0.01 | 0.02 | 0.00 | not reported |
| KiCadRoutingTools | PCBWorld 论文 Table 3 | @5，KiCad 9 引擎 | 1.00 | 0.74 | 0.20 | not reported |
| GPT-5.4 | PCBWorld 论文 Table 3 | @5，LLM 智能体 | 0.96 | 0.65 | 0.00 | not reported |
| GPT-5.4-mini | PCBWorld 论文 Table 3 | @5，LLM 智能体 | 0.58 | 0.28 | 0.00 | not reported |
| GPT-5.4-nano | PCBWorld 论文 Table 3 | @5，LLM 智能体 | 0.55 | 0.30 | 0.00 | not reported |
| Qwen3.5-397B | PCBWorld 论文 Table 3 | @5，LLM 智能体 | 0.33 | 0.34 | 0.00 | not reported |
| PPO | PCBWorld 论文 Table 3 | @5，RL | 1.00 | 0.86 | 0.45 | not reported |
| GRPO | PCBWorld 论文 Table 3 | @5，RL | 1.00 | 0.85 | 0.10 | not reported |
| PPO (terminal) | PCBWorld 论文 Table 3 | @5，RL | 0.92 | 0.82 | 0.38 | not reported |
| PPO (w/o finish) | PCBWorld 论文 Table 3 | @5，RL | 1.00 | 0.94 | 0.42 | not reported |
| Freerouting | PCBRouteAgent 论文 Tables 1-4 | D2/D3-A/D3-B 为 PCBWorld @1 均值；D3-C 为本地 @1 | 1.000 | 0.750 | 0.640 | 0.300 |
| Reference | PCBRouteAgent 论文 Table 4 | D3-A/D3-B 为 PCBWorld @1 参考；D3-C 为本地 @1 | n/a | 1.000 | 1.000 | 0.900 |
| PCBWorld 智能体（Claude Haiku 5.5） | PCBRouteAgent 本地复现 | 本地评测器，@1 | 0.633 | 0.343 | 0.000 | 0.000 |
| PPO | PCBRouteAgent 论文 Tables 1-4 | D2/D3-A/D3-B 为 PCBWorld @1 均值；D3-C 为本地 @1 | 0.980 | 0.680 | 0.210 | 0.000 |
| PCBRouteAgent（Claude Haiku 5.5） | 预印本 arXiv:2611.08175v2 | 本地评测器，@1；D3-B 含重试/角度修复 | 1.000 | 0.929 | 0.800 | 0.100 |
| PCBRouteAgent（Claude Opus 5.5） | 预印本 arXiv:2611.08175v2 | 本地评测器，@1；D3-B 含重试/角度修复；D3-C 为本地评测 | 1.000 | 0.949 | 1.000* | 0.400 |
| Koppar | 自报博客 | KiCad 10.0.4 裁判，每板 1 次，无重试/单独设置 | not reported | 1.000 | 1.000 | not reported |
| DeepPCB | 自报案例 | 每次 3 分钟；D3-A 每板 1 次，D3-B 每板 3 次全部计入 | not reported | 0.929 | 0.800 | not reported |
| ProtoFlow Studio（Claude Opus 5.5） | 自报厂商报告/页面 | 每次上限 30 分钟；D3-A 每板 1 次，D3-B 每板 3 次 | not reported | 1.000 | 1.000 | not reported |
| TraceMaker | 自报 GitHub 基准记录 | 每板 120 秒、1 次；KiCad 10.0.6 裁判，CPU-only | not reported | 0.980 | 1.000 | 0.900 |
| fluxpcb | 自报 GitHub 研究 | 每格 900 秒、每板 3 次；Freerouting 2.5.0 + 规则修复，KiCad DRC | not reported | 1.000 | 1.000 | 0.800 |
| **rurouting** | 本仓库，本地，0.4.0 | 默认配置：20 线程、CPU 障碍图（容器内 GPU 不可用）、45 度规则、严格过孔 DFM、焊盘逃逸降宽；stock KiCad 9.0.8 裁判 | **1.000** | **1.000** | **1.000** | **1.000** |

`*` PCBRouteAgent 的 D3-B 结果包含对未评分模型响应失败的重试以及最多五次
带保护的角度修复（angle repair）；论文明确指出它不是严格的首次尝试 `@1`
估计。其他 split 也应用带保护的角度修复（每板评分一个结果）；只有 D3-B 的
**重试**部分被作者明确标为超出干净 `@1` 协议。

非论文行的协议说明：

- **PCBRouteAgent**（arXiv:2611.08175v2，预印本）：每板评分一个结果；其
  Tables 1-4 中 D2/D3-A/D3-B 的已发表基线数值使用 PCBWorld `@1` 均值，
  而 PCBWorld-Haiku 行为本地复现，D3-C 全部为本地评测。D3-B 结果包含对未
  评分模型响应失败的重试以及最多五次带保护的角度修复（仅在连通性、DRC 与
  线长均不变差时接受），因此不是严格的首次尝试估计；其他 split 也使用带保护
  的角度修复。未报告固定墙钟预算；重规划与 token 预算见上方汇总。
- **Koppar**（2026-10-22，2026-12-04 更新）：用 PCBWorld 官方流水线准备两个
  集合，每板一次尝试，无重试、无单独设置；但裁判使用 **KiCad 10.0.4**，而非
  PCBWorld 的 KiCad 9.0.8。10 月记录每板中位时间 4.7 s（D3-A）与 6.5 s
  （D3-B）；12 月重跑为 5.0/7.6 s。其页面同时列出 DeepPCB 0.929/0.800 与
  PCBWorld `@1` 基线。
- **DeepPCB**（2026-09-28）：使用其标准布线模型，未针对基准调参；每次尝试
  在 **3 分钟**引擎时间后评分（基准本身不设时限，DeepPCB 看完曲线后选择
  3 分钟）；D3-A 每板 1 次（92/99），D3-B 每板平均 3 次（24/30，全部计入）。
  首次 Clean Pass 中位时间 38 s / 46 s；6 mil 走线先舍入为 0.152 mm，再由
  KiCad 写回时恢复规则宽度。D2/D3-C 未报告。
- **ProtoFlow**（厂商页面 2026-10-13 发布、10-19 更新；Zenodo 技术报告
  2026-10-31）：ProtoFlow Studio 搭配 Claude Opus 5.5；每次尝试上限
  **30 分钟**；D3-A 每板 1 次（99/99），D3-B 每板 3 次（30/30）；中位时间
  32 s / 46 s；3 分钟窗口为 0.929 / 0.933；一块 D3-A 板在文件保存修复后
  重跑（对比表保留原始单次分数）。D2/D3-C 未报告。
- **TraceMaker**（2026-10-16，GitHub 基准记录 `m17-pcbworld-d3`）：
  `bench/run.py --set pcbworld-d3-test --time 120 --jobs 3 --threads 8`，
  每板运行一次，CPU-only 二进制；裁判为 `kicad-cli` **10.0.6**
  （`kicad/kicad:10.0.6`），按相对输入新增的 error 加连通性判定。同一记录中
  Freerouting 2.1.0 重跑（每板 3 次、同一裁判）在 D3-A/D3-B/D3-C 的 `@1`
  均值为 0.670/0.500/0.200（best-of-3 为 0.737/0.500/0.300），再次说明协议
  敏感性。
- **fluxpcb**（2026-11-25，代码 `02a65b3`）：每格 900 秒（另加 120 秒收尾）、
  6 个工人、每板 **3 次独立运行**；详细布线器为 Freerouting 2.5.0（2 线程、
  15 遍、240 秒上限，超时后 8 线程重跑），加规则修复算子与事务门，不使用
  LLM；按 KiCad DRC error 级违规与零未连接判定。D3-C 24/30（每次运行口径
  8/10）；失败的两块为 `0496`（预算）与 `0599`（27 错 + 28 开路）。D2 未报告。
- **rurouting**（本仓库）：本容器 20 逻辑 CPU 上的 0.4.0 本地默认 release
  构建，CPU 障碍图栅格化（容器内 GPU 适配器不可用），45 度规则，严格过孔 DFM
  默认值（盘内与接触焊盘关闭），优化器、四轮协商、自动网格细化，以及自动
  焊盘逃逸降宽重试；用 stock KiCad 9.0.8 AppImage 与本仓库 `score.py` 评分
  （不是 PCBWorld Engine）。D3-C 的降宽/重试披露见上方 D3-C 一节；
  D2/D3-A/D3-B 行来自同一轮 0.4.0 重跑。

### D3-C（10 板子集）详细对比

PCBRouteAgent 的 Table 4 是另一个公开的 D3-C（10 板）逐指标对比；其协议为
本地 `@1` 评测与 PCBWorld KiCad 评测器。rurouting 行是上方本地逐板结果的平均
（时间在逐板表中给出；同行未报告时间）。

| 方法 | CP | Pot. | Rout. | DRV | WL (mm) | Via |
|------|---:|---:|---:|---:|---:|---:|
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
| **rurouting（本地，0.4.0）** | **1.000** | **160.05** | **1.000** | **0.00** | **1173.994** | **83.3** |

rurouting 的 DRV 均值是不含缺失连接的 error 级 DRC 记录平均值(10 个板共
0 条);未布通连接在逐板表中单独计为 `Unconn.`。0.4.0 运行达到 **1.000**
Clean Pass(10/10),高于本地参考布局的 **0.900**。注意该 10 板子集上
**Reference** 的 CP 为 **0.900**（DRV 8.80、Rout. 0.938），
不是 1.00:参考布局本身也不能在全部 10 块板上通过零错误 Clean Pass 判定。
PCBRouteAgent 论文的 D3-B 结果使用重试/角度修复；其 D3-C 行全部为本地评测。

协议敏感性足以让 Freerouting 的头条数字随 harness 明显变化：PCBWorld
Table 3（`@5`）的 D2/D3-A/D3-B 为 1.00/0.80/0.78；PCBWorld `@1` 为
0.98/0.75/0.64；PCBRouteAgent 本地 `@1` 为 1.000/0.750/0.640；
TraceMaker 重跑（每板 120 秒、KiCad 10.0.6）在 D3-A/D3-B/D3-C 的 `@1` 均值为
0.670/0.500/0.200；D3-C 在 PCBRouteAgent 本地评测为 0.300。请在相同协议内
比较，不要跨协议混比。

## 其他基准（非 PCBWorld 协议）

这些工作使用不同的数据集、验收标准或任务定义，不进入上面的 PCBWorld 表：

- **Koppar 的 8 板与 25 板开源硬件基准**（Koppar-AI/autorouter-bench；
  1200 秒上限、KiCad 10.0.4 裁判）：针对 8 与 25 个公开板，不是 PCBWorld
  split。
- **PrimePCB**（arXiv:2612.31262；`evolvent-ai/PrimePCB`）：50 个任务的
  布局+布线端到端基准，包含制造、SPICE、机械与 craft 等联合判定。
- **Arcanum Labs 的 DeepPCB**（arXiv:2612.22897；`arx-lab/deeppcb`）：
  来自 11 个开源设计的 14 个布局任务，包含布局/布线与 107 条工程判据；
  与上方厂商 DeepPCB 的 PCBWorld 案例不同。
- **PCBInnoBench**（NeurIPS 2026 Evaluations & Datasets）：LLM 智能体在
  真实 PCB 设计与升级工作流上的基准。
- **CADET**（arXiv:2611.16913）：使用 PCBWorld 的 99 个 D3-A 板,但把 283 个
  两层 D3-B 板自定义划分为 142 个 reference / 141 个 test,不是官方 10 板
  D3-B 子集。其 D3-B test CP 为 67.2%（BC+RL，`@1`），RL-only 为 38.0%；
  D3-A CP 为 89.5%；D3-C 未报告。
- **gpuroute**（PyPI 自报）：其 `109/109` Clean 声明使用自己的基准封装与
  “KiCad-7”严格检查，而不是 PCBWorld 的 KiCad 9 协议；D3-C 未报告。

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
早期 GPU 运行会尝试栅格化每个符合条件的映射。在 D3-B 基准板
`0004_MOD-MPU9150_mod-mpu9150` 上,两次默认线程运行在 CPU-only 构建下为
15.34/15.51 s,启用 GPU feature 后为 13.95/14.11 s(26 张障碍图由 GPU 栅格化),
SES 输出逐字节一致。小板的一次性 GPU 设备与 pipeline 初始化(每进程约
0.23-0.30 s)可能超过建图本身;在 12 块板的抽样中,GPU 只在这块大板上更快。
A* 与 DRC 仍在 CPU 上执行。

GPU 障碍图路径现在默认使用 `auto` 策略:一次路由的前 `gpu_min_builds`
(默认 8)次建图留在 CPU,后续重建只有在地图为 1M-20M 层单元且满足
`gpu_max_elements`/`gpu_max_tiles` 时才尝试 GPU。`--router.gpu.policy
always` 恢复无条件尝试以便 A/B 对比,`off` 或 `--router.gpu.enabled=false`
始终使用 CPU。在 D2/D3-A/D3-B/D3-C 的 43 块配对样本上,GPU 障碍图栅格化的
建图净成本为 +5.2 s(39 块更慢,只有 4 块重建 86-177 次的重修复板更快),
而布线时间的主导项是优化器候选搜索而非建图(D2/D3-C 的 A* 节点占 76-81%)。
auto 策略让单次建图的板留在 CPU,并把 GPU 使用限制在有利尺寸窗口内会多次
重建的板上;`--router.gpu.min_builds`、`gpu_auto_min_elements` 与
`gpu_auto_max_elements` 可覆盖这些阈值。

`v0.2.5` 重跑(包含 issue #40-#48 的 main;`v0.3.0` 未改变布线默认值与
SES 几何)结果为 D2 128/128、D3-A 99/99、
D3-B 10/10 与 D3-C 9/10 Clean Pass。D2/D3-A/D3-B 仍为 100% Clean Pass 且
error 级 DRC 记录为 0;密集元件排序、本地间距导入与过孔几何余量使其平均
线长和过孔数略有变化(342.0/121.9/435.1 mm,3.77/2.89/16.4 个),split
potential 与 routability 不变。平均墙钟时间为 1.34 s(D2)、1.00 s(D3-A)、
2.93 s(D3-B)与 124.8 s(D3-C),所有板都使用 GPU 障碍图。D3-C 是固定的 10 板
子集,不是完整 292 板 split;逐板结果与唯一失败见上方 D3-C 一节。在 0.4.0
中,嵌套面向行扇出闭合了最后一块板:247 板基板重跑为 D2 128/128、D3-A 99/99、
D3-B 10/10、D3-C 10/10,error 级 DRC 为 0;D3-C* 布局重跑为 10/10;见上方
“嵌套面向行扇出”一节。

`v0.2.4` 代码库的完整 237 板重跑结果为 D2 128/128、D3-A 99/99、D3-B 10/10
Clean Pass、0 条 error 级 DRC 记录。该轮在 NVIDIA GeForce RTX 2060(Vulkan)上
使用 GPU 障碍图。平均墙钟时间为 1.36 s(D2)、1.50 s(D3-A)与 4.41 s(D3-B);
`v0.2.3` 记录在 GPU 设备创建失败后使用 CPU 图,因此这些时间不能直接比较。
默认 45 度规则使平均线长从 D2 的 325.0 增至 341.5 mm、D3-A 的 117.0 增至
122.8 mm、D3-B 的 418.0 增至 437.8 mm;potential 与 routability 不变。原先
被困焊盘的 D3-A 板 `0024_memsarray_mems_modules` 由自动焊盘逃逸降宽回退
解决;它把受影响网类按 90% 宽度重布,并恢复所有合法线段,不启用盘内过孔或
其他策略放宽。焊盘逃逸原因见[性能说明](performance-notes.zh.md)。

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

表格中的 `Unconn.` 是仍未布通的必需连接数;KiCad 也会把每条缺失连接报告为
error 级记录,因此评分器的合并字段 `drc_errors` 会计入它们,而 D3-C 表中的
`DRV` 列不包含缺失连接记录。未布线输入板上已有的 DRC 记录会进入初始
potential;它们不会从已布线板的 clean-pass 判定中扣除,Clean Pass 要求已布线
板自身 error 级记录为 0。

本地 DRC 内核是 stock KiCad 9.0.8 AppImage,不是 PCBWorld Engine 的 patched
9.0.8 分支。官方 Engine 解除了 KiCad 按类型限制的 DRC 报告上限并修补了 PNS
确定性;本轮没有板触发上限问题(D3-C 准备阶段的 `make_guide` 日志在每次试验
都报告 `truncated: false`)。237 个 D2/D3-A/D3-B 最终板的 error 级 DRC 记录
均为 0;D3-C 有 3 个板不是,详见上方。这些数字应视为可复现的本地对照,不是
PCBWorld 作者官方排行榜提交。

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
- **D3-C**:`d3.json` 中固定的 10 板 `hard.test` 列表(超过 100 焊盘的两层板;
  与 PCBRouteAgent 的 `configs/board_lists/d3c_test.txt` 相同),对相应 10 个
  PCBench 目录运行同一官方 `pcbench_prep` 链路。`sort_prefix.py` 按整个
  1182 板语料编号,因此该子集在 `make_dsn_orp.py` 之前按 `d3.json` 的官方
  `<NNNN>_<name>` id 映射文件夹。本地准备使用预编译的 stock KiCad 9.0.8
  AppImage 提供 `kicad-cli` 与 `pcbnew`:`make_guide` 在全部 10 个板的每次
  DRC 试验都报告 `truncated: false`,因此 stock 的按类型 DRC 上限没有影响
  guide 宽度。该 10 板子集不同于 PCBWorld 完整 292 板 D3-C split(2-8 层)。

- **D\* 布局搜索 split**:`bench/pcbworld/prepare_d_star.py` 从基础数据派生
  D2*、D3-A*、D3-B* 与 D3-C*,只做字节保持的锁定插入:关键机械/接口/模块
  器件以及 D3 中至少 40 引脚的器件在 DSN 与 KiCad PCB 中锁定;D2* 因合成板
  只有单焊盘封装,改为每个网络固定一个确定性锚点。生成副本与 manifest 位于
  被 git 忽略的 `reference/pcbworld_data_d_star/`。精确规则、零固定/零可移动
  板与复现命令见
  [bench/pcbworld](../bench/pcbworld/README.zh.md#d-布局搜索验证)。

这些数据根目录很大且由外部仓库生成,因此不纳入 Git。
