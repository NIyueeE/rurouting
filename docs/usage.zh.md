# 使用指南

> [English](usage.md) | 简体中文

本页说明安装、输入格式、命令行和 MCP 服务。DSN 布线代理工作流、
`rurouting-agent/1` 契约、带 `layout_score` 的 BoardProfile、布局反馈、review
决策与托管路由作业/产物见[代理布线指南](agent.zh.md)。内部布线设计见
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
并使用 `auto` GPU 障碍图策略:早期建图与不在 auto 尺寸窗口内的映射留在 CPU,
后续重建只有在符合条件时才尝试 GPU;没有受支持的适配器或驱动时自动回退
CPU。要构建不带 GPU 依赖的版本:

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

只读查看 BoardProfile 与 `layout_score` 的简短摘要(不布线、不写文件):

```bash
rurouting profile -de tests/fixtures/two_pin.dsn
```

## 输入格式

| 输入 | 用途 |
|------|------|
| `.dsn` | 主输入:Specctra 设计 |
| `.json` | 主输入:`KiCad` JSON 板(Freerouting 使用的模式) |
| `.rules` | 补充:Specctra 宽度、间距、网类与焊盘栈规则 |
| `.kicad_dru` | 补充:`KiCad` 间距与爬电规则 |
| `.kicad_pro` | 最小走线/连接宽度、铜到板边间距(包括显式零值)与网类 `via_drill` |
| `.kicad_pcb` | setup 走线下限、铜皮间距下限、铜层 `gr_text` keepout 与逐封装/焊盘局部间距 |
| `routing-intent.json` | 补充:`easyeda-routing-intent/1` 侧车文件,声明 pour-deferred 网络与固定物理障碍 |
| 差分对元数据 | 显式 `rurouting-diff-pairs/1` JSON,通过 `--diff_pairs`/`--diff_pairs_file`、MCP `diff_pairs`/`diff_pairs_file` 或作业文件字段提供;配对关系绝不从网络名推断 |
| `.ses` | 仅用于校验的 Specctra 会话,供 `--ses` / MCP `drc` 的 `ses`/`ses_text` 使用;不是布线输入 |

补充文件用 `+` 接在主输入之后:

```text
-de board.dsn+board.rules+board.kicad_dru+board.kicad_pro+board.kicad_pcb
```

`routing-intent.json`(或 `*.routing-intent.json`)按文件名识别为意图侧车文件,
不是主输入板;可用 `+` 附加,或放在主设计同目录,相邻的
`routing-intent.json` 会被自动发现。

`.ses` 会话不能作为主设计或布线输入;它只能传给 `--ses`(或 MCP `drc` 的
`ses`/`ses_text`)用于独立校验。`.json` 读取器期望 Freerouting 的 `KiCad` JSON
模式,不是把 `.kicad_pcb` 改名为 `.json`。

### 差分对元数据

差分对绝不从网络名推断。配对组来自显式的 `rurouting-diff-pairs/1` JSON 文档,
通过 `--diff_pairs <json|file>`(以 `{` 开头的内联 JSON 或文件路径)、
`--diff_pairs_file <file>`、MCP `diff_pairs`(对象或 JSON 文本)/`diff_pairs_file`
(路径),或 `rurouting-job/1` 文件中的同名字段提供。所有距离单位均为微米:

```json
{
  "schema": "rurouting-diff-pairs/1",
  "pairs": [
    {"name": "TX", "a": "TXP", "b": "TXN", "gap": 200, "width": 150, "target_skew": 50}
  ]
}
```

`a` 是先布线的先导网络,`b` 是跟随网络;`name`、`gap`、`width` 与
`target_skew` 均可选(`name` 默认为 `a/b`,`gap` 默认为两网之间的网类间距,
`width` 默认为各网类线宽,`target_skew` 默认为 0,即尽可能贴近)。每个网络最多
属于一个配对组,`a` 必须不同于 `b`,且每个组只能引用设计中存在的网络。

布线前会对照板子校验声明值:`width` 可以把差分对走线变窄到网类线宽以下,但不得
超过任一网类线宽,也不得低于板级默认线宽(障碍图按网类线宽构造,只有更窄的走线
才保持保守);`gap` 不得超过两网之间的网类间距,因为普通精确间距图才是硬合法性
门槛,更大的声明间距会被静默违反。需要更宽的差分对间距时应提高网类间距。

存在元数据时,`--router.diff_pair_routing <auto|on|off>`(默认 `auto`)启用
差分对线宽、先导优先排序、由先导已布铜导出的跟随网络软距离带耦合引导,以及布线后
精确间距/耦合报告;`--router.diff_pair_meander <auto|on|off>`(默认 `auto`)启用
较短网络的等长后处理。`on` 要求提供元数据;`off` 即使有元数据也禁用该阶段。
没有元数据时行为不变,`routing.diff_pairs` 为 null。未实现双网耦合协商:
每个差分对网络仍由普通单网 A* 布线,因此声明的间距与线宽会被强制执行并测量,
跟随网络受软引导贴着先导网络走,较短网络由最终蛇形后处理等长,但两个网络不是作为
一个同步的几何整体布线。较长、不对称或多引脚差分对因此可能耦合比例偏低;逐对报告
会如实给出实际长度、等长前后 skew、目标、精确最小间距、耦合比例与蛇形状态。

### Specctra DSN

| 作用域 | 支持内容 |
|--------|----------|
| `structure` | 层、板框形状(重复表示会归一化)、过孔名、width/clearance 规则、具名禁布区(含 `wire_keepout`)、平面;无实际作用的 `grid` 作用域会被静默跳过;平面 `window` 挖空作用域会跳过并给出 `plane_window_skipped` 警告,因为平面被建模为实心多边形 |
| `placement` | 元件、放置、旋转、正反面、`lock_type position`、`place_control` 翻转风格 |
| `library` | 封装、引脚(含 pin 局部旋转)与 image keepout;焊盘栈(circle、rect、polygon、path 形状) |
| `network` | 带 pins/fromto 的网络、带 width/clearance 规则与 `(circuit (use_via ...))` 选择的网类 |
| `wiring` | 已有走线和过孔,在 SES 输出中保留 `(type protect)` |

`(clearance 50 (type smd_smd))` 这类带类型的规则和 `class_class` 作用域会
填充覆盖走线、SMD、通孔、过孔、区域和板边间距类的间距矩阵。`structure`
作用域中的带类型规则是 PCB 级默认值;网类内部声明的带类型规则是该网类局部的:
对焊盘对,它作用于同一网类中匹配的焊盘类型两两组合(例如同网类的 SMD-SMD
焊盘),并优先于该网类的无类型 clearance。不同网类的焊盘保持 class-to-class 间距(没有
`class_class` 规则时取两个网类 clearance 的较大值)。布线器和 DRC 按项类别
查询该矩阵。正间距是最小值:间隙恰好等于要求值合法,零间距下接触异网铜仍属
违规。平面参与连通,`--router.plane_as_obstacle` 可把它们当作其他网络的障碍。

如果 DSN 省略了 `(resolution <unit> <value>)` 的值,解析器会报告
`default_resolution_used` 警告,并按所声明单位使用默认的 100 units,而不是
静默选择比例。

### KiCad 与 EasyEDA 兼容性

KiCad 导出的 DSN 常把 pin 局部的 `(rotate ...)` 作用域放在引脚名之前,并用
引号包裹含空格的元件名,从而产生 `"From Stimlator"-1` 这样的引脚引用;两种
形式都能解析。安装孔与连接器屏蔽区的 image keepout 会按 placement 实例化。

补充 `.kicad_pcb` 会把规范的 `F.Cu`、`B.Cu` 和 `InN.Cu` 层映射到 DSN 层
别名,并把顶层铜层 `gr_text` 转换为保守的矩形 keepout;多行文字按最长行
计算宽度,而不是把换行符也计入字符总数。封装与焊盘的 `(clearance ...)`
覆盖会按元件引脚导入,并在障碍图与 DRC 中作为保守间距下限使用。
`.kicad_pro` 中的
`min_copper_edge_clearance: 0` 会覆盖默认的 250 um 板边规则。

EasyEDA Pro 导出可能为同一板框同时写入两个 `boundary`;相同闭环会先归一化,
再做内外判定。`wire_keepout` 与 `keepout` 一样进入障碍模型;已有铜上的
`(type protect)` 会保留到 SES 输出;新过孔使用网类选定的 `use_via` 焊盘栈。

原始 EasyEDA Pro DSN 导出还可能把固定的封装铜(电源环、QFN 逃逸铜等)写成
不带 net 的带宽 `keepout` 路径,有时也会写成具名的无 net `wire` 或 `via`
条目。这类铜会阻挡所有网络(包括它所属的网络),而路由器无法仅凭 DSN 推断
缺失的 net 归属。此时无需改写 DSN,可提供可选的固定铜网表:

- CLI:`--fixed_copper_nets '{"kodb323fcdf258a34fe127_p1":"1.2V", ...}'` 或
  `--fixed_copper_map <file>`(内容为同一 JSON 对象,也可包一层
  `{"fixed_copper_nets": {...}}`)。
- MCP `inspect`、`drc`、`route`:`fixed_copper_nets` 对象或
  `fixed_copper_map` 路径;`rurouting-job/1` 文件两者都接受,相对的
  `fixed_copper_map` 从作业文件所在目录解析。

键匹配结构名:`(keepout <name> ...)`/`(wire_keepout <name> ...)` 条目,
以及存在名称的无 net 布线条目(`wire`/`via` 作用域内的 `(name <key>)`,
或 `wire` 前的首标识符)。每个匹配的带宽 keepout 路径都会从禁布处理中移除,
逐层转换为带 net 的受保护铜(`(wire ... (net <net>) (type protect))` 语义);
匹配的具名无 net 走线与过孔会被赋予映射的 net 并标记为 protect。未映射的
keepout 仍保持禁布。未知键、目标 net 不存在、非带宽 keepout、与已有布线
冲突以及一个键匹配多个条目都会显式报告(`fixed_copper_map_unknown_key`、
`fixed_copper_map_net_unknown`、`fixed_copper_map_unconverted`、
`fixed_copper_map_multiple_matches`);按 net 的转换计数通过
`fixed_copper_map_applied` 与 `inspect`/`drc`/`route` 结果中的结构化
`fixed_copper` 对象报告,包含 `converted_keepout_paths`、`converted_wires`、
`converted_vias`、`converted_by_net` 与 `remaining_width_keepout_paths`。
仍有未映射的带宽 keepout 时,`inspect` 与 `route` 仍会报告
`fixed_copper_exported_as_keepout` 警告,让这一限制可见,避免静默改变连通性。

### 补充文件

Specctra `.rules` 更新宽度、带类型的间距、网类和过孔焊盘栈。`.kicad_pro`
提供最小宽度、铜到板边间距覆盖以及用于过孔 DFM 检查的网类 `via_drill`。
`.kicad_pcb` 读取 setup 下限、铜皮间距下限、顶层铜文字与逐封装/焊盘局部
间距。补充 `.kicad_dru` 翻译 `NetName` 与 `NetClass` 间距规则;其他条件项
按保守方式处理。

### 布线意图

`routing-intent.json`(模式 `easyeda-routing-intent/1`)声明有意不布线、但仍作为
物理铜存在的网络。主 `.dsn`/`.json` 同目录的 `routing-intent.json` 会自动加载;
也可以在 `design` 中用 `+` 附加。MCP 工具还接受同名内联对象
`routing_intent`;同时提供内联与文件/相邻意图会被拒绝。格式如下:

```json
{
  "schema": "easyeda-routing-intent/1",
  "pourNets": [
    {
      "net": "GND",
      "routerAction": "do-not-route",
      "connection": "top-and-bottom-copper-pour-with-stitching-vias",
      "unroutedStatus": "deferred-intentional-pour"
    }
  ],
  "fixedObstacleNets": [
    {
      "net": "__ROUTING_NO_NET_OBSTACLES__",
      "routerAction": "do-not-route",
      "connection": "none",
      "drc": "physical-copper-remains-visible"
    }
  ]
}
```

- `pourNets` 是 pour-deferred 网络:不创建路由连接,不出现在
  `routing.unrouted` 或失败结果中,也不是自动布线目标;其焊盘仍留在障碍图并参与
  真实 DRC。
