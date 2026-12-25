# 布线器架构

> English | [简体中文](router.zh.md)

`rurouting` 是一个无头 Specctra DSN 自动布线器。它沿用 Freerouting 的流水线
(`DSN -> 板级与规则模型 -> 自动布线 -> DRC -> SES`),同时让实现保持精简、
确定性,并且不包含 GUI 或服务端代码。

## 流水线

1. `src/sexpr.rs` 对 S-expression 语法做词法解析,包括 DSN 的
   `string_quote` 设置。
2. `src/dsn.rs` 把解析出的作用域转成 `src/model.rs` 中的板级模型:层、
   板框、焊盘、网络、网类、过孔、禁布区、平面和已有布线。
3. `src/grid.rs` 为每个网类构建一张带间距的障碍图。
4. `src/router.rs` 把网络拆成两引脚连接,用 A* 布线,并支持过孔、拆线重布
   和路径拉直。
5. `src/drc.rs` 在每一层上用扫描线检查间距。
6. `src/ses.rs` 写出布线后的会话文件。

坐标使用精确整数:DSN 坐标乘以文件 resolution,例如
`(resolution um 10)` 下的坐标 `100` 变成 `1000` 个板级单位。
`src/geom.rs` 用整数运算处理点、线段、多边形和形状距离。

## DSN 支持

| 作用域 | 支持内容 |
|--------|----------|
| `structure` | 层、板框路径、过孔名、width/clearance 规则、禁布区、平面 |
| `placement` | 元件、放置、旋转、正反面、`place_control` 翻转风格 |
| `library` | 封装与引脚、焊盘栈(circle、rect、polygon、path 形状) |
| `network` | 带 pins/fromto 的网络、带 width/clearance 规则的网类 |
| `wiring` | 已有走线和过孔 |

`(clearance 50 (type smd_smd))` 这类带类型的规则和 `class_class` 作用域会
填充一张覆盖走线、SMD、通孔、过孔、区域和板边间距类的间距矩阵;布线器和
DRC 按项类别查询。平面参与连通(接触平面的焊盘或过孔视为已连接),
并可通过 `--router.plane_as_obstacle` 标记为其他网络的障碍。

## 输入格式

| 输入 | 用途 |
|------|------|
| `.dsn` | 主输入:Specctra 设计 |
| `.json` | 主输入:`KiCad` JSON 板(Freerouting 使用的模式) |
| `.rules` | 补充:Specctra 宽度/间距/网类/焊盘栈规则 |
| `.kicad_dru` | 补充:`KiCad` 间距/爬电规则 |
| `.kicad_pro` | 最小走线/连接宽度与铜到板边间距 |
| `.kicad_pcb` | setup 走线下限与铜皮间距下限 |

补充文件用 `+` 接在主输入之后,例如
`-de board.dsn+board.rules+board.kicad_dru+board.kicad_pro+board.kicad_pcb`。
当前不接受初始 `.ses` 会话作为输入。

## 布线算法

连接来自显式的 `fromto` 对;没有 `fromto` 时,对网络的焊盘做最小生成树。
每个网络的并查集会合并焊盘、已有走线、已有过孔和平面,从而跳过已经连通的
连接。对于带平面的网络,未接触平面的连通分量会被布线到平面;`(type ...)`
不是 `signal` 的层只用于过孔落点,不做水平走线。

`src/grid.rs` 为每个网类栅格化板边、禁布区、焊盘、已有走线、已有过孔和
板框。单元存 `0`(空闲)、`1 + net`(已知网络的铜)或硬障碍标记。板边间距
单元可以被焊盘覆盖,因此贴近板框的引脚仍然可达;真正的铜冲突则不能被覆盖。
障碍膨胀量为 `clearance + trace_width / 2`,并额外增加一个网格步长,以覆盖
两个单元中心之间的线段。

A* 搜索使用八个网格方向(45 度布线),对每个过孔定义覆盖的层对做换层,
使用八方向启发式与过孔代价。每次搜索统计出堆状态数,并在达到
`--router.autorouter.max_steps` 时停止(默认 10,000,000;`0` 表示不限)。
搜索缓冲区(`g`、父指针和 generation 标记)在连接之间复用。布线器是
确定性的:网络和引脚排序,堆的平局按状态序号打破。

