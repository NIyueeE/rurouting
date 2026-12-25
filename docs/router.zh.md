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
两个单元中心之间的线段。路径形状按行扫描每个线段周围走廊中的单元,而不是
整个包围盒;存在多个网类和工作线程时,每类障碍图在线程池上并行构建。

A* 搜索使用八个网格方向(45 度布线),对每个过孔定义覆盖的可达层做换层,
使用八方向启发式与过孔代价。开放集是复用的单调 `radix heap`,键为打包的
64 位 `(f, g)`;一致的八方向启发式和非负边/历史代价保证键单调。每个状态的
generation 与 g 打包进一个 `u64`,另加父指针数组,这些缓冲区在连接之间复用。
过孔链接按过孔定义分组,使每个单元上的每个定义只检查一次可通行性;相同键的
堆元素按插入顺序弹出。每次搜索统计出堆状态数,并在达到
`--router.autorouter.max_steps` 时停止(默认 10,000,000;`0` 表示不限)。
布线器是确定性的:网络和引脚排序,并行批次按连接序号合并。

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
`--router.optimizer.max_passes` 时停止。优化器第一轮复用胜出布线圈的最终
障碍图,后续轮次需要清除旧铜障碍时才重新建图。

当 `--router.max_threads` 大于 1(或为默认值 `0`,使用全部可用核心)时,
大小为工作线程数的 `rayon` 线程池把待布连接按不同网络分批,在不可变的障碍
快照上并行评估推测路径。结果按连接序号合并;与同批中已被接受铜冲突的候选会
被推迟。工作线程的搜索缓冲区在批次和轮次之间复用,同一线程池也会并行构建
每个网类的障碍图。固定线程数和输入时输出是确定性的。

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
`rurouting mcp --http <地址>` 在 `POST /mcp`(别名 `POST /v1/mcp`)提供无状态、
仅 JSON 响应的 MCP 2025-06-18 Streamable HTTP 端点,另有 `GET /health` 与
`GET /.well-known/agent.json`。支持的方法为 `initialize`、`ping`、
`tools/list` 与 `tools/call`;通知被接受但不返回响应,客户端响应被忽略,
JSON-RPC 批量请求按 2025-06-18 规范拒绝。`initialize` 校验
`protocolVersion`、`capabilities` 与 `clientInfo`,返回 `2025-06-18`
(请求其他版本时也回退到该版本),并仅声明 `tools` 能力。HTTP 传输是无状态的:
不发放 `Mcp-Session-Id`,不提供 SSE 流;对 MCP 端点的 `GET`/`DELETE` 返回
`405 Method Not Allowed`。

POST 请求必须使用 `Content-Type: application/json`;若提供 `Accept`,它必须
允许 JSON。`MCP-Protocol-Version` 若提供则必须为 `2025-06-18`。HTTP 错误使用
标准状态码(解析错误/无效请求/不支持的协议版本为 `400`,Bearer 认证失败为
`401`,Origin 不允许为 `403`,方法不支持为 `405`,Accept 不兼容为 `406`,
缺少 Content-Length 为 `411`,请求体过大为 `413`,媒体类型不支持为 `415`,
请求头过大为 `431`,Transfer-Encoding 不支持为 `501`);JSON 载荷解析错误和
无效 JSON-RPC 请求带 JSON-RPC 错误响应体,而 HTTP 框架错误使用小型 JSON 错误
对象。被接受的通知和客户端响应返回无响应体的 `202 Accepted`。
请求限制为 64 KiB 请求头、32 MiB 请求体和 32 个并发连接,套接字超时 30 秒。
`Origin` 只允许本地回环主机(`localhost`、`127.0.0.1`、`[::1]`);CORS 只回显
通过校验的 Origin,不会发送 `*`。设置 `RURUTING_MCP_TOKEN` 后,MCP 端点请求
必须携带 `Authorization: Bearer <token>`(常量时间比较;预检 `OPTIONS` 不要求
认证);绑定非回环地址且未设置 token 时会输出警告。`/health` 与 agent card
仍是公开元数据。

