# 使用指南

> [English](usage.md) | 简体中文

本页说明安装、输入格式、命令行和 MCP 服务。内部布线设计见
[布线器架构](router.zh.md);测量结果见[基准与性能](benchmarks.zh.md)。

## 安装

预编译归档发布在 [Releases](https://github.com/NIyueeE/rurouting/releases)
页面,覆盖 Linux x86_64/arm64(静态 musl)、macOS x86_64/arm64 与 Windows
x86_64。

使用稳定版 Rust 工具链从源码构建:

```bash
cargo build --release
```

二进制位于 `target/release/rurouting`。默认构建启用 `gpu` Cargo feature,
并尝试 GPU 障碍图栅格化;没有受支持的适配器或驱动时自动回退 CPU。要构建
不带 GPU 依赖的版本:

```bash
cargo build --release --no-default-features
```

布线器是单个无头二进制,不需要 JVM、Python 运行时或 GUI 进程。

## 快速开始

```bash
rurouting -de tests/fixtures/two_pin.dsn \
  -do /tmp/two_pin.ses -drc /tmp/two_pin.drc.json
```

`-de` 读取设计,`-do` 写出 Specctra SES,`-drc` 写出 JSON 间距报告。

## 输入格式

| 输入 | 用途 |
|------|------|
| `.dsn` | 主输入:Specctra 设计 |
| `.json` | 主输入:`KiCad` JSON 板(Freerouting 使用的模式) |
| `.rules` | 补充:Specctra 宽度、间距、网类与焊盘栈规则 |
| `.kicad_dru` | 补充:`KiCad` 间距与爬电规则 |
| `.kicad_pro` | 最小走线/连接宽度与铜到板边间距,包括显式零值 |
| `.kicad_pcb` | setup 走线下限、铜皮间距下限与铜层 `gr_text` keepout |

补充文件用 `+` 接在主输入之后:

```text
-de board.dsn+board.rules+board.kicad_dru+board.kicad_pro+board.kicad_pcb
```

当前不接受初始 `.ses` 会话作为输入。`.json` 读取器期望 Freerouting 的
`KiCad` JSON 模式,不是把 `.kicad_pcb` 改名为 `.json`。

### Specctra DSN

| 作用域 | 支持内容 |
|--------|----------|
| `structure` | 层、板框形状(重复表示会归一化)、过孔名、width/clearance 规则、含 `wire_keepout` 的禁布区、平面 |
| `placement` | 元件、放置、旋转、正反面、`lock_type position`、`place_control` 翻转风格 |
| `library` | 封装、引脚(含 pin 局部旋转)与 image keepout;焊盘栈(circle、rect、polygon、path 形状) |
| `network` | 带 pins/fromto 的网络、带 width/clearance 规则与 `(circuit (use_via ...))` 选择的网类 |
| `wiring` | 已有走线和过孔,在 SES 输出中保留 `(type protect)` |

`(clearance 50 (type smd_smd))` 这类带类型的规则和 `class_class` 作用域会
填充覆盖走线、SMD、通孔、过孔、区域和板边间距类的间距矩阵。布线器和 DRC
按项类别查询该矩阵。平面参与连通,`--router.plane_as_obstacle` 可把它们当作
其他网络的障碍。

### KiCad 与 EasyEDA 兼容性

KiCad 导出的 DSN 常把 pin 局部的 `(rotate ...)` 作用域放在引脚名之前,并用
引号包裹含空格的元件名,从而产生 `"From Stimlator"-1` 这样的引脚引用;两种
形式都能解析。安装孔与连接器屏蔽区的 image keepout 会按 placement 实例化。

补充 `.kicad_pcb` 会把规范的 `F.Cu`、`B.Cu` 和 `InN.Cu` 层映射到 DSN 层
别名,并把顶层铜层 `gr_text` 转换为保守的矩形 keepout。`.kicad_pro` 中的
`min_copper_edge_clearance: 0` 会覆盖默认的 250 um 板边规则。

EasyEDA Pro 导出可能为同一板框同时写入两个 `boundary`;相同闭环会先归一化,
再做内外判定。`wire_keepout` 与 `keepout` 一样进入障碍模型;已有铜上的
`(type protect)` 会保留到 SES 输出;新过孔使用网类选定的 `use_via` 焊盘栈。

### 补充文件

Specctra `.rules` 更新宽度、带类型的间距、网类和过孔焊盘栈。`.kicad_pro`
提供最小宽度与铜到板边间距覆盖。`.kicad_pcb` 读取 setup 下限、铜皮间距下限与
顶层铜文字。补充 `.kicad_dru` 翻译 `NetName` 与 `NetClass` 间距规则;其他
条件项按保守方式处理。

## 命令行

```text
rurouting -de <design.dsn> -do <output.ses> [-drc <report.json>] [options]
```

- `-de <file>[+<extra>...]`:主输入 Specctra `.dsn` 或 `KiCad` `.json` 板,
  可再加可选 `.rules`、`.kicad_dru`、`.kicad_pro` 与 `.kicad_pcb` 文件。
- `-do <file>`:写出 Specctra SES。
- `-drc <file>`:写出 JSON 间距报告。同时给出 `-do` 时报告包含新布的铜;
  否则检查输入板。
- `-mp`、`--router.autorouter.max_passes <n>`:每个协商轮内的布线轮数
  (默认 10)。
- `--router.autorouter.negotiation_rounds <n>`:协商拥塞轮数;1 表示关闭
  (默认 4)。
- `--router.autorouter.max_steps <n>`:每次 A* 搜索的确定性步数上限
  (默认 10000000;0 表示不限)。
- `--router.autorouter.priority_net_classes <a,b>`:优先布线的网类名,
  用逗号分隔。
- `--router.optimizer.enabled <true|false>`:布线后优化器(路径拉直、减少
  过孔、缩短路径)。
- `--router.optimizer.max_passes <n>`:优化轮数(默认 2)。
- `--router.optimizer.improvement_threshold <pct>`:某一轮加权代价改进低于
  该百分比时停止(默认 2.5)。
- `-mt`、`--router.max_threads <n>`:推测式布线工作线程数;0 使用全部可用
  核心。
- `-inc`、`--router.autorouter.ignore_net_classes <a,b>`:跳过这些网类的
  网络。
- `--router.grid_pitch_um <um>`:覆盖自适应网格间距,同时禁用自动细网格
  重试。
- `--router.copper_to_edge_clearance_um <um>`:板边间距(默认 250 um)。
- `--router.plane_as_obstacle <true|false>`:把平面作为其他网络的障碍
  (默认 false)。
- `--router.fanout.enabled <true|false>`:为引脚数不少于
  `--router.fanout.min_pins` 的元件预放过孔(默认 false,12)。
- `--router.teardrops.enabled <true|false>`:在焊盘与走线交界添加加宽的
  teardrop 短线段(默认 false)。
- `--router.octilinear_style.enabled <true|false>`:在存在清晰连接时把最终
  走线重写为经间距检查的正交/45 度线段(默认 false;可能略增线长或弯折)。
- `--router.gpu.enabled <true|false>`:在带 `gpu` feature 的构建中尝试 GPU
  障碍图栅格化(默认构建默认 true;不可用时回退 CPU)。
- `--gui.enabled=false`、`--api_server.enabled=false` 与
  `--mcp_server.enabled=false` 为兼容性接受。GUI 与 REST API 未实现。
- `rurouting hello`:镜像 recipe 使用的冒烟测试命令。

自适应细网格细化成功时会打印
`refinement: N finer-grid retry(s) improved the route`。显式
`--router.grid_pitch_um` 会禁用自动重试。启用 octilinear 清理且结果有改写
时会打印 `style: N trace(s) rewritten with octilinear segments`。

## MCP 服务

`rurouting mcp` 通过 stdio 提供按行分隔的 JSON-RPC 2.0。
`rurouting mcp --http <地址>` 在 `POST /mcp`(别名 `POST /v1/mcp`)提供无状态、
仅 JSON 的 MCP 2025-06-18 Streamable HTTP 端点,另有 `GET /health` 与
`GET /.well-known/agent.json`。

支持的方法为 `initialize`、`ping`、`tools/list` 与 `tools/call`。通知被接受
但不返回响应,客户端响应被忽略,JSON-RPC 批量请求按 2025-06-18 规范拒绝。
`initialize` 校验 `protocolVersion`、`capabilities` 与 `clientInfo`,返回
`2025-06-18`(请求其他版本时也回退到该版本),并只声明 `tools` 能力。

HTTP 传输是无状态的:不发放 `Mcp-Session-Id`,不提供 SSE 流,对 MCP 端点的
`GET`/`DELETE` 返回 `405 Method Not Allowed`。POST 请求必须使用
`Content-Type: application/json`;若提供 `Accept`,它必须允许 JSON。提供的
`MCP-Protocol-Version` 会按 `2025-06-18` 校验。错误使用标准 HTTP 状态码,
解析错误和无效请求带 JSON-RPC 错误响应体。被接受的通知与客户端响应返回无
响应体的 `202 Accepted`。

请求限制为 64 KiB 请求头、32 MiB 请求体和 32 个并发连接,套接字超时 30 秒。
`Origin` 只允许本地回环主机。CORS 只回显通过校验的 Origin,不发送 `*`。
设置 `RURUTING_MCP_TOKEN` 后,MCP 端点请求必须携带
`Authorization: Bearer <token>`;预检 `OPTIONS` 仍不要求认证,绑定非回环地址
且未设置 token 时会输出警告。`/health` 与 agent card 仍是公开元数据。

三个工具声明 JSON Schema 2020-12 的 `inputSchema`/`outputSchema`、标题、描述
与行为注解。输入 schema 禁止未知属性,要求 `design`/`design_text` 恰好提供
一个,并编码类型与取值范围约束。成功的 `tools/call` 结果同时包含格式化 JSON
文本块和符合输出 schema 的 `structuredContent` 对象。非法参数返回协议错误
`-32602`;设计解析、I/O 与布线失败返回 `isError: true` 的工具结果。

- `route`:读取 DSN/KiCad 文件或内联 `design_text`,按可选覆盖参数布线,按需
  写出 `output`/`drc_output`,返回板级/布线统计(含 `gpu_maps`、
  `grid_refinements` 与 `style_traces`)、未布通连接、DRC 报告、已写路径以及
  可选的 SES 文本。
- `drc`:对已有设计运行间距检查,可按需把报告写到 `output`,并返回 JSON 报告。
- `inspect`:解析设计并返回层、网络、网类、平面与计数。

MCP 层遵循 MCP 2025-06-18 的
[生命周期](https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle)、
[传输](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports)
与 [工具](https://modelcontextprotocol.io/specification/2025-06-18/server/tools)
规范,并参考官方 Rust SDK(`rmcp`)的 schema/结构化结果约定及 MCP 安全建议。

## 当前范围

布线器读取上表中的输入格式,构建带间距的网格,并用确定性 A*、协商拆线、
两层细网格细化、可选优化器和可选 octilinear 清理进行布线。它写出 SES 与
DRC JSON,并通过 CLI 与 MCP 服务暴露同一引擎。默认构建启用 GPU 栅格化且只
覆盖障碍图;CPU 是回退路径。

尚未实现:native GUI、REST API、几何推挤式 shove、初始 `.ses` 输入、完整的
`KiCad` 热焊盘/反焊盘/铜皮拓扑,以及完整的 BGA 逃逸布线。算法层面的详细限制
见[布线器限制](router.zh.md#限制)。