连接失败时会退回“软搜索”:允许以高代价穿过其他网络。被穿过的网络会被
拆线,重建障碍图,并在后续轮次重试。`--router.autorouter.max_passes` 限制
单个协商轮内的轮数。布出的路径会在障碍图上做视线拉直,然后移除共线点。

一轮结束后仍有未布通连接时,布线器会沿每个失败连接两引脚之间的曼哈顿
走廊向网格单元累加整数历史代价,并用全新的障碍图开始下一轮。下一轮会把
失败连接排在前面,优先网类仍排在普通网类之前,其后按失败次数、两引脚
直接距离和序号排序。A* 步进代价包含进入单元的历史代价,因此后续布线会
尽量避开反复争用的走廊。布线器保留布通连接数最多的一轮;连续两轮没有
提升时会提前停止。`--router.autorouter.negotiation_rounds` 设置轮数上限
(默认 2;`1` 表示关闭)。`--router.autorouter.priority_net_classes` 给出
网类名列表(逗号分隔,大小写不敏感),这些网类在每一轮都先于其他网类布线。

布线后优化器在布线轮次结束后运行。带过孔、或路径比引脚间曼哈顿距离长
50% 以上的连接,会在完整障碍图上重新布线;当前路径带过孔时还会再尝试
一次无过孔布线。加权代价(曼哈顿路径长度加上每个过孔十个网格间距)决定
是否接受候选。某一轮总代价改进低于
`--router.optimizer.improvement_threshold` 百分比,或达到
`--router.optimizer.max_passes` 时停止。

当 `--router.max_threads` 大于 1 时,布线器把待布连接按不同网络分批,
在不可变的障碍快照上并行评估推测路径。结果按连接序号合并;与同批中已被
接受铜冲突的候选会被推迟。固定线程数和输入时输出是确定性的。

启用 `--router.fanout.enabled` 时,引脚数不少于 `--router.fanout.min_pins`
的元件上的 SMD 焊盘会得到一条短引线,连到首个空闲环形位置(距焊盘
2-16 个网格)的过孔。启用 `--router.teardrops.enabled` 时,接触同网焊盘的
布线端点会得到加宽短段(两倍线宽,长度最多两倍线宽);只有通过针对异网铜的
精确间距检查后才会添加。

网格间距是自适应的:默认取最小间距的四分之一,限制在 25-100 um。每层
超过四百万个单元的网格会自动变粗。

## 设计规则检查

`src/drc.rs` 对每一层上不同网络的焊盘、走线和过孔做精确形状距离检查。
扫描线用于缩小候选集合。它还会按配置的铜到板边间距检查铜与板框的距离。
结果是 JSON 文档,包含层、网络、项类型、位置和所需间距。

故意放在板框上或贴近板框的焊盘会被报告为板边间距违规,完整的 DRC 也会
这样报告。传入 `--router.copper_to_edge_clearance_um=0` 可以关闭板边检查。

## SES 输出

`src/ses.rs` 写出 placement、用到的过孔焊盘栈,以及每个网络的
`network_out` 条目,其中包含 `wire` 路径和 `via`。坐标和宽度使用板级
单位,并沿用输入文件的 resolution。

## CLI

CLI 对齐无头 Freerouting 中与批量布线相关的入口:

```text
rurouting -de design.dsn+board.kicad_pro -do design.ses [-drc report.json] [options]
```