三个工具声明 JSON Schema 2020-12 的 `inputSchema`/`outputSchema`、标题、描述
和行为注解。输入 schema 禁止未知属性,要求 `design`/`design_text` 恰好提供一个,
并编码类型与取值范围约束。成功的 `tools/call` 结果同时包含用于向后兼容的
格式化 JSON 文本块和符合输出 schema 的 `structuredContent` 对象;非法参数返回
协议错误 `-32602`,而设计解析、I/O 与布线失败返回 `isError: true` 的工具结果。

- `route`:读取 DSN/KiCad 文件或内联 `design_text`,按可选覆盖参数布线,按需写出
  `output`/`drc_output`,返回板级/布线统计、未布通连接、DRC 报告、已写路径以及
  可选的 SES 文本。
- `drc`:对已有设计运行间距检查,可按需把报告写到 `output`,并返回 JSON 报告。
- `inspect`:解析设计并返回层、网络、网类、平面与计数。

## 性能

实现使用整数几何、按网类预计算的障碍图、复用的 A* 缓冲区、扫描线 DRC,
以及模板的 release profile(thin LTO、单 codegen unit、panic 时中止、
剥离符号)。障碍图用按行线段走廊栅格化,在优化器和 fanout 阶段复用,并在
`rayon` 线程池上按网类并行构建。A* 使用复用的单调 `radix-heap` 队列、打包的
64 位键、打包搜索状态与分组过孔链接;首轮跳过历史代价查询。新增的运行时依赖
只有 `radix-heap` 与 `rayon`;JSON 解析仍使用 `serde_json`。`smallvec`/
`arrayvec`、`rustc-hash`/`foldhash`/`ahash`、索引优先队列 crate 以及
`mimalloc`/jemalloc 都做过评估但未引入:缓冲区和障碍图复用后,单次搜索的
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

## 先前工作

批量流水线沿用 Freerouting。带单元历史代价和失败连接优先排序的协商拥塞轮
改编自 [ecto/vcad#357](https://github.com/ecto/vcad/pull/357) 中的
PathFinder 风格循环;确定性的搜索步数上限和停滞保护机制参考了 Freerouting
上游工作
([#1340](https://github.com/freerouting/freerouting/pull/1340)、
[#1352](https://github.com/freerouting/freerouting/pull/1352)、
[#1335](https://github.com/freerouting/freerouting/pull/1335))。Topor 与
pcb-rnd 等无网格拓扑布线器使用了不同的搜索结构,经过调研但未移植。

MCP 层遵循 MCP 2025-06-18 的
[生命周期](https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle)、
[传输](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports)
与 [工具](https://modelcontextprotocol.io/specification/2025-06-18/server/tools)
规范,并参考官方 Rust SDK(`rmcp`)的 schema/结构化结果约定及 MCP 安全建议:
JSON Schema 2020-12 工具契约、带文本回退的结构化结果、本地回环 Origin 校验
和可选 Bearer 认证。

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
- MCP HTTP 是无状态且仅返回 JSON:没有 SSE 流、会话/断点续传、服务端发起请求、
  OAuth/OIDC 或内置 TLS。远程暴露应使用 TLS 反向代理并设置
  `RURUTING_MCP_TOKEN`;协议仅支持 2025-06-18(请求其他版本时会协商到该版本)。

## 验证

`just check` 运行严格 lint、文档对齐、依赖和测试门禁。仓库测试覆盖
S-expression 解析、几何、DSN 解析、网格、单层与双层布线、协商轮、优先网类
与步数上限、DRC、SES 输出、CLI、MCP JSON-RPC 校验、工具 schema 与结构化结果、
stdio 与 HTTP 行为、`KiCad` JSON 板、补充
`.rules`/`.kicad_dru`/`.kicad_pro`/`.kicad_pcb` 文件、fanout 与 teardrop。参考夹具只用于本地验证,
不会提交。

## 许可与参考

[Freerouting](https://github.com/freerouting/freerouting)(GPLv3)是流水线、
板级与规则模型以及布线阶段的参考实现。本仓库是独立的 Rust 实现,未内置
Freerouting 源码或夹具。本地的 `reference/freerouting` 检出已被 git 忽略。