- `fixedObstacleNets` 是无连接目标的固定物理障碍:不创建连接、不报告为失败,
  但其几何 DRC 仍会报告。网络名 `__ROUTING_NO_NET_OBSTACLES__` 无论是否出现在
  文件中,都按名称自动视为这种障碍。
- `routerAction` 必须是 `do-not-route`;`connection`、`unroutedStatus` 与 `drc`
  作为元数据回显。声明不存在的网络会产生 `routing_intent_net_unknown`;重复角色
  会被拒绝。
- `ignore_net_classes` 与布线意图相互独立:被忽略网类仍会把其网络移出路由目标,
  涉及它的固定输入发现会移入 `ignored_class_violations`。但 `pourNets` 或
  `fixedObstacleNets`(以及 `__ROUTING_NO_NET_OBSTACLES__`)中的网络即使所属网类
  同时被忽略,其固定输入发现仍留在真实阻塞的 `violations` 中;新铜对被忽略铜的
  发现仍会阻塞。
- `inspect`、`layout_profile` 与 `review` 在 `layout.connectivity` 中报告角色
  (`pour_deferred_nets`、`fixed_obstacle_nets`、`do_not_route_nets`、
  `routing_intent`);`route` 与 `drc` 在
  `requested_options.routing_intent` / `effective_options.routing_intent` 中回显
  意图。`routing_intent_loaded` 与 `routing_intent_builtin_no_connect` 诊断记录
  来源与自动哨兵规则。
- 过孔 DFM 不变:`via_drills_um`、`default_via_drill_um` 与
  `via_dfm_fixed_copper` 仍生效,包括 `warn`/`error`/`ignore` 下的固定输入过孔
  发现。

## 命令行

```text
rurouting -de <design.dsn> -do <output.ses> [-drc <report.json>] [options]
rurouting -de <design.dsn> --ses <route.ses> [--ses_report <report.json>] [options]
rurouting profile -de <design.dsn> [options]
```

- `-de <file>[+<extra>...]`:主输入 Specctra `.dsn` 或 `KiCad` `.json` 板,
  可再加可选 `.rules`、`.kicad_dru`、`.kicad_pro` 与 `.kicad_pcb` 文件。
- `rurouting profile -de <design> [options]`:把 BoardProfile 与 `layout_score`
  的简短摘要(硬门槛、风险维度、连接、引脚逃逸、飞线与完成评分)打印到
  stdout;设置 `pad_escape_width_um` 时还会打印 `pad escape` 预览行。它接受与
  `route` 相同的输入、补充文件与路由策略选项,但绝不布线,
  也不写路由、DRC 或布局输出;评分使用默认 900000 ms 预算。
- `-do <file>`:写出 Specctra SES。
- `-drc <file>`:写出 JSON 间距报告。同时给出 `-do` 时报告包含新布的铜;
  否则检查输入板。报告回显 `effective_options.verify_ses` 与
  `verify_ses_ran`;校验运行过时还嵌入 `ses_verification`,`--ses` 模式下写出
  重新加载的 SES DRC 报告并带 `ses_verification`。