完整选项见 [README](../README.zh.md#cli)。GUI 与 REST API 开关只接受
`false`;启用它们会报错。

## MCP 服务

`rurouting mcp` 通过 stdio 提供按行分隔的 JSON-RPC 2.0。
`rurouting mcp --http <地址>` 在 `POST /v1/mcp` 提供 HTTP JSON-RPC,
在 `GET /.well-known/agent.json` 提供 agent card,在 `GET /health` 提供
健康检查。支持的方法有 `initialize`、`ping`、`tools/list`、`tools/call`、
`resources/list` 与 `prompts/list`;通知会被接受但不产生响应。

服务暴露三个工具:

- `route`:读取 DSN 文件或内联 `design_text`,按可选覆盖参数布线,按需写出
  `output`/`drc_output`,返回布线统计、未布通连接、DRC 报告以及可选的 SES
  文本。
- `drc`:对已有设计运行间距检查并返回 JSON 报告。
- `inspect`:解析设计并返回层、网络、网类、平面与计数。

## 性能

实现使用整数几何、按网类预计算的障碍图、复用的 A* 缓冲区、扫描线 DRC,
以及模板的 release profile(thin LTO、单 codegen unit、panic 时中止、
剥离符号)。每个协商轮都会重建障碍图;未启用 fanout 时,初始阶段只规划
网格而不栅格化障碍,避免重复建图;首轮也会跳过历史代价查询。

在参考夹具 `Issue026-J2_reference.dsn`(2 层、24 网络、65 焊盘、33 个连接)
上,release 构建布通 33/33,DRC 0 违规;单线程在本容器中耗时约 300 ms
(约 725,000 个 A* 节点,942 x 511 网格、50 um 间距)。在这个小板上八线程
耗时接近;并行批次主要面向更大的板。这只是单次测量,不是基准测试套件;
`just check` 负责保持正确性门禁为绿。

在本地对 167 个 DSN 夹具做单线程对照(每个 15 s 超时):55 个基线退出码为 0
的夹具在退出状态、布通数和 DRC 数上完全一致。基线的 18 个存在未布通连接的
夹具中,两个协商轮让四个 `DAC2020_bm07` 变体(29/30 -> 30/30)、
`SMDBreakouts-smd-breakout-quad`(58/64 -> 64/64)与
`Issue035-ReadPlaceScope`(218/225 -> 225/225,DRC 仍报告同样的 28 个既有
违规)全部布通,并把
`Issue508-SMD-routing-issue-demo` 从 3/6 提升到 4/6。无法获益的板会承担
额外一轮的开销:同一容器内 `DAC2020_bm06` 从约 4.8 s 增至 9.1 s,
`Issue558-dev-board` 从 4.1 s 增至 9.4 s。

## 先前工作

批量流水线沿用 Freerouting。带单元历史代价和失败连接优先排序的协商拥塞轮
改编自 [ecto/vcad#357](https://github.com/ecto/vcad/pull/357) 中的
PathFinder 风格循环;确定性的搜索步数上限和停滞保护机制参考了 Freerouting
上游工作
([#1340](https://github.com/freerouting/freerouting/pull/1340)、
[#1352](https://github.com/freerouting/freerouting/pull/1352)、
[#1335](https://github.com/freerouting/freerouting/pull/1335))。Topor 与
pcb-rnd 等无网格拓扑布线器使用了不同的搜索结构,经过调研但未移植。

## 限制

- 没有几何推挤式 shove:冲突通过拆线重布与优化器重布/拉直解决。fanout 使用
  启发式环形搜索,不是完整的 BGA 逃逸逻辑;teardrop 是加宽直线段,不是渐缩
  多边形。
- 不支持初始 `.ses` 会话输入。`.kicad_dru` 会解析 `NetName`/`NetClass` 条件,
  其他条件项保守地应用规则;`.kicad_pcb` 读取 setup 下限与铜皮间距下限,但不
  建模热焊盘或反焊盘拓扑。`.json` 读取器期望 Freerouting 的 `KiCad` JSON
  模式,不是把 `.kicad_pcb` 改名为 `.json`。
- 已有走线被视为固定铜;布线器不会优化已有走线。
- 禁布区间距被简化为禁布形状加半个走线宽度。
- 协商拥塞是基于网格单元历史代价的粗粒度启发式,不是完整的 PathFinder
  按资源占用协商,因此高密度板仍可能留下未布通连接。单次搜索的
  `max_steps` 上限也可能让大规模搜索提前放弃。

## 验证

`just check` 运行严格 lint、文档对齐、依赖和测试门禁。仓库测试覆盖
S-expression 解析、几何、DSN 解析、网格、单层与双层布线、协商轮、优先网类
与步数上限、DRC、SES 输出、CLI、MCP 的 stdio/HTTP 处理、`KiCad` JSON 板、
补充 `.rules`/`.kicad_dru`/`.kicad_pro`/`.kicad_pcb` 文件、fanout 与
teardrop。参考夹具只用于本地验证,
不会提交。

## 许可与参考

[Freerouting](https://github.com/freerouting/freerouting)(GPLv3)是流水线、
板级与规则模型以及布线阶段的参考实现。本仓库是独立的 Rust 实现,未内置
Freerouting 源码或夹具。本地的 `reference/freerouting` 检出已被 git 忽略。