- `--verify_ses <auto|true|false>`:SES 校验策略(默认 `auto`;也接受
  `always`/`never` 以及布尔别名 `true`/`false`、`1`/`0`、`on`/`off`、
  `yes`/`no`)。`auto` 对所有布线路由运行校验:给出 `-drc` 或
  `--ses_report` 时报告并以校验结果与干净 DRC 作为门禁;仅 `-do` 时静默校验
  且只在未通过校验时失败,因此初始铜或 DFM 发现不会改变纯路由输出或退出状态。
  `true`/`always` 强制布线并始终报告、以干净 DRC 为门禁;`false`/`never`
  关闭校验。见[独立的 SES 校验](#独立的-ses-校验)。
- `--ses <file>`:不布线,直接用 `-de` 校验已有 SES(仅校验;拒绝 `-do`、
  布局与检查点输出,以及显式 `--verify_ses true`/`always` 或
  `false`/`never`;默认 `auto` 可接受)。
- `--ses_report <file>`:写出 `rurouting-ses-verification/1` JSON 报告。配合
  `--ses` 时报告该独立校验;否则按所选策略路由并校验,且要求校验已启用
  (`--verify_ses false`/`never` 会报错)。
- `-mp`、`--router.autorouter.max_passes <n>`:每个协商轮内的布线轮数
  (默认 10;0 表示不限)。
- `--router.autorouter.max_ripups <n>`:每轮允许的拆线事件数(默认 200;
  0 表示不限)。
- `--router.autorouter.pass_no_progress_limit <n>`:连续这么多 pass 没有
  新布通连接时结束该轮(默认 1;0 表示关闭)。
- `--router.autorouter.pass_no_ripup_limit <n>`:连续这么多 pass 既没有
  拆线也没有延迟的并行冲突时结束该轮(默认 1;0 表示关闭)。
- `--router.autorouter.pass_no_improvement_limit <n>`:连续这么多 pass 没有
  超过该轮最佳布通数时结束该轮(默认 0,关闭)。
- `--router.autorouter.cycle_detection <true|false>`:当走线、待布集合与剩余
  拆线预算重复时结束该轮(默认 true)。
- `--router.autorouter.oscillation_detection <true|false>`:当未提升轮重复或
  交替同一/两个失败连接集合时提前结束协商(默认 true);模式与清零规则见
  [router](router.zh.md)。
- `--router.autorouter.oscillation_round_limit <n>`:未提升的重复或交替失败
  集合达到该匹配次数时触发振荡停止(默认 2;0 表示关闭该提前停止)。
- `--router.autorouter.keep_best_pass <true|false>`:返回并优化每轮最佳
  pass,而不是最后一个 pass(默认 false)。
- `--router.autorouter.negotiation_rounds <n>`:协商拥塞轮数;1 表示关闭
  (默认 4)。
- `--router.autorouter.stagnation_round_limit <n>`:连续这么多轮协商没有
  提升最佳布通数时提前停止;0 表示关闭该提前停止(默认 2)。
- `--router.autorouter.window_repair_alternates <true|false>`:需显式开启;基线窗口修复
  (以及运行时的密集总线修复)之后仍有未布通连接时,在固定且公平分配的试验
  预算内尝试确定性的备用窗口配置与排序(默认 false)。
- `--router.autorouter.max_steps <n>`:每次 A* 搜索的确定性步数上限
  (默认 10000000;0 表示不限)。
- `--router.autorouter.via_cost <n>`:过孔步进代价;正交步进为 10,对角步进
  为 14(默认 80)。
- `--router.autorouter.foreign_net_penalty <n>`:软搜索穿过异网时的额外步进
  代价(默认 200)。
- `--router.autorouter.history_step <n>`:沿失败连接走廊累加的历史代价
  (默认 10)。
- `--router.autorouter.history_band_pitches <n>`:历史走廊半宽,以网格间距
  为单位(默认 8)。
- `--router.autorouter.present_congestion <true|false>`:启用可选的软搜索/
  拆线重布当前拥塞代价,可选在协商轮中累加过度占用历史反馈;硬搜索仍保持
  合法优先,且该特性在密集总线板上自动关闭(默认 false)。模型与限制见
  [布线器](router.zh.md)。
- `--router.autorouter.present_congestion_weight <n>`:软搜索中每个异网占用
  单元的当前拥塞负载步进代价;每单元负载上限为 16(默认 8)。
- `--router.autorouter.present_congestion_history_step <n>`:每轮在失败
  走廊中当前拥塞的异网单元上额外累加一次的历史代价;0 表示关闭该反馈
  (默认 0)。
- `--router.autorouter.reachability_budget_cells <n>`:反向可达性剪枝预算,
  以单元为单位;0 表示关闭剪枝(默认 100000)。
- `--router.autorouter.priority_net_classes <a,b>`:优先布线的网类名,
  用逗号分隔。
- `--router.optimizer.enabled <true|false>`:布线后优化器(路径拉直、减少
  过孔、缩短路径)。
- `--router.optimizer.max_passes <n>`:优化轮数(默认 2)。
- `--router.optimizer.improvement_threshold <pct>`:某一轮加权代价改进低于
  该百分比时停止(默认 2.5)。
- `--router.optimizer.via_penalty_pitches <n>`:优化器加权代价中的过孔惩罚,
  以网格间距为单位(默认 10)。
- `--router.optimizer.detour_threshold_percent <pct>`:当前路径比引脚间曼哈顿
  直接距离长出该百分比时,优化器才考虑该连接(默认 50)。
- `--router.optimizer.no_via_retry <true|false>`:当前路径带过孔时,额外尝试
  一次无过孔重布(默认 true)。
- `-mt`、`--router.max_threads <n>`:推测式布线工作线程数;0 使用全部可用
  核心。
- `-inc`、`--router.autorouter.ignore_net_classes <a,b>`:跳过这些网类的
  网络。涉及被忽略网类的固定输入 DRC 发现会报告到
  `ignored_class_violations`,不再阻塞路由硬门槛;新铜对被忽略铜的发现仍会
  阻塞。被布线意图声明为物理网络的网络即使网类列在这里,其固定输入发现仍留在
  真实 `violations` 中。
- `--router.grid_pitch_um <um>`:覆盖自适应网格间距,同时禁用自动细网格
  重试;多线程尝试后仍有未布通连接时仍会进行同网格顺序重试。
- `--router.max_grid_cells_per_layer <n>`:每层网格单元上限,超过后自动变粗
  (默认 4000000)。
- `--router.autorouter.max_grid_refinements <n>`:自适应间距以下最多自动
  尝试的细网格层数;0 表示关闭(默认 2)。
- `--router.autorouter.pad_escape_width_um <um>`:自动焊盘逃逸降宽重试使用的
  绝对宽度。不设置时保持网类宽度 90% 的降宽;设置后可以低于最窄网类宽度与
  板默认线宽。画像会用它生成 `pin_escape.pad_escape` 预检。
- `--router.adaptive_grid_pitch_divisor <n>`:最小间距除以该值得到自适应
  间距(默认 4)。
- `--router.adaptive_grid_pitch_min_um <um>`:自适应间距下界(默认 25)。
- `--router.adaptive_grid_pitch_max_um <um>`:自适应间距上界,也是没有正
  间距时的回退值(默认 100)。
- `--router.autorouter.grid_refinement_factor <n>`:细化层之间的间距倍率
  (默认 2)。
- `--router.autorouter.sequential_retry_enabled <true|false>`:多线程尝试后
  仍有未布通连接时,是否在同网格上顺序重试(默认 true)。
- `--router.autorouter.refinement_threads <n>`:细化尝试使用的工作线程数;
  0 使用全部可用核心(默认 1)。
- `--router.copper_to_edge_clearance_um <um>`:板边间距(默认 250 um)。
- `--router.plane_as_obstacle <true|false>`:把平面作为其他网络的障碍
  (默认 false)。
- `--router.fanout.enabled <true|false>`:为引脚数不少于
  `--router.fanout.min_pins` 的元件预放过孔(默认 false,12)。
- `--router.fanout.min_distance_cells <n>` 与
  `--router.fanout.max_distance_cells <n>`:fanout 环搜索距离上下界,以网格
  单元为单位(默认 2 与 16)。
- `--router.bga_escape <auto|on|off>`:基于几何的 BGA 逃逸/fanout(默认
  `off`,需显式开启)。`auto` 仅根据焊盘几何识别类 BGA 阵列(某元件单层 SMD 焊盘构成
  规则行列晶格且包含内部焊盘,数量不少于 `--router.bga_escape_min_pads`),
  只对这些元件执行逃逸;`on` 还会对任意拥有足够单层 SMD 焊盘的元件强制径向
  逃逸;`off` 禁用该阶段。逃逸为每个焊盘放置短引线与合法过孔,外环焊盘优先,
  并在精确过孔/间距/DFM 图允许范围内选择最向外的方向,使外环过孔落在阵列外、
  内环过孔填入相邻间隙位置,同时保持逃逸通道畅通。通用 `fanout` 会跳过已由
  BGA 逃逸处理的焊盘。
- `--router.bga_escape_min_pads <n>`:类 BGA 阵列所需的最小单层 SMD 焊盘数
  (默认 16)。
- `--diff_pairs <json|file>`、`--diff_pairs_file <file>`:显式
  `rurouting-diff-pairs/1` 元数据,见[差分对元数据](#差分对元数据)。
- `--router.diff_pair_routing <auto|on|off>` 与
  `--router.diff_pair_meander <auto|on|off>`:差分对感知布线(线宽、先导优先
  排序、跟随引导、间距/耦合报告)与较短网络蛇形等长;两者默认 `auto`,仅在存在
  显式配对元数据时生效。
- `--router.teardrops.enabled <true|false>`:在焊盘与走线交界添加加宽的
  teardrop 短线段(默认 false)。
- `--router.teardrops.width_ratio <n>` 与
  `--router.teardrops.length_ratio <n>`:泪滴宽度与长度相对线宽的倍数
  (默认均为 2)。`min_length_um`、`max_length_um`、`min_width_um` 与
  `max_width_um` 用于夹紧几何;0 表示不设该边界。
- `--router.octilinear_style.enabled <true|false>`:可选的额外清理,在存在
  清晰连接时把最终走线重写为经间距检查的正交/45 度线段(默认 false;可能
  略增线长或弯折)。默认的 45 度布线规则不依赖该开关。
- `--router.octilinear_style.max_iterations <n>`:每条走线的简化迭代数
  (默认 3)。
- `--router.attach.copper <true|false>`:多引脚网络的可选铜单元中途接入
  (默认 false)。主轮 A* 还可以从该连接所在连通分量的同网已布走线/过孔铜上
  起步;依赖跟踪会让拆线、窗口修复与优化器在移动父走线时一并移动接入分支。
  存在密集总线链路的板、带引导的密集总线链路以及启用 `octilinear_style` 的
  运行仍只使用焊盘接入。见[布线器架构](router.zh.md#布线算法)。
- `--angle_restriction <45_degree|90_degree|any_angle>`:新布走线的板级角度
  规则(默认 `45_degree`)。`45_degree` 允许水平、垂直与 45 度段;
  `90_degree` 只允许水平/垂直;`any_angle` 保留任意角度捷径。固定输入铜
  只报告、不重写。
- `--via_in_pad <true|false>`:允许过孔中心落在同网 SMD 焊盘内(默认 false)。
- `--via_touching_pad <true|false>`:允许过孔铜接触同网 SMD 焊盘铜(默认 false)。
- `--hole_to_hole_clearance_um <um>`:所有过孔对(包括同网对)的钻孔边缘
  最小间距(默认 250 um)。
- `--hole_clearance_um <um>`:过孔钻孔边缘到异网铜的最小间距(默认 250 um;
  由 DRC 检查)。
- `--via_drills_um <json>`:按过孔 padstack 名映射钻孔直径(微米),JSON
  对象格式,例如 `'{"via_pwr":400}'`。DSN padstack 本身不携带钻孔数据。
- `--default_via_drill_um <um>`:输入与映射都没有钻孔值时的回退钻孔直径。
  仍缺少钻孔数据时会报告 `via_drill_unknown`。
- `--via_dfm_fixed_copper <error|warn|ignore>`:完全位于固定输入铜中的过孔
  DFM 发现策略(默认 `warn`)。`warn` 将其单独报告在 `fixed_input_violations`
  且不阻挡成功;`error` 计入阻塞的 `violations`;`ignore` 省略但诊断仍报告
  数量。所有策略下新布铜的过孔 DFM 约束都保持生效。
- `--fixed_copper_nets <json>`:DSN keepout/wire/via 名称到 net 的固定铜网表,
  详见 EasyEDA 兼容性一节。
- `--fixed_copper_map <file>`:包含固定铜网表的 JSON 文件。
- `--checkpoint_on_best <true|false>`:pass 或协商轮提升保留的全局最佳布通数
  时写实时最佳检查点(默认 false)。
- `--checkpoint_interval_ms <n>`:跨 pass 的实时检查点写入最小间隔(毫秒);
  非零时也会限制 `checkpoint_on_best` 写入。0 表示关闭间隔节流与仅按间隔
  触发(默认 0)。
- `--checkpoint_drc <true|false>`:每次写检查点时同时运行并写出 DRC 报告
  (默认 false)。
- `--checkpoint_output <file>`:实时最佳 SES 路径;默认使用 `-do` 输出。
- `--checkpoint_drc_output <file>`:实时最佳 DRC 路径;默认使用 `-drc` 输出。
 - `--router.portfolio.enabled <true|false|auto>`:确定性组合竞赛
   (默认 `true`,采用 `auto` 策略;`false` 保持单次布线代码路径与输出不变)。
   各变体顺序运行,冠军按 `(routed 降序、repair_recovered 升序、route_cost
   升序、variant_index 升序)` 选择,绝不按墙钟时间选择。baseline 变体始终
   第一个运行,只有已完成的变体才有资格获胜;中途被打断的竞赛报告停止状态,
   同时保留最佳已完成冠军(`routing.portfolio.champion_completed`)。`true` 与
   `auto` 都启用竞赛;解析后的策略回显为 `portfolio_policy`。
 - `--router.portfolio.auto <true|false>`:竞赛时自动门控 G-Cell 变体
   (默认 `true`)。自动策略先运行 baseline,只有结构化的基线证据(连接数、
   焊盘数、细网格面积、轮次、密集总线跨越链路数)表明板子困难且安全时才启动
   G-Cell;它会跳过宽跨越密集总线、简单/小板、过度工作、高引脚数以及轮次
   过多的板。需要至少 15 轮基线的板只解除候选的 `min_connections`/`min_grid_cells`
   小板阈值(共享 `gcell_auto_gate` 仍保留宽总线与粗规划代价门)。`false` 为 always
   模式,运行每个选中变体;`auto=true` 与 `enabled=false` 同时给出会被拒绝。
 - `--router.portfolio.variants <a,b>`:有序变体名;必须以 `baseline` 开头
   (默认 `baseline,gcell`)。`baseline` 关闭可选的 G-Cell 走廊规划后运行
   当前选项;`gcell` 开启它。未知名称与重复名称会被拒绝。
 - `--router.portfolio.max_variants <n>`:每次布线最多运行的变体数,1-8
   (默认 4)。后续条目会被确定性地丢弃,并报告在
   `routing.portfolio.variants_truncated` 中。
- `--router.placement.enabled <true|false>`:在最终布线前启用由布线结果引导的
  布局微调搜索(默认 false)。
- `--router.placement.fixed_components <a,b>`:额外不可移动的元件位号;DSN 与
  KiCad 已锁定的摆放始终固定。
- `--router.placement.movable_components <a,b>`:可选的可移动允许列表;列入
  其中的大器件即使超过 `max_movable_pins` 也可移动。留空时,所有未固定且
  引脚数不超过 `max_movable_pins` 的元件都可移动。
- `--router.placement.max_movable_pins <n>`:自动模式的引脚数保护;更大器件
  保持原位,除非列入 `movable_components`(默认 40;0 表示关闭保护)。
- `--router.placement.radius_um <um>`:元件距原始位置的最大位移(默认 200;
  不得小于 `step_um`)。
- `--router.placement.step_um <um>`:候选平移步长(默认 100)。
- `--router.placement.rotations <deg,deg>`:可选的相对原始朝向旋转偏移角度;
  留空表示只做平移(默认)。
- `--router.placement.max_candidates <n>`:每轮贪心搜索中实际布线的候选数
  (默认 8)。
- `--router.placement.max_rounds <n>`:贪心轮数;每轮最多接受一个元件的移动
  (默认 2)。
- `--router.placement.evaluation <quick|full>`:候选评估方式(默认 `quick`;
  `full` 直接把完整候选布线作为最终结果)。
- `--router.placement.time_budget_ms <n>`:候选搜索阶段的时间预算;0 表示
  不额外限制(默认 0)。
- `--placement_report <file>`:写出布局搜索 JSON 报告;需要先启用布局搜索。
- `--adjusted_dsn <file>` / `--adjusted_pcb <file>`:写出应用已接受移动后的
  DSN / KiCad PCB 副本;保留原始布局时直接复制输入文件。
- `--router.gpu.enabled <true|false>`:在带 `gpu` feature 的构建中请求 GPU
  障碍图栅格化(默认构建默认 true;`false` 强制使用 CPU)。`true` 时遵循
  `gpu.policy`。
- `--router.gpu.policy <auto|always|off>`:障碍图栅格化策略(默认 `auto`)。
  `auto` 让前 `gpu_min_builds` 次建图留在 CPU,后续重建只有在尺寸位于
  `gpu_auto_min_elements..gpu_auto_max_elements` 内时才尝试 GPU;`always`
  对每次符合条件的建图都尝试 GPU 以便 A/B 对比;`off` 完全不使用 GPU。
- `--router.gpu.min_builds <n>`:auto 策略允许尝试 GPU 之前留在 CPU 的建图
  次数(默认 8;0 表示首次建图即可尝试)。
- `--router.gpu.auto_min_elements <n>` 与
  `--router.gpu.auto_max_elements <n>`:auto 策略的层单元尺寸窗口(默认
  1000000 与 20000000;上限同时受 `gpu.max_elements` 限制)。
- `--router.gpu.adapter <name>`:选择名称包含该文本的适配器,或 `auto`
  (默认 auto)。
- `--router.gpu.backend <auto|vulkan|dx12>`:GPU 后端选择(默认 auto)。
- `--router.gpu.max_elements <n>` 与 `--router.gpu.max_tiles <n>`:GPU
  层单元数与工作瓦片数上限(默认 40000000 与 4000000)。
- `--router.gpu.search_enabled <true|false>`:GPU 混合搜索总开关(默认 true)。
  `false` 强制关闭策略;未同时指定 `--router.gpu.search_policy` 的显式 `true`
  保持旧含义 `always`。该搜索需要 `gpu` feature 且启用 GPU 建图
  (`gpu_enabled=true`,`gpu_policy` 不为 `off`)。
- `--router.gpu.search_policy <auto|always|off>`:GPU 混合搜索调度策略(默认
  `auto`)。`auto` 只对网格层单元数至少 2500000 或连接数至少 40 的板运行精确
  GPU 反向 cost-to-go 场,小板在初始化引擎前即被跳过;闸门按每次路由尝试/网格
  评估,因此低于阈值的细化或重试层也会被跳过(合并统计可能在已启用尝试旁报告
  `auto_skipped`)。`always` 对超过 `gpu_search_min_nodes` 的每次搜索都尝试;
  `off` 关闭。矛盾的显式组合
  (`search_enabled=false` 配 `auto`/`always`,或 `search_enabled=true` 配
  `off`)以退出码 2 拒绝。生效的当前拥塞代价与粗粒度 G-Cell 引导在所有策略下
  (含 `auto`)都回退 CPU A*。
- `--router.gpu.search_min_nodes <n>`:搜索可切换到 GPU 场之前的 CPU A* 节点
  阈值(默认 400000;`auto` 策略保持 400000,因为更高阈值会损失大部分节点节省)。
- `--router.gpu.search_mode <prune|path>`:GPU 搜索交接模式(默认
  `prune`):`prune` 把精确 cost-to-go 场与最优界交给继续运行的 CPU A*,后者保留
  启发式、平局顺序与父指针,因此保持 CPU 路径;`path` 从场中提取路径(实验性;
  固定平局顺序可能与 CPU A* 不同)。
- `--router.gcell.enabled <true|false>`:可选的粗粒度 G-Cell 走廊引导(默认
  false)。为 `false` 时不调用规划器,布线输出与无 G-Cell 的构建一致;
  `routing.gcell` 为 `null`,`gcell_*` 选项回显默认值。
- `--router.gcell.pitch_um <um>`:显式粗网格间距(默认自适应 0.5 mm;单元
  预算或参考走线节距需要时为 1.0 mm)。
- `--router.gcell.target_cells <n>` 与 `--router.gcell.max_cells <n>`:
  自适应 0.5 mm 单元预算(默认 20000)与每层粗单元硬上限(默认 65536);
  间距按 1.5 倍增大直到两者满足。
- `--router.gcell.max_iterations <n>`:粗 PathFinder 扫描轮数(默认 4)。
- `--router.gcell.present_weight <n>`、`--router.gcell.history_weight <n>`:
  每个溢出粗单元的当前拥塞与历史权重(默认 60 与 40)。
- `--router.gcell.via_cost <n>` 与 `--router.gcell.bend_cost <n>`:粗过孔
  换层与每次转向代价(默认 20 与 2)。
- `--router.gcell.corridor_dilation <n>`:走廊近邻环半径(粗单元,默认 1;
  0 关闭近邻环)。
- `--router.gcell.off_penalty_factor <n>`:走廊外按粗单元计入惩罚
  `clamp(round(10 * factor * G / p_fine), 20, 2000)` 的乘数;近邻环减半
  (默认 0.5)。
- `--router.gcell.layer_agnostic <true|false>`:忽略走廊层掩码,只引导平面
  拓扑(默认 false,按层走廊)。
- `--router.gcell.min_corridor_cells <n>`:跳过粗路径跨度少于该单元数的引导
  (默认 0,即引导所有已映射连接)。
- `--router.gcell.guide_bus_links <true|false>`:是否引导密集总线与层偏置
  连接(默认 true;其通道/过孔引导仍然优先)。
- `--router.gcell.capacity_scale_permille <n>`:粗容量估计的乘数(默认 1000)。
- `--router.gcell.max_expansions <n>` 与
  `--router.gcell.max_expansions_per_connection <n>`:确定性粗 A* 扩展预算
  (默认 20000000 与 200000;每连接 0 表示不限);耗尽时保留最优快照并报告
  `budget_exhausted`。
- `--router.gcell.max_guided_rounds <n>`:应用粗走廊的协商轮数(默认 0,即
  每轮)。
- `--router.gcell.gate_wide_bus <true|false>`:在含至少 8 条交叉密集总线
  连接的板上跳过 G-Cell 规划(默认 true;`0496`、`0033`)。
- `--router.gcell.min_connections <n>` 与 `--router.gcell.min_grid_cells <n>`:
  小板门控;当连接数低于 `min_connections`(默认 24)且细网格单元数低于
  `min_grid_cells`(默认 3000000)时跳过规划;任一项设为 `0` 即关闭对应条件。
- `--router.gcell.max_plan_iterations <n>`:代价门控;当粗协商迭代数超过该值、
  未收敛或耗尽预算时丢弃引导(默认 2;0 关闭门控)。
- `--router.gcell.repair_guidance <true|false>`:允许在末段窗口与密集总线
  修复中使用粗引导(默认 false;软重试/拆线重布、优化器与缩颈恢复永不使用)。
- `--router.gcell.enabled=true` 时 CLI 会在布线后打印 `gcell:` 摘要行(网格、
  映射/走廊/跳过数量、迭代数、溢出、收敛与基础代价)。MCP 接受同名 `gcell_*`
  路由参数,在 `requested_options`/`effective_options` 中回显,并在
  `routing.gcell` 中报告统计。
- `--gui.enabled=false`、`--api_server.enabled=false` 与
  `--mcp_server.enabled=false` 为兼容性接受。GUI 与通用 REST API 未实现。
- `rurouting hello`:镜像 recipe 使用的冒烟测试命令。

自适应细网格细化有尝试或跳过的层时会打印
`refinement: A attempted, B accepted, C skipped`。每个目标间距都会向上搜索
不超过 `max_grid_cells_per_layer` 的最细整数微米间距,因此名义目标超限时仍可
找到可行的中间层。显式 `--router.grid_pitch_um` 会禁用自动细网格重试,但仍
保留同网格顺序重试。启用可选 octilinear 清理且结果有改写
时会打印 `style: N trace(s) rewritten with octilinear segments`。
GPU 混合搜索有尝试、在显式 `always` 策略下实际启用或记录了不可用原因时,
CLI 会打印一行有界的 `gpu search: enabled=..., policy=..., mode=...,
N attempt(s), F field(s), P prune(s), R path(s), U upload(s), B fallback(s),
T ms reasons [...]`;默认 `auto` 策略在跳过板或没有尝试时不打印,`off`/
`search_enabled=false` 运行也不打印。
不符合当前角度规则的固定输入走线会打印 `fixed copper:` 警告;DSN 缺少钻孔
数据时会打印 `via drill data is missing` 警告。固定铜映射转换会打印
`fixed copper: ...`;未知或无法转换的键会打印警告。`-drc` 写出的 JSON 报告
包含 `violations`、`fixed_input_violations`、`ignored_class_violations`、
`diagnostics`、`fixed_copper` 以及 DRC 的 `effective_options`。阻塞的
`violations` 条目携带 `fixed_input`、`component`/`pin`(以及
`component2`/`pin2`)、`same_footprint` 与 `placement_fixable`;报告顶层还有
覆盖阻塞 `violations` 的 `new_copper_violations`、
`fixed_input_clearance_violations`、`same_footprint_violations` 与
`placement_fixable_violations` 计数。只有阻塞的
`violations` 才让命令以非零退出。使用 `-inc` 时,涉及被忽略网类的固定输入
发现会移入 `ignored_class_violations`,不再让命令失败。

检查点文件先写入同目录临时文件、同步后再原子重命名;`<output>.status.json`
sidecar 记录状态、轮次、pass、已布通/连接数、已用时间、`updated_at` 与 DRC
违规数。CLI 每次写入打印一行有界的 `checkpoint:` 日志。CLI 没有优雅停止
信号:`SIGINT` 仍按原方式终止进程,但最后一份有效检查点保持可用。优雅停止
属于异步 HTTP 作业操作。

### 独立的 SES 校验

路由时的 DRC 检查内存中的板与布线对象;独立校验器重新读取序列化后的 SES,
并对照原始设计独立检查。它默认(`verify_ses=auto`)在每次布线路由后运行:

- `--verify_ses` 选择策略。`auto`(默认)校验每次布线路由。给出 `-drc` 或
  `--ses_report` 时报告结果,并以校验通过与干净 DRC 作为门禁;仅 `-do` 时
  静默校验(不增加 stdout/stderr,SES 字节不变)且只在未通过校验时失败,
  因此下文 0496 的 DFM 发现等 DRC 结果不会改变纯路由输出或退出状态。
  `true`/`always` 即使没有 `-do` 也强制布线,并始终报告、以干净 DRC 为门禁;
  `false`/`never` 关闭校验并恢复校验前的输出形态。
- 校验会重新读取 `-do` 写出的 SES(未给 `-do` 时校验内存序列化文本)。它从
  `-de` 重新加载原始设计,用 `src/ses.rs` 读取器解析 SES,应用 SES 布局以重建
  布局搜索移动,将原有板铜与新布铜一对一分类,并用与路由相同的已解析 DFM、
  铜到板边、固定铜映射、`ignore_net_classes` 与布线意图选项运行精确 DRC 引擎。
  随后比较重新加载的布局、布出的 wire/via、`library_out` 焊盘栈与 DRC 报告
  (违规多重集、分类计数、`items_checked`、`fixed_input_dfm_findings`)。
  出现结构不匹配或 DRC 不一致时命令失败;校验不改变布线结果或写出的 SES 字节。
- `--ses <file>`:不布线,直接对照 `-de` 校验已有 SES。由于没有可比较的内存路由,
  该模式只报告独立的结构、布局、固定/布出铜与精确 DRC 检查(`drc.agreement` 与
  `drc.in_memory` 为 null)。校验失败或重新加载的 SES DRC 有阻塞违规时非零退出。
- `--ses_report <file>`:写出结构化 JSON 报告;`-drc` 也嵌入同一对象为
  `ses_verification`,并在 `effective_options` 中回显 `verify_ses`(策略)与
  `verify_ses_ran`(校验是否运行)。即使校验未运行,DRC 报告也回显策略,
  例如单独 `-drc` 报告 `auto` 且 `verify_ses_ran: false`。使用
  `--verify_ses false`/`never` 时,路由、SES 与 DRC 输出保持校验前的形态。
- MCP `route` 默认校验(`verify_ses=auto`),因为其结果始终包含 DRC:返回
  `ses_verification`,`success` 要求校验通过,`reason_codes` 包含
  `ses_verified` 或失败/不匹配代码。传入 `verify_ses: false`(或 `"never"`)
  可跳过校验,`true`/`"always"` 可在无输出时强制布线并报告。提供
  `ses`/`ses_text` 的 `drc` 始终校验,并报告
  `effective_options.verify_ses: "always"` 与 `verify_ses_ran: true`。
  请求与有效选项以 `auto`、`always` 或 `never` 回显策略。

`--ses` 模式下 `-drc <file>` 写出重新加载的 SES DRC 报告(带
`ses_verification`),并拒绝 `-do`、布局与检查点输出。报告的 `counts` 与
`mismatches` 覆盖头部(`base_design`、分辨率、会话名)、布局、固定/布出铜
(`wire_*`/`via_*` 与 protect 标记)、`library_out` 焊盘栈与 DRC 一致性。
`moved_places` 列出相对输入设计的布局变化:与内存中的最终布局一致时视为合法的
布局搜索移动,否则记为不匹配。固定铜按网络、层、宽度与端点(wire)或网络、焊盘栈
与中心(via)一对一匹配;只有未匹配的 SES 铜作为新铜进入 DRC,因此即使原有铜未标
protect 也不会被重复计数。固定铜被改动或缺失会报告;`--ses` 模式下被改动的条目
同时按会话在原板上新增的铜处理。翻面只报告不重建。精确几何检查复用与布线相同的
`src/drc.rs` 引擎:独立性体现在脱离路由状态与 SES 往返序列化,而不是第二套 DRC
实现。由于校验器应用与路由相同的已解析 DFM 选项,密集过孔区域可能报告 KiCad 默认
DRC 不检查的过孔钻孔间距发现;例如 0.4.0 `0496` 的 SES 在默认 250 um 下报告
`hole_clearance` 发现,而 `--hole_clearance_um 0` 下没有。这是 DFM 策略差异,
不是序列化漂移;route 时校验仍检查与内存 DRC 的一致性。

### 布局微调搜索

`--router.placement.enabled true` 会在最终布线前,以真实布线结果评估小范围
移动,对**现有**布局做微调。它不是全局布局器,并从机制上保留宏观布局规划:

- DSN 锁定摆放(`(lock_type position)`)、从补充 `.kicad_pcb` 导入的 KiCad
  `(locked yes)` 封装,以及 `fixed_components` 中的位号绝不移动;
- 自动模式下,引脚数超过 `max_movable_pins` 的器件保持原位,除非明确列入
  `movable_components`;
- 每个被移动元件都保持在原位 `radius_um` 范围内;未设置 `rotations` 时只做
  平移,且从不翻面;
- 每轮最多接受一个元件的移动,因此默认运行最多移动 `max_rounds`(2)个元件;
- 只有最终完整布线的字典序目标严格改善时才采用新布局:未布通连接、路由器
  DRC 违规、综合布线代价(欧氏线长加上每个过孔 2 mm),最后是位移量;否则
  保留原始布局与布线结果。

候选平移在 `step_um` 网格上、半径范围内生成,并按网络半周长线长变化排序
(接触基线未布通网络的元件优先尝试)。每个候选先合法化再布线:焊盘必须位于
板内并满足铜到板边间距,且与其它焊盘、keepout、固定走线和固定过孔保持间距;
不同元件的同网焊盘也不得重叠。已有走线或过孔的网络所属元件会被跳过,因为
布局搜索不移动固定铜。封装 keepout 视为固定障碍;焊盘会重叠封装 keepout
的元件无法通过合法化门槛,因此这类器件通常保持原位。

`evaluation=quick`(默认)用有界探测布线评估候选(1 轮协商、不做细网格、
顺序重试与优化器,最多 4 个 pass),再以完整参数重布选中的布局;若完整结果
没有严格改善则回退原结果。`evaluation=full` 对每个候选都用完整参数布线,
并复用被接受候选的结果;其探测会计入 DRC,而 quick 探测比较未布通数量、
加权代价与位移。最终完整布线始终与基线在未布通数量、路由器 DRC、加权代价
与位移上比较。候选搜索阶段受 `time_budget_ms` 限制(0 表示不额外限制;MCP 服务端
作业预算仍然生效)。布局搜索不能与检查点同时启用。

示例:

```bash
rurouting -de board.dsn+board.kicad_pro+board.kicad_pcb \
  -do board.ses -drc board.drc.json \
  --router.placement.enabled true \
  --router.placement.fixed_components J1,U1 \
  --router.placement.movable_components R1,R2,C1 \
  --router.placement.max_movable_pins 40 \
  --router.placement.radius_um 200 --router.placement.step_um 100 \
  --placement_report board.placement.json \
  --adjusted_dsn board.adjusted.dsn \
  --adjusted_pcb board.adjusted.kicad_pcb
```

报告记录固定/锁定/配置/可移动/跳过元件、有效布局选项、基线与最终指标、
`baseline_profile`、被移动元件(`from`/`to` 为 KiCad 毫米与旋转角度)、每次
试验的代理变化、每次试验的 `static_delta`(候选减基线:连接数、飞线 HPWL/MST、
估算外部交叉、10 mm 窗口峰值引脚、layout_score 百分比、风险与逃逸风险迁移)
与探测指标、`selected_placement`、`fallback_to_baseline`、位移与耗时字段。
`wirelength_mm` 为欧氏布线线长,`via_penalty_um` 记录目标中每过孔 2 mm 的
代价。
`--adjusted_dsn` 与 `--adjusted_pcb` 只改写发生移动的摆放;保留原始布局时
直接复制输入文件。调整后的 PCB 带有被接受的封装位置与旋转,可直接用 KiCad
打开,也可供按调整后基板转换 SES 的评分脚本使用。

## MCP 服务

`rurouting mcp` 通过 stdio 提供按行分隔的 JSON-RPC 2.0。
`rurouting mcp --http <地址>` 在 `POST /mcp`(别名 `POST /v1/mcp`)提供无状态、
仅 JSON 的 MCP 2025-06-18 Streamable HTTP 端点,另有 `GET /health` 与
`GET /.well-known/agent.json`。托管服务还提供独立的同步 `POST /layout-feedback`
端点,以及仅接受路由作业并产出路由产物的异步 `/jobs`。两种传输提供五个路由/评审
工具(`route`、`drc`、`inspect`、`layout_profile`、`review`)与六个 job 工具
(`job_submit`、`job_status`、`job_stop`、`job_cancel`、`job_artifacts`、
`job_artifact`)。路由/评审结果使用共享 `rurouting-agent/1` 信封;job 工具返回
共享 job snapshot(完成 job 的 `result` 携带 route 信封与 manifest)。`route`
默认校验(`verify_ses=auto`)并接受 `ses_verification_output`;
`verify_ses: false`/`never` 关闭校验。`drc` 接受 `ses`(路径)或 `ses_text`(内联)
来校验 SES;见[独立的 SES 校验](#独立的-ses-校验)。完整代理契约见
[代理布线指南](agent.zh.md)。

### 配置

服务以安全默认值启动,可选读取一个 `rurouting-server/1` JSON 文件:

```json
{
  "schema": "rurouting-server/1",
  "http": "127.0.0.1:8765",
  "max_connections": 16,
  "max_body_bytes": 33554432,
  "max_header_bytes": 65536,
  "socket_timeout_seconds": 30,
  "max_active_jobs": 2,
  "max_queue_length": 4,
  "max_total_threads": 16,
  "max_total_memory_mb": 8192,
  "max_job_time_budget_ms": 600000,
  "default_job_time_budget_ms": 300000,
  "log_level": "info",
  "log_progress_interval_ms": 60000,
  "max_retained_jobs": 256,
  "artifact_dir": "/var/lib/rurouting/artifacts"
}
```

```bash
rurouting mcp --http 127.0.0.1:8765 --config server.json --max-active-jobs 1
```

CLI 参数覆盖文件值。文件与 CLI 值都严格校验:未知键、错误类型、不支持的
`schema`、以及默认预算大于上限都会被拒绝。`RURUTING_MCP_TOKEN` 仍是环境
变量,绝不从配置读取。`artifact_dir`(或 `--artifact-dir <path>`)设置托管
路由产物根目录并启用路由产物作业,详见
[代理布线指南](agent.zh.md#托管路由作业与产物)。文件中的 `http` 或 `--http`
选择 HTTP;两者都没有时使用 stdio。HTTP 默认限制为 32 个连接、32 MiB 请求体、
64 KiB 请求头与 30 秒套接字超时;对应字段可覆盖它们。`rurouting mcp --help`
列出 HTTP 与作业相关的全部 CLI 参数。

### 服务日志

服务日志写入 stderr,绝不写 stdout,因此 stdio 的 JSON-RPC 保持干净。
`log_level`(默认 `info`)控制 route 作业生命周期消息:`info` 记录作业被接受
或排队、带紧凑有效设置摘要(含有效 `log_level`)的开始、阶段切换,以及终态结果(`completed`、
`partial`、`cancelled` 或 `failed`)和 routed/connections、未布通数、DRC
违例数、GPU 使用与回退、耗时和输出路径。布线进行中时,`info` 还会在轮次
变化时发出有界心跳,并且最多每 `log_progress_interval_ms` 一次(默认
60000;0 表示关闭基于时间的心跳)。`debug` 增加每个变化的 `(round, pass)`
一行,以及带 `stopped_by`、`passes`、`end_routed` 与 `best_routed` 的
轮次结束行;`trace` 只记录每个进度事件一次。阶段切换行不会在更高详细度
下重复。同步 `/mcp` route 调用使用 `[route]` 标签,
异步 `/jobs` 作业使用 `[job <id>]`;两者遵循相同的级别阈值。`info` 还会
为每次检查点写入记录一行有界日志,包含状态、已布通/连接数、轮次/pass 与
检查点路径元数据。`error` 与 `warn` 对正常生命周期消息保持安静。日志绝不
包含认证令牌或内联设计文本。

### 资源限制与作业

`max_active_jobs` 与 `max_queue_length` 限制运行中和等待中的布线作业。
每个作业从共享线程预算(`max_total_threads`)中预留线程;作业不能超过服务
上限,没有可用线程预算时排队等待。`max_total_memory_mb` 是软准入预算:
活动作业预留其有效内存预算,并且确定性的网格/搜索预检会在估算工作集超过
有效 `memory_budget_mb` 时拒绝作业;它不是操作系统强制的内存上限。时间
预算按内置默认值 → 服务器默认值/上限 → 作业请求的顺序解析,每次裁剪、默认
应用或回退都写入 `diagnostics`。`time_budget_ms` 覆盖准入后的执行时间,
不包含排队等待。
`max_retained_jobs`(默认 256)限制内存中保留的已完成作业历史;`/health`
报告 `retained_jobs`、`max_retained_jobs`、`artifacts` 与 `layout_feedback`
能力(含 `layout_feedback_endpoint`)、`artifact_dir_configured`,以及固定的
`max_job_config_bytes`(1 MiB)与 `max_server_config_bytes`(64 KiB)限制。
`artifact_dir` 下的路由产物文件会保留到运维删除,不随作业历史清理。
`POST /layout-feedback` 与同步 MCP 工具绕过路由作业准入、工作者与队列限制;
详见[代理布线指南](agent.zh.md#托管布局反馈)。

`route` 接受现有内联参数,或指向有大小上限的 `rurouting-job/1` JSON 文件
(最大 1 MiB)的 `job_config`。两种形式互斥。作业文件复用 route 参数名,
并增加 `design`、`output`、`drc_output`、`include_session`、`manifest_output`、
`checkpoint_output`、`checkpoint_drc_output`、`placement_report_output`、
`adjusted_dsn_output`、`adjusted_pcb_output`、`time_budget_ms` 与
`memory_budget_mb`;相对路径(包括 `fixed_copper_map` 与布局输出路径)从
作业文件所在目录解析,`fixed_copper_nets` 与 `via_dfm_fixed_copper` 使用
route 参数名,未知字段和不支持的 schema 版本会被拒绝,凭据不应写入该文件。

```json
{
  "schema": "rurouting-job/1",
  "design": "board.dsn",
  "output": "board.ses",
  "drc_output": "board.drc.json",
  "max_threads": 8,
  "time_budget_ms": 300000,
  "memory_budget_mb": 2048,
  "max_passes": 10,
  "max_ripups": 200,
  "pass_no_progress_limit": 1,
  "pass_no_ripup_limit": 1,
  "pass_no_improvement_limit": 0,
  "cycle_detection": true,
  "oscillation_detection": true,
  "oscillation_round_limit": 2,
  "keep_best_pass": false,
  "negotiation_rounds": 4,
  "stagnation_round_limit": 2,
  "window_repair_alternates": false,
  "max_grid_cells_per_layer": 4000000,
  "max_grid_refinements": 2,
  "max_steps": 10000000,
  "via_cost": 80,
  "optimizer_detour_threshold_percent": 50,
  "adaptive_grid_pitch_divisor": 4,
  "fanout_max_distance_cells": 16,
  "bga_escape": "auto",
  "bga_escape_min_pads": 16,
  "teardrop_width_ratio": 2,
  "octilinear_max_iterations": 3,
  "angle_restriction": "45_degree",
  "via_in_pad": false,
  "via_touching_pad": false,
  "hole_to_hole_clearance_um": 250,
  "hole_clearance_um": 250,
  "gpu_backend": "auto",
  "gpu_max_elements": 40000000,
  "gpu_policy": "auto",
  "gpu_min_builds": 8,
  "gpu_auto_min_elements": 1000000,
  "gpu_auto_max_elements": 20000000,
  "gpu_search_enabled": true,
  "gpu_search_policy": "auto",
  "gpu_search_min_nodes": 400000,
  "gpu_search_mode": "prune",
  "optimizer_enabled": true,
  "fanout_enabled": false,
  "diff_pair_routing": "auto",
  "diff_pair_meander": "auto",
  "teardrops_enabled": false,
  "plane_as_obstacle": false,
  "gpu_enabled": true,
  "octilinear_style_enabled": false,
  "copper_attach": false,
  "gcell_enabled": false,
  "gcell_layer_agnostic": false,
  "gcell_off_penalty_factor": 0.5,
  "checkpoint_on_best": false,
  "checkpoint_interval_ms": 0,
  "checkpoint_drc": false,
  "checkpoint_output": "board.live.ses",
  "checkpoint_drc_output": "board.live.drc.json",
  "portfolio_enabled": true,
  "portfolio_auto": true,
  "portfolio_variants": ["baseline", "gcell"],
  "portfolio_max_variants": 4,
  "placement_enabled": false,
  "placement_fixed_components": ["J1", "U1"],
  "placement_movable_components": [],
  "placement_max_movable_pins": 40,
  "placement_radius_um": 200,
  "placement_step_um": 100,
  "placement_rotations": [],
  "placement_max_candidates": 8,
  "placement_max_rounds": 2,
  "placement_evaluation": "quick",
  "placement_time_budget_ms": 0,
  "placement_report_output": "board.placement.json",
  "ignore_net_classes": ["SKIP"]
}
```

CLI 一节列出的所有路由选项(包括成本模型、优化器、自适应网格/细化、fanout、
泪滴、octilinear、检查点、布局搜索与 GPU 策略字段,以及角度与过孔 DFM
字段)都以相同名称在作业文件中接受;示例只展示代表性的一部分。
`adjusted_dsn_output` 与 `adjusted_pcb_output` 分别要求基于文件的 `design`
含 `.dsn` 与补充 `.kicad_pcb`。`routing-intent.json` 可以出现在 `design`
字符串中或设计同目录;作业文件也接受 `routing_intent` 对象,但不能与文件/相邻
意图同时使用。`diff_pairs`(内联 `rurouting-diff-pairs/1` 对象)或
`diff_pairs_file`(路径从作业文件目录解析)提供显式差分对元数据;
`bga_escape`、`bga_escape_min_pads`、`diff_pair_routing` 与
`diff_pair_meander` 与 CLI 同名。

组合竞赛在 `route` 上暴露为 `portfolio_enabled`、`portfolio_auto`、
`portfolio_variants` 与 `portfolio_max_variants`(作业文件使用同名)。
`portfolio_enabled` 默认为 true 并采用自动策略,接受布尔值或 `"auto"`;
`portfolio_auto` 默认为 true,`false` 为 always 模式。`requested_options`
回显这些字段;`effective_options` 增加 `portfolio_policy`(`off`、`auto` 或
`always`)与 `portfolio_selected_variants`,即按 `max_variants` 截断后的有序
去重变体列表。启用时,`routing.portfolio` 报告 `variants_configured`、
`variants_truncated`、`variants_run`、`variants_skipped`、`auto_mode`、
`auto_skip_reason`、`winner`、`winner_index`、`champion_completed`、
`stop_reason`、`total_elapsed_ms`、`total_nodes`、`total_gpu_maps` 以及
`variants` 数组,条目包含 `index`、`name`、`routed`、`connections`、
`repair_recovered`、`route_cost`、`status`、`nodes`、`passes`、`gpu_maps`、
`elapsed_ms` 与 `gcell`;关闭时为 `null`。顶层 `routing` 计数(`routed`、
`nodes`、`passes`、`gpu_maps`、优化器计数、`rounds`、`gcell`)描述冠军变体;
`routing.portfolio.total_*` 汇总已尝试变体的工作量。`portfolio_summary` 诊断
携带冠军、变体数量、总工作量、竞赛停止原因与自动跳过原因。
  每个变体与组合总计还带有 GPU 混合搜索计数(`gpu_search_enabled`、
  `gpu_search_searches`、`gpu_search_fields`、`gpu_search_routes`、
  `gpu_search_pruned`、`gpu_search_fallbacks`、`gpu_search_ms`;总计使用
  `total_gpu_search_*` 前缀),因此可在 baseline 的 GPU 工作量旁看到 G-Cell 候选
  因粗走廊引导而回退的情况;`gpu_search_ms` 仅用于诊断,绝不参与选择。

### 执行生命周期

`time_budget_ms` 是总墙钟预算,在搜索批次、pass、协商轮、细网格重试、
优化器 pass 与 DRC/输出阶段之间的安全边界检查。预算耗尽时,`route` 返回
目前达到的最佳完整快照,`status: "partial"`,并带最终计数、未布通连接、
DRC 信息(未取消时)以及 `requested_options`/`effective_options`;请求的
输出文件包含该快照。只有 `status` 为 `completed`、`routing.unrouted` 为空
且 `drc.violations` 为空时布线才算成功;固定输入的过孔 DFM 发现位于
`drc.fixed_input_violations`,在默认 `via_dfm_fixed_copper: "warn"` 策略下
不阻挡成功。`success` 反映该规则。取消会返回
`status: "cancelled"` 与最佳快照,并跳过 DRC 与输出写入。失败仍是
`isError: true` 的工具结果。协商连续 `stagnation_round_limit` 轮没有提升时
也会提前停止(默认 2;0 表示关闭),并以
`routing.negotiation_stopped: "stagnation"` 与带已用轮数和最佳布通数的
`negotiation_stagnated` 诊断报告。
振荡检测可在失败集合反复出现时更早停止协商:
`routing.negotiation_stopped: "oscillation"` 在 `routing.oscillation`
中给出模式、匹配次数与失败集合大小,并附带 `negotiation_oscillated` 诊断。
窗口与密集总线修复通过
`routing.window_repair_recovered`、`routing.window_repair_alternate_recovered`、
`routing.window_repair_variants` 与 `routing.dense_bus_recovered` 报告;
修复阶段与默认值见 [router](router.zh.md)。

优雅停止与取消不同。`POST /jobs/<id>/stop` 设置 `stop_requested`:排队作业
直接离开队列而不运行;运行中的作业在下一个安全边界停止,保留全局最佳快照,
运行 DRC,写出配置的 `output`/`drc_output`,并以 `status: "partial"`、
`stop_reason: "user_stop"` 与完整的 `wrote` 结束。重复 stop 或对已终止作业
stop 都是无操作。硬取消保持不写输出的语义,并优先于 stop;stop 优先于时间
预算截止。CLI 没有 stop 端点,stdio 的 `notifications/cancelled` 仍是硬取消。
时间预算耗尽的快照报告 `stop_reason: "time_budget"`,硬取消结果报告
`"cancelled"`,完成的布线报告 null。

`angle_restriction` 默认对所有新布走线使用 `45_degree`。A* 路径构造、
优化器候选、fanout 短引线以及每个会序列化的快照(completed、时间预算
partial、优雅停止与检查点)都遵守该规则;`90_degree` 把搜索限制为正交移动
并使用轴对齐简化,`any_angle` 保留任意角度捷径。不符合所选规则的固定输入
走线会计入 `effective_options.fixed_non_octilinear_copper` 并发出
`fixed_non_octilinear_copper` 诊断,且绝不会被重写。非 `any_angle` 规则下
仍有未布通连接时会报告 `angle_restriction_unrouted`。
`octilinear_style_enabled` 只是额外的尽力清理,不是 45 度输出的前提;硬取消
仍跳过清理且不写输出。优化器仍只在 completed 上运行;partial 或 stopped
结果报告 `optimizer_skipped_partial` 且
`effective_options.optimizer_applied: false`,
`effective_options.octilinear_applied` 反映清理是否执行。

`copper_attach`(CLI `--router.attach.copper`)是可选的多引脚扩展:主轮 A*
除了组件引脚焊盘外,还可以从该连接所在连通分量的同网已布走线或过孔铜上
起步。每条接入走线记录所属父走线与接入单元;拆线会扩展到传递依赖,窗口修复
会把依赖一并纳入窗口,优化器会跳过拥有铜接入子走线的走线,最终出口检查会在
父铜不再覆盖接入单元时丢弃该分支而不是输出悬空铜。存在密集总线链路(任意
`bus_group` 或 `bus_crossing` 链路)的板、带引导的密集总线链路以及启用
`octilinear_style_enabled=true` 的运行仍只使用原有焊盘接入。
`requested_options` 回显 `copper_attach`;`effective_options.copper_attach`
仅在请求且未与 `octilinear_style_enabled` 同时启用时为真。默认 false;该功能
的评测见[基准与性能](benchmarks.zh.md)。

当 `completed` 的布线仍留下未布通连接时,布线器会再做一次自动的焊盘逃逸
降宽重试。默认把受影响网类的宽度降低 10%(不低于最窄网类宽度)后重布;
`pad_escape_width_um` 则指定绝对逃逸宽度,可用于受控的局部逃逸,且允许
低于最窄网类宽度与板默认线宽。重试后会把每个在标称网类宽度下仍然合法的
线段恢复为标称宽度;只有焊盘逃逸或其他局部不可避免的线段保留降宽宽度,
因此降宽只留在逃逸处,不会成为全板宽度策略。重试沿用当前角度、过孔 DFM 与网格细化选项,不启用
盘内过孔;它跳过 fanout、teardrop 与 octilinear 清理,并对 `any_angle`
保留原始网格点。它只从 `completed` 布线开始;重试期间发生 stop、取消或时间
预算耗尽会让最终状态如实反映。CLI 输出
`neckdown: N trace(s) keep a reduced pad-escape width`;走线对象各自带有宽度。

同网格顺序重试、细网格细化层级与焊盘逃逸降宽重试都只在协商轮结束后执行。
如果 `time_budget_ms` 在协商轮内耗尽,布线器会返回这些回退阶段之前的最佳
快照,并增加 `fallback_skipped_time_budget` 诊断;需要它们运行时请提高预算。
引脚逃逸预检发现某些连接在当前网类规则与网格下没有可通行的源/目标单元时,
该诊断还会报告有多少未布通连接在当前网格下无法启动;被跳过的同网格重试、
细网格细化与焊盘逃逸降宽仍可能恢复一部分,需要这些回退阶段运行时请提高预算。

过孔 DFM 默认值为 `via_in_pad: false`、`via_touching_pad: false`、
`hole_to_hole_clearance_um: 250` 与 `hole_clearance_um: 250`。前两项关闭时,
过孔放置会拒绝中心落在同网 SMD 焊盘内以及过孔铜接触同网 SMD 焊盘铜;
`hole_to_hole_clearance_um` 保证所有过孔对的钻孔间距,包括同网对。DSN
padstack 通常只有铜形状而没有钻孔数据,因此 DSN 输入可按 padstack 提供
`via_drills_um` 或提供 `default_via_drill_um`;KiCad 工程会从网类读取
`via_drill`,KiCad JSON 过孔定义在存在 `drill` 时也会读取。DRC 包含
`via_in_pad`、`via_touching_pad`、`hole_to_hole` 与 `hole_clearance` 违规。
涉及新布铜的发现始终进入 `violations` 并使 `success` 为 false。完全位于
固定输入铜中的发现由 `via_dfm_fixed_copper` 控制:默认 `warn` 放入
`fixed_input_violations` 且不阻挡成功,`error` 仍放入 `violations`,而
`ignore` 省略它们;`fixed_input_via_dfm` 诊断始终报告策略与数量。固定与
新布铜混合的过孔对属于阻塞的 `violations`。缺少钻孔数据时诊断会报告
`via_drill_unknown`,且 `effective_options.via_dfm_checked` 为 false,不会
静默声称钻孔检查通过;`effective_options` 还报告已解析/总钻孔覆盖数。

`checkpoint_on_best` / `checkpoint_interval_ms` 在布线期间持久化实时全局最佳
快照。只要 pass 提升保留的全局最佳布通数,就会从协商轮内部提供快照;只有
严格的全局最佳提升才会写检查点(绝不写入回退的 pass)。非零
`checkpoint_interval_ms` 是跨 pass 的最小间隔,对 `checkpoint_on_best`
同样生效;为 0 时每次最佳提升都可写入。每次写入都会原子替换 SES 文件、
可选的检查点 DRC(`checkpoint_drc`)以及
`<output>.status.json` sidecar;sidecar 包含 `job_id`、`status`、`round`、
`pass`、`routed`、`connections`、`elapsed_ms`、`updated_at`、`stop_reason`
与 `drc_violations`。`checkpoint_output`/`checkpoint_drc_output` 默认使用
`output`/`drc_output`。最终输出或优雅停止输出会原子替换最后的检查点并更新
sidecar,其中记录最终结果的 round/pass。`GET /jobs/<id>` 报告
`stop_requested`、`stop_reason`、`checkpoint` 与 `last_checkpoint_ms`。

组合竞赛默认以自动模式开启。baseline 始终先运行;自动策略接受该板时,每个
选中变体都会运行一次完整布线(含同网格重试、细网格细化、降宽与优化器),使用
探测控制共享截止时间、取消与停止标志,但抑制进度、轮次与快照回调。总墙钟
时间是实际运行变体时间之和,因此 always 模式(`portfolio_auto=false`)会在每块
板上约使布线工作量翻倍,而自动策略只在结构上困难的板上增加 G-Cell 工作。
预检内存仍为每个选中变体预留一个保留结果,因为跳过在 baseline 结束后才决定;
预算紧张时请降低 `portfolio_max_variants` 或关闭竞赛。`gcell` 变体会启用可选
的 G-Cell 走廊规划;自动门控、选择规则与限制见
[布线器架构](router.zh.md#组合竞赛默认自动)。只有冠军会重放其轮次摘要并提交
一次最终快照,因此检查点只会写入冠军,长任务在竞赛结束前不会收到实时最佳
检查点。带 `partial` 状态但冠军已完成,表示后续变体被打断;冠军铜仍是已完成
的最佳结果。达到 `max_variants` 且所有选中变体都已完成,属于正常的
completed 运行。选择过程不运行 DRC;DRC 仍是布线后的检查。

`route` 通过 `placement_enabled`、`placement_fixed_components`、
`placement_movable_components`、`placement_max_movable_pins`、
`placement_radius_um`、`placement_step_um`、`placement_rotations`、
`placement_max_candidates`、`placement_max_rounds`、`placement_evaluation`
与 `placement_time_budget_ms` 暴露布局微调搜索,并可选用
`placement_report_output`、`adjusted_dsn_output` 与 `adjusted_pcb_output`
写出报告或调整后的设计。规则与宏观布局保护承诺与 CLI 相同;布局输出要求
基于文件的 `design` 且 `placement_enabled=true`,检查点不能与布局搜索同时
启用。启用后,结果包含与 `--placement_report` 字段相同的 `placement` 对象,
`wrote` 报告布局输出路径,诊断包含 `placement_summary` 及跳过/回退说明;
`inspect` 返回 `component_refs` 与 `locked_components` 以帮助选择固定或
可移动列表。相关布局诊断还包括 `placement_large_components_fixed`、
`placement_skipped_components`、`placement_search_stopped` 与
`placement_search_time_budget`。

`routing.rounds` 为每个协商轮报告一个对象,包含 `round`、`passes`、
`end_routed`、`best_routed`、`stopped_by` 与 `elapsed_ms`。在时间预算或
停止中断 pass 并返回之前,会先更新保留的 `best_routed`,因此它不会低于
`end_routed`。若 `keep_best_pass` 保留较早的 pass,该轮的 `end_routed`
仍描述最后一个 pass,`best_routed` 描述保留的最佳状态。`stopped_by`
取值为 `completed`、`max_passes`、`max_ripups`、`no_progress`、`no_ripup`、
`no_improvement`、`cycle`、`time_budget`、`cancelled` 或 `stopped`。
`max_passes` 为 0 表示不限轮数,此时由其他保护条件、`time_budget_ms`、
优雅停止与取消进行约束。把进度启发式都设为 0 后,只会在完成、真正的循环、
时间预算耗尽、优雅停止或取消时停止。
不设时间预算的不限轮数运行可能在真正的循环出现前探索非常大的状态空间;
应设置 `time_budget_ms` 作为外层边界。
`keep_best_pass` 默认关闭;启用后,即使后续拆线让结果回退,该轮也返回最佳
pass 状态,优化器会在这个保留状态上运行。

`effective_options` 还会报告 `grid_pitch_reason`(`explicit`、`adaptive`、
`coarsened`、`fallback` 或 `refinement`)、生效的 `gpu_policy` 以及
`gpu_min_builds` 与 auto 窗口字段、`gpu_used`/`gpu_attempted`(`gpu_used` 表示
至少一次建图在 GPU 上完成,含中间修复/轮次重建;`routing.gpu_maps` 统计报告结果
中保留的映射数)、选中的
`gpu_selected_adapter`/`gpu_selected_backend`/`gpu_device_type`/`gpu_driver`,
真实 GPU 尝试失败时的 `gpu_fallback_reason`,以及 auto 策略把建图留在 CPU 时的
`gpu_policy_skips`/`gpu_policy_reason`。`requested_options` 回显
`gpu_search_enabled`、`gpu_search_policy`、`gpu_search_min_nodes` 与
`gpu_search_mode`;`effective_options` 回显解析后的 `gpu_search_policy` 与
`gpu_search_enabled`(仅在实际启用 GPU 搜索时为 true),`routing.gpu_search`
报告 `enabled`、`policy`、`searches`、`fields`、`pruned`、`routes`、`uploads`、
`fallbacks`、`ms` 与按原因统计的 `reasons`(见
[GPU 混合搜索](router.zh.md#gpu-混合搜索))。被 `auto` 跳过的板在 `reasons` 中
报告 `auto_skipped`,且不计入 `fallbacks`。`routing.nodes` 与 `search_steps`
只统计 CPU 弹出。`memory_estimate_bytes` 给出预检内存估算的分项,其中
`gpu_search` 为 GPU 混合搜索占用的设备缓冲与 prune 模式下每 worker 的 prune 场
(禁用或被 `auto` 闸门排除时为 0);其 `portfolio` 字段为每个额外选中变体预留 8 MiB 用于保留的冠军铜
(顺序竞赛同时只保留一套障碍图与搜索缓冲,因此 `maps`、`history`、`worker_search`
与 `gpu_search` 不会倍增),`portfolio_variants` 报告选中的变体数。准入仍会拒绝
估算超过其生效 `memory_budget_mb` 的作业;请降低 `portfolio_max_variants` 或提高
预算。它还会回显解析后的 `angle_restriction`、
`via_in_pad`、`via_touching_pad`、`via_dfm_fixed_copper`、固定铜网表、
钻孔间距与钻孔映射,并增加 `fixed_non_octilinear_copper`、
`via_drills_resolved`、`via_drills_total` 与 `via_dfm_checked`。诊断包含
有界的 `optimizer_summary`、`fanout_summary`、`bga_escape_summary`、`diff_pair_summary`
与 `teardrop_summary`,分别报告候选、改进和跳过数量;自动离开默认路径时还会
报告 `grid_refinement_summary`、`grid_pitch_selected` 与 `sequential_retry`。
partial 快照还会报告 `optimizer_skipped_partial`、`octilinear_cleanup`(或
`octilinear_skipped_cancelled` / `octilinear_skipped_disabled`)以及检查点
诊断(`checkpoint_summary` 或
`checkpoint_failed`)。角度与 DFM 诊断还会报告
`fixed_non_octilinear_copper`、`angle_restriction_unrouted`、
`via_drill_unknown`、`via_drill_mapping_unused` 与 `fixed_input_via_dfm`;
固定铜映射诊断还会报告 `fixed_copper_map_applied`、
`fixed_copper_map_unknown_key`、`fixed_copper_map_net_unknown`、
`fixed_copper_map_unconverted` 与 `fixed_copper_map_multiple_matches`;
自动焊盘逃逸重试会报告 `escape_width_neckdown`。`GET /health` 报告
`gpu_compiled`、最近一次 GPU 适配器/后端/设备/驱动与失败原因、
`retained_jobs`/`max_retained_jobs`、日志设置、配置大小限制以及
`graceful_stop`/`checkpoints` 能力。

`inspect` 返回板级摘要、排序后的 `component_refs` 与 `locked_components`
(DSN `(lock_type position)` 或 KiCad `(locked yes)`)、`fixed_copper`
转换计数、输入 `diagnostics` 与 `layout`(只读 `rurouting-profile/1`
BoardProfile,包含默认 900000 ms 预算下的 `layout_score`)。`layout` 包含
`pin_escape`:它使用与布线报告相同的障碍图与可通行引脚过滤,报告
`connections`、`reachable_connections`、`unreachable_connections`、
源/目标/两端计数、`unreachable_pins`、排序后的 `unreachable_pin_refs`、
按网类与头部组件的计数以及少量示例;
不可达连接指在所规划网类线宽/间距与网格下,其源或目标引脚没有可通行单元。
`pin_escape_unreachable` 警告问题报告计数与受影响组件,并说明在该网格下
更多协商时间也无法启动这些连接;细网格细化或焊盘逃逸降宽仍可能恢复其中一部分。
配置 `pad_escape_width_um` 时,`pin_escape.pad_escape` 报告该宽度下的预检:
`width_um`、连接数、可达/不可达数、`unreachable_pins`、
`recoverable_connections`(在逃逸宽度下变为可启动的标称不可达连接)与
`by_class`;否则为 `null`。路由结果的 `pin_escape` 反映返回路由的网格与
实际宽度,因此可能在降宽重试后更低。
`drc` 返回
`violations`、`fixed_input_violations`、`ignored_class_violations`、
`new_copper_violations`、`fixed_input_clearance_violations`、
`same_footprint_violations` 与 `placement_fixable_violations`;每个阻塞
违规携带 `fixed_input`、焊盘 `component`/`pin` 引用,焊盘对发现还带
`same_footprint`/`placement_fixable` 标记,以及两个对象的 `class`/`class2`
网类名,并与
`inspect`/`route`
相同形状的 `diagnostics`、`fixed_copper` 以及紧凑的 `effective_options`
(`copper_to_edge_um`、`via_in_pad`、`via_touching_pad`、
`hole_to_hole_clearance_um`、`hole_clearance_um`、`via_dfm_fixed_copper`、
`fixed_copper_nets`、`via_drills_um`、`default_via_drill_um`、
`ignore_net_classes`、`routing_intent`、`pad_escape_width_um`、
`via_drills_resolved`、`via_drills_total`
与
`via_dfm_checked`)。提供
`output` 时,工具写出的 JSON 与返回值完全一致。`drc` 同样接受
`fixed_copper_nets`/`fixed_copper_map` 与 `via_dfm_fixed_copper`,让仅调用
DRC 的集成方看到与 `inspect`/`route` 相同的输入诊断、固定铜转换与钻孔覆盖。

硬门槛与画像问题消息会为每条固定输入发现分类计数:同封装占比(含两引脚
器件子集)、跨封装可摆放修复项,以及其余无法由摆放解决的 "other" 发现
(例如板边间距)。

`inspect` 与 `drc` 也接受 `ignore_net_classes`。涉及被忽略网类的固定输入
DRC 发现会移入 `ignored_class_violations` 且不再阻塞;新铜对被忽略铜的
发现仍留在 `violations`。`inspect.layout` 使用同一组被忽略网类计算剩余连接
与硬门槛。`review` 计算或接收该字段时,`drc_summary.ignored_class_violations`
报告其数量。

`route`、`drc`、`inspect`、`layout_profile`、`review` 与作业配置接受内联
`routing_intent` 对象(模式与 `routing-intent.json` 相同)。
`inspect.layout.connectivity` 增加 `pour_deferred_nets`、
`fixed_obstacle_nets`、`do_not_route_nets` 与完整的 `routing_intent` 对象;这些
网络不出现在剩余连接、`routing.unrouted` 或失败结果中,但其固定输入几何即使在
所属网类同时列入 `ignore_net_classes` 时仍留在真实 DRC 中。

路由结果包含 `pin_escape`(在障碍图构建前停止时为 `null`)以及
`routing.reachable_connections` / `routing.unreachable_connections`。路由结果
的 `pin_escape` 基于实际产出该路由的网格计算:细网格细化或焊盘逃逸降宽可能
消除预检发现,仍然列出的连接就是返回配置无法启动的连接。仅当返回的路由仍有
不可达连接时才发出 `pin_escape_unreachable`;其消息说明回退阶段是否仍可能
恢复它们(partial/stopped/cancelled)或已经执行(completed)。
`reason_codes` 区分 `route_unreachable_connections`、`route_fixed_input_drc`
与 `route_new_copper_drc`(固定输入过孔 DFM 发现仍使用
`route_fixed_input_violations`);即使固定输入 DRC 仍在,只要本次布线没有
引入新的铜违规,结果也会如实区分。

五个路由/评审 MCP 工具携带共享的 `rurouting-agent/1` 字段(`schema_version`、
`tool`、`reason_codes`、`input` 与 `manifest`);既有 route/DRC 字段不变。
job 工具返回共享 job snapshot(`job_id`、`tool`、`status`、`progress`、
`elapsed_ms`、`checkpoint`、停止标记/原因、`result`/`error` 与相对 HTTP URL
字段);完成 job 的 `result` 是携带信封与 manifest 的 route 工具结果。job 状态是
与 `/jobs` 共享的服务端进程状态;MCP 传输仍保持无状态。
每个 BoardProfile 都包含 `layout_score`;`layout_profile` 与 `review` 接受
`time_budget_ms`,托管服务还通过 `POST /layout-feedback` 提供相同布局反馈。
`route`、`drc`、`layout_profile` 与 `review` 接受 `manifest_output` 并在
`wrote.manifest` 中报告写入路径;`review` 还接受 `profile_output`。字段表、
BoardProfile/布局评分分区、review 决策与 manifest/产物语义见
[代理布线指南](agent.zh.md)。

stdio 下,`tools/call` 接受 `_meta.progressToken`,并为网格、布线 pass、
细网格重试、优化器、DRC 与输出阶段发出标准 `notifications/progress`。事件
会在 pass 开始时与接受连接时发出;job 状态在事件之间刷新
`progress.elapsed_ms`。事件包含 phase/round/pass/routed/best_routed/elapsed
数据。客户端可以发送
带匹配 `requestId` 的 `notifications/cancelled`;工作线程会在下一个安全
边界停止。route 调用在工作线程执行,因此布线期间可以处理进度与取消。

HTTP `/mcp` 端点保持无状态同步 JSON-RPC,没有服务器到客户端的通知流。
长路由时 MCP 客户端应使用 `job_submit`,轮询 `job_status`,以 `job_stop` 或
`job_cancel` 控制执行,并通过 `job_artifacts`/`job_artifact` 取产物;下面列出的
`/jobs` 与产物 HTTP 端点仍面向非 MCP 客户端,并与 MCP job 工具共享服务端作业
注册表与限制。`POST /layout-feedback` 是独立的
同步端点:接受 `layout_profile` 输入(`design`/`design_text`、可选 `name`、
`fixed_copper_nets`/`fixed_copper_map`、`ignore_net_classes` 与
`time_budget_ms`,且不接受输出路径),返回带 `layout_score` 的
`layout_profile` 结果。它不是 `/jobs` 作业,绝不消耗路由作业准入、工作者或
队列容量;设置 `RURUTING_MCP_TOKEN` 时与 `/jobs` 一样需要认证。详见
[代理布线指南](agent.zh.md#托管布局反馈)。

- `POST /jobs` 只接受路由作业:旧 route 参数,或信封
  `{"tool": "route", "arguments": {...}, "artifacts": true|false}`。其他 `tool`
  值会返回 `400 Bad Request`,错误信息会指向 `/layout-feedback`。成功返回
  `202 Accepted` 与 `job_id`、`tool`、`status`、`status_url`、`stop_url`、
  `cancel_url`;配置了产物存储时还包含 `artifacts_url`。
- `GET /jobs/<id>` 返回 `tool`、`status`(`queued`、`running`、`completed`、
  `partial`、`cancelled` 或 `failed`)、`stop_requested`、`stop_reason`、
  最新 `progress`(在仅阶段 DRC/output 事件间保留最近的
  round/pass/routed/best_routed/connections,完成时用最终结果回填)、
  已用时间、最新的 `checkpoint` 元数据与 `last_checkpoint_ms`、route 结果
  (`result`,含其 `manifest`)或 `error`;配置了产物存储时还包含
  `artifacts_url`。
- `POST /jobs/<id>/stop` 请求优雅停止:排队作业不运行即离开队列;运行中的
  作业在下一个安全边界停止,保留最佳快照,运行 DRC,写出配置的输出,并以
  `status: "partial"` 与 `stop_reason: "user_stop"` 结束。对已终止作业重复
  调用是无操作。
- `POST /jobs/<id>/cancel` 请求协作式硬取消;排队作业在准入时离开队列,运行
  中的作业在下一个安全边界停止,不写 DRC 或输出文件。cancel 优先于 stop。
- `GET /jobs/<id>/artifacts` 返回作业 manifest 及产物名称、大小、摘要与
  下载 URL;`GET /jobs/<id>/artifacts/<name>` 返回单个产物。路由产物作业
  (`artifacts: true`)要求配置 `artifact_dir`,只接受内联 `design_text`,拒绝
  服务器文件系统路径字段,并在 `<artifact_dir>/<job_id>/` 下写出
  `route.ses`、`route.drc.json` 与 `manifest.json`。不存在 `layout_profile` 或
  `review` 作业产物;请通过 `/mcp` 或 stdio 同步调用这些工具。信封、产物布局
  与隔离规则见[代理布线指南](agent.zh.md#托管路由作业与产物)。

异步作业与 MCP 共用同一套服务器限制和认证规则。`GET /health` 返回包含
版本、`gpu_compiled`、能力(含 `artifacts`、`layout_feedback`、
`layout_feedback_endpoint` 与 `agent_schema`)、配置限制以及活动/排队/预留状态
JSON。agent card 额外提供编译能力、`layoutFeedback` 端点与配置限制。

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

请求受配置的请求头、请求体、连接数和套接字超时限制(默认 64 KiB 请求头、
32 MiB 请求体、32 个并发连接、30 秒套接字超时)。`Origin` 只允许本地回环
主机。CORS 只回显通过校验的 Origin,不发送 `*`。
设置 `RURUTING_MCP_TOKEN` 后,MCP、`/jobs` 与 `POST /layout-feedback` 端点请求
(含 stop、cancel 与产物下载)必须携带 `Authorization: Bearer <token>`;预检
`OPTIONS` 仍不要求认证,绑定非回环地址且未设置 token 时会输出警告。`/health`
与 agent card 仍是公开元数据。

全部十一个工具声明 JSON Schema 2020-12 的 `inputSchema`/`outputSchema`、标题、
描述与行为注解。输入 schema 禁止未知属性,要求恰好提供一种输入形式(`route`
接受 `design`、`design_text` 或 `job_config`;`drc`/`inspect`/`layout_profile`/
`review` 接受 `design` 或 `design_text`;`job_submit` 接受 route 参数与
`artifacts`;`job_artifact` 要求 `job_id` 与 `name`;其他 job 工具要求
`job_id`),并编码类型与取值范围约束。成功的 `tools/call`
结果同时包含格式化 JSON 文本块和符合输出 schema 的 `structuredContent`
对象。非法参数返回协议错误 `-32602`;设计解析、I/O、队列拒绝与布线失败返回
`isError: true` 的工具结果。

- `route`:读取 DSN/KiCad 文件或内联 `design_text`,按可选覆盖参数或
  `job_config` 文件布线,按需写出 `output`/`drc_output`,返回 `status`、
  `success`、板级/布线统计(含 `gpu_maps`、`grid_refinements`、
  `grid_refinement_attempts`、`grid_refinement_skipped`、
  `sequential_retry_attempts`、`grid_pitch_reason`、优化器代价/候选与
  fanout/泪滴计数、`negotiation_stopped`、`present_congestion`、
  `present_congestion_gated`、`present_congestion_history_cells` 与
  `style_traces`)、
  `stop_reason`、未布通连接、DRC 报告、已写路径、
  `requested_options`、
  `effective_options`(最终自适应网格间距、工作线程数、应用标记、检查点
  路径与回退信息)、`fixed_copper` 转换计数、可选的 `placement` 搜索报告、
  `diagnostics`,以及公共 `rurouting-agent/1` 字段与 `manifest`;
  `manifest_output` 写出 manifest。
- `drc`:对已有设计运行间距检查,可按需把报告写到 `output`,并返回包含
  `violations`、`fixed_input_violations`、`diagnostics`、`fixed_copper`、
  DRC `effective_options`、公共 `rurouting-agent/1` 字段与 `manifest` 的
  JSON 结果;`manifest_output` 写出 manifest。
- `inspect`、`layout_profile`、`review` 与 `drc` 都接受 via DFM/钻孔映射参数
  (`via_in_pad`、`via_touching_pad`、`hole_to_hole_clearance_um`、
  `hole_clearance_um`、`via_drills_um`、`default_via_drill_um`、
  `via_dfm_fixed_copper`);生成 BoardProfile 的工具会把这些参数应用到固定输入
  DRC/DFM 硬门槛。因此无需 `.kicad_pro` 补充文件,提供 `via_drills_um` 或
  `default_via_drill_um` 即可消除 `hard_gate_dfm_coverage` 警告。
  `inspect`、`layout_profile` 与 `review` 也接受 `pad_escape_width_um` 以生成
  `pin_escape.pad_escape` 预检;提供该参数时
  且 review 建议布线时,`review.route_plan.recommended_options` 会保留它。
  `route` 用同一参数控制
  实际降宽重试并在 requested/effective options 中回显。
- `inspect`:解析设计并返回层、网络、网类、平面与计数。新增显式计数字段
  `placements`、`footprint_images`、`physical_pads`、`pad_layer_shapes`、
  `via_definitions` 与 `placed_vias`;旧字段 `components`、`pads`、`vias`
  保留以兼容。`component_refs` 与 `locked_components` 可帮助选择布局固定/
  可移动列表。`layout` 返回只读 `rurouting-profile/1` BoardProfile,包含默认
  900000 ms 预算下的 `layout_score`。`fixed_copper` 报告固定铜映射转换计数;
  `diagnostics` 报告重复板框归一化、固定铜导出等非致命输入偏差。结果包含
  公共 `rurouting-agent/1` 字段与 `manifest`;`inspect` 不写输出文件,也没有
  `manifest_output`。
- `layout_profile`:只读静态评审,返回 BoardProfile(硬门槛、路由器剩余连接、
  飞线、密度、逃逸、近似交叉与路由器对齐的 `layout_score`)与公共信封。
  `time_budget_ms`(默认 900000)选择布局评分时间范围;可选 `output` 写出完整
  工具结果,`manifest_output` 写出 manifest。它不布线、不推荐内部布局,也不
  改写布局;`layout_score.optimization` 只建议布线前是否值得考虑改进外部布局。
  需要布线决策时使用 `review`。
- `review`:只读 DSN 布线评审,返回决策(`route_now`、`route_with_tuning`、
  `inspect_input` 或 `fix_layout`)、摘要、BoardProfile(包含请求
  `time_budget_ms` 下的 `layout_score`)、`route_plan`(推荐路由选项、预算、
  阶段、rationale、avoid)、局部问题、`next_actions` 以及可选
  `drc_summary`/`route_summary`。可选 `output`、`profile_output` 与
  `manifest_output` 分别写出完整结果、纯 profile 与 manifest。它绝不推荐
  内部布局搜索、原理图或文本转 PCB。信封、布局评分、决策规则、0496 指导与
  结果示例见[代理布线指南](agent.zh.md)。
- `job_submit`:提交异步路由作业,参数与 `route` 相同并增加可选 `artifacts`
  (默认 false)。返回带 `job_id` 的共享 job snapshot;轮询 `job_status`。当
  `artifacts=true` 时要求配置服务端 `artifact_dir` 且使用内联 `design_text`,
  并拒绝服务端路径与输出字段(与 `/jobs` artifact job 相同的隔离规则)。对应
  `POST /jobs` 的 MCP 包装。
- `job_status`:按 `job_id` 返回共享 job snapshot(status、progress、已用时间/
  checkpoint 元数据、result/error、停止标记)。对应 `GET /jobs/<id>`。
- `job_stop` / `job_cancel`:请求优雅停止(partial 结果、DRC 与配置的输出)或
  协作式硬取消(cancelled、不写输出);均返回更新后的 snapshot。对应
  `/jobs/<id>/stop` 与 `/jobs/<id>/cancel`。
- `job_artifacts`:列出 artifact job 的 manifest 与产物元数据(`kind`、`name`、
  `bytes`、`digest`、相对 `url`);`job_artifact` 返回单个 UTF-8 文本产物
  (`route.ses`、`route.drc.json`、`manifest.json`)的内容与摘要。非 UTF-8
  产物返回错误;二进制产物请使用托管 HTTP 下载端点。

MCP 层遵循 MCP 2025-06-18 的
[生命周期](https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle)、
[传输](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports)
与 [工具](https://modelcontextprotocol.io/specification/2025-06-18/server/tools)
规范,并参考官方 Rust SDK(`rmcp`)的 schema/结构化结果约定及 MCP 安全建议。

## 当前范围

布线器读取上表中的输入格式,构建带间距的网格,并用确定性 A*、协商拆线、
可配置的细网格细化(默认两层)、可选优化器、默认 45 度角度规则、过孔 DFM
约束与可选 octilinear 清理进行布线。它只布自动目标:`routing-intent.json`
可声明 pour-deferred 网络与固定物理障碍,它们留在障碍图与真实 DRC 中,但不被
布线,也不报告为未布通。它还可选地对现有布局做有界、由布线
结果引导的微调(默认关闭,不是全局布局器)。它写出 SES 与 DRC JSON,
默认复核写出的 SES(`--verify_ses auto` 与 `--ses` CLI 模式、MCP `route`/`drc`
校验选项),并通过 CLI 与 MCP 服务
暴露同一引擎。MCP 服务还提供只读 DSN 布线代理工作流
(`inspect.layout`、`layout_profile`、`review`)、共享的 `rurouting-agent/1`
信封、路由器对齐的 `layout_score`、独立的同步托管 `POST /layout-feedback`
端点、仅接受路由作业的托管作业/产物,以及 MCP job 工具(`job_submit`、
`job_status`、`job_stop`、`job_cancel`、`job_artifacts`、`job_artifact`);
见[代理布线指南](agent.zh.md)。CLI 还提供只读的 `rurouting profile -de
<design>`,用于输出 BoardProfile 与
布局评分的简短摘要且不布线。默认构建使用 auto GPU 策略且只覆盖障碍图;可选的
GPU 混合搜索可接管长 A* 搜索;CPU 是
回退路径。

已提供基于几何的 BGA 逃逸/fanout(`--router.bga_escape auto`,因夹具证据
表现混合而默认 `off`,需显式开启):
仅从焊盘几何识别类 BGA 阵列,按外环优先、径向向外放置短引线与过孔,所有候选
都经过精确过孔、间距与 DFM 图检查,并在 `routing.bga_escape` 中报告。它是
逐焊盘的局部逃逸/fanout 阶段,不是覆盖整个阵列的联合平面/层逃逸布线器,
也不会根据元件或封装名推断类 BGA 器件。显式差分对元数据
(`rurouting-diff-pairs/1`)可启用差分对线宽、先导优先排序、跟随网络软耦合
引导、布线后精确间距/耦合报告与较短网络蛇形等长后处理;不支持双网耦合协商,
也不支持把差分对线宽或间距放宽到网类线宽/间距之外。没有 BGA 几何或配对元数据
时这两个阶段都是空操作。

尚未实现:native GUI、通用 REST API、原理图生成、文本转 PCB 或网表综合、几何
推挤式 shove、全局自动布局、翻面或器件交换、以初始 `.ses` 会话作为布线输入、
完整的 `KiCad` 热焊盘/反焊盘/铜皮拓扑、平面 `window` 挖空(平面按实心处理)、
完整的联合 BGA 逃逸/层规划,以及双网耦合差分对协商。`.ses` 文件只作为
校验输入接受。代理产品只覆盖 DSN 布线。
算法层面的详细限制见[布线器限制](router.zh.md#限制)。
