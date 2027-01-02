# 代理布线指南

> [English](agent.md) | 简体中文

本页定义 DSN 布线代理产品:共享响应契约、带路由器对齐 `layout_score` 的只读
BoardProfile、review 决策、布局反馈与布线工作流、托管路由作业与产物,以及其
MCP job 生命周期包装工具。
安装、输入格式、命令行与 MCP 传输细节见[使用指南](usage.zh.md);布线器测量
结果见[基准与性能](benchmarks.zh.md)。

## 适用范围

rurouting 是面向 Specctra DSN 与 KiCad JSON 的无头自动布线器。代理产品只覆盖
对现有板级设计的布线:

- 只读预检与静态风险画像,包括路由器对齐的完成概率估计(`layout_score`);
- 给出布线决策,包括推荐的路由选项、预算与下一步操作;
- 执行布线、DRC,并返回确定性结果元数据;
- 通过显式输出路径或托管路由产物交付结果。

代理层不提供原理图生成、文本转 PCB、网表综合或全局布局。布局微调仍是针对现有
布局的可选引擎研发选项(默认关闭),不属于 review 决策、下一步操作或代理工作流,
`review` 也绝不会推荐布局搜索、原理图或文本转 PCB。若 `layout_score` 提示输入
布局限制完成率,由调用方决定是否改进外部布局;代理工作流只对给定布局布线,
不移动器件。

布线引擎及其默认策略保持不变:`layout_profile` 与 `POST /layout-feedback` 提供
静态画像与布局评分分诊,`review` 推荐现有路由选项。它们不会调整默认值,也不会
改变布线输出几何。

本地 stdio MCP 服务与托管 HTTP MCP 服务以一致的工具契约提供该接口。托管服务还
提供独立的同步 `POST /layout-feedback` 端点用于布局反馈,以及仅接受路由作业并
产出路由产物的异步 `/jobs`。两种 MCP 传输都提供五个路由/评审工具与六个 job 工具
(`job_submit`、`job_status`、`job_stop`、`job_cancel`、`job_artifacts`、
`job_artifact`),后者包装 `/jobs` 生命周期与产物端点。CLI 维持现有布线与 DRC
接口,并增加只读 `rurouting profile` 摘要。

## 代理工作流

标准流程为 `inspect -> 布局反馈 -> 外部布局决策 -> review -> route/job_submit ->
drc/status -> review/artifacts`。每一步都使用相同的设计输入;若调用方可能改过
文件,可比较 `input.content_digest`。

1. **检查。** 调用 `inspect` 确认设计可解析,并读取层、网类、禁布区、已有铜、
   `component_refs`、`locked_components`、`fixed_copper` 计数与输入
   `diagnostics`。`inspect.layout` 已包含默认 900000 ms 预算下的 BoardProfile 与
   `layout_score`,因此不需要其他预算或输出文件时,只调用 inspect 可能已经足够。
   返回的网类名可用于 `ignore_net_classes`(以及 `route` 的
   `priority_net_classes`)。把 `ignore_net_classes` 传给 `inspect` 会让其剩余
   连接、硬门槛与布局评分只统计可布线网类。`routing-intent.json`(或内联
   `routing_intent` 对象)声明的 `pourNets` 与 `fixedObstacleNets` 会从剩余连接、
   `routing.unrouted` 与自动布线目标中排除,但焊盘仍留在障碍图与真实 DRC 中。
   `inspect.layout.connectivity` 报告 `pour_deferred_nets`、
   `fixed_obstacle_nets`、`do_not_route_nets` 与完整 `routing_intent` 对象。
2. **布局反馈。** 调用 `layout_profile`(本地 stdio 或托管 `/mcp`),或托管同步
   `POST /layout-feedback` 端点。传入设计与可选的 `time_budget_ms`(默认
   900000),读取 `profile.layout_score`:`probability`/`percent`、`band`、
   `optimization`、压力 `factors`、`router_policy` 与 `estimated` 工作量。
   `band: blocked` 表示硬门槛失败;`band: unlikely` 表示当前布局与策略在该预算
   内预计会留下未布通连接。
3. **决定是否改进外部布局。** `layout_score` 是提示性分诊:
   - `blocked`(硬门槛失败):不要布线。修复输入或布局后重新运行布局反馈。
     `review` 也会拒绝布线:布局/物理类硬门槛失败返回 `fix_layout`,输入/网表
     完整性失败返回 `inspect_input`。
     布线意图中的 pour/固定障碍网络会有意将其固定输入几何留在真实 DRC 中,因此
     即使所属网类同时列入 `ignore_net_classes`,这些发现仍会阻塞硬门槛;在调用方
     修改规则/封装或接受固定输入发现之前,`fix_layout` 是预期结果。布线意图的
     连接排除仍然生效。
   - `unlikely` 且 `optimization.priority: recommended`,或 `possible` 且
     `consider`:与调用方决定是否值得改进外部输入布局。代理工作流不会移动器件、
     改写布局,也不会给未提供的布局布线。若调用方能改进布局,就在外部修改后
     重新运行布局反馈再布线;否则继续 `review` 与 `route`,并接受路由实际返回
     的结果。
   - `likely` 且 `none`:无需布局返工,继续。
   把该评分当作提示性静态估计,而不是事实依据;`route` 与 `drc` 结果才是事实
   依据。
4. **评审。** 调用 `review` 获取决策、摘要、局部问题、推荐路由选项、预算、阶段与
   `next_actions`。把 `route_plan.recommended_options` 原样传给 `route`,并复用
   同一设计输入;替换选项可能改变 review 所描述的结果。即使 `layout_score` 建议
   改进外部布局,高静态风险仍可能让决策保持 `route_with_tuning`(`0496` 是参考
   用例);是否改进外部布局仍由调用方决定,不是 review 的布局动作。
5. **布线。** 使用评审后的选项与显式输出路径(或 `job_config` 文件)调用 `route`。
   只有 `status` 为 `completed`、`routing.unrouted` 为空且 `drc.violations` 为空时,
   布线才算成功。在默认 `via_dfm_fixed_copper: "warn"` 策略下,固定输入的过孔
   DFM 发现留在 `drc.fixed_input_violations`,不阻挡成功。涉及被忽略网类的
   固定输入 DRC 发现保留在 `drc.ignored_class_violations` 且不阻挡;新铜对
   被忽略铜的发现仍留在 `drc.violations`。布线意图声明的网络(`pourNets`、
   `fixedObstacleNets` 以及始终生效的 `__ROUTING_NO_NET_OBSTACLES__`)是例外:
   即使所属网类被忽略,其固定输入发现仍留在真实阻塞的 `drc.violations` 中;它们
   不出现在 `routing.unrouted` 中,也不是失败连接。路由结果还报告
   `pin_escape`:在实际产出该路由的网格上,源或目标引脚没有可通行网格单元的
   连接。在该网格下更多协商时间无法启动它们;若在已配置的细网格细化与焊盘
   逃逸降宽之后仍然存在,应修改布局、封装或网类规则。预检画像可能列出规划
   网格上的不可达连接,而路由结果报告最终剩余项。普通细间距或焊盘逃逸限制
   属于路由器的受控 pad-escape 规则:`route`/`review` 接受
   `pad_escape_width_um` 作为绝对局部降宽宽度,画像也会给出该宽度下的
   `pin_escape.pad_escape` 预检。不要把同封装焊盘重叠、同器件 class-floor
   或普通细间距逃逸交给外部摆放优化器;只有 `placement_fixable` 的跨器件
   焊盘对才是摆放候选。要把不可达连接与路由器只是
   未能布通的可布连接区分开,
   并把 `drc.new_copper_violations` 与 `drc.fixed_input_clearance_violations`
   分开查看:没有引入新铜违规的布线,仍会把固定输入 SMT 焊盘 DRC 留给布局
   负责人。必须如实报告 partial、
   stopped、cancelled、未布通与 DRC 结果。
   长任务用 `job_submit` 提交相同参数(artifact job 加 `artifacts: true`),轮询
   `job_status`,需要提前结束时使用 `job_stop` 或 `job_cancel`。避免对同一块板
   重叠启动 route/job 调用。
6. **确认。** 需要独立间距检查时调用 `drc`。`drc` 只检查输入板,不执行布线。
7. **总结与交付。** 再次调用 `review`,传入 `route_result` 和/或 `drc_result`,获取
   `route_summary`/`drc_summary`,然后从显式路径返回 SES、DRC、profile 与 review
   文件。artifact job 用 `job_status` 取结果,用 `job_artifacts`/`job_artifact`
   取文件;非 MCP 客户端仍可使用托管 HTTP 产物端点。读取 `wrote` 与
   `manifest.artifacts` 确认实际写出的内容。
   若 `route_summary.assessment` 为 `clean`,报告 clean 结果,不要仅因高静态风险
   仍保持 `decision: "route_with_tuning"` 而重新布线;M0 保留静态风险优先级并在
   `route_summary` 中给出结果;该限制记录在 issue #62 中,当前不计划修改重跑
   抑制行为。

不要对同一块板并发启动重叠的 route 调用。长任务优先使用 MCP
`job_submit`/`job_status`/`job_stop`/`job_cancel` 与时间预算,以便获得进度、
优雅停止与路由产物;非 MCP HTTP 客户端可使用仅接受路由作业的 `/jobs`,两者
共享服务端作业注册表。`POST /layout-feedback` 是同步接口,与 job 分离;它绝不
排队作业,也绝不等待路由准入。若 route 因预算耗尽以 `partial` 结束,要么按
`review` 的建议提高预算,要么如实报告 partial 结果,不要静默当作完成。

## 契约

### Schema 标识

| 标识 | 版本 | 作用域 |
|------|------|--------|
| `rurouting-agent/1` | 代理信封 | 每个路由/评审 MCP 工具结果、`/layout-feedback` 响应与托管作业结果 |
| `rurouting-profile/1` | 板级画像 | `layout_profile.profile`、`inspect.layout`、`review.profile` |
| `rurouting-layout-score/1` | 布局评分 | 每个 BoardProfile 内嵌的 `layout_score` |
| `rurouting-manifest/1` | 运行 manifest | 每个路由/评审工具结果中的 `manifest` 与 `manifest_output` 文件 |
| `rurouting-ses-verification/1` | SES 校验报告 | 校验运行时的 `route.ses_verification`(默认 `verify_ses=auto`)、提供 `ses`/`ses_text` 时的 `drc.ses_verification`,以及 `ses_verification_output` / CLI `--ses_report` 文件 |

代理层不改变默认路由策略或布线输出几何。

### 公共响应字段

每个路由/评审 MCP 工具结果都包含以下共享顶层字段;会写文件的工具额外返回 `wrote`:

| 字段 | 含义 |
|------|------|
| `schema_version` | 始终为 `rurouting-agent/1` |
| `tool` | `route`、`drc`、`inspect`、`layout_profile` 或 `review` |
| `reason_codes` | 确定性的有序代码,描述工具结果以及检测到的风险或问题 |
| `input` | 输入标识对象(见下文) |
| `manifest` | 本次调用的 `rurouting-manifest/1` 对象 |
| `wrote` | 已写路径;出现在 `route`、`drc`、`layout_profile` 与 `review` 上 |

工具结果的既有字段保持不变,并增加工具专属字段:`inspect` 增加 `layout`;
`layout_profile` 增加 `profile`;`review` 增加 `decision`、`summary`、`profile`、
`route_plan`、`issues`、`next_actions`、`drc_summary` 与 `route_summary`。每个
BoardProfile 都包含 `layout_score`。既有的 route 与 DRC 语义(`status`、
`success`、`unrouted`、DRC 发现、`wrote`)不变,只增加元数据字段。`route`
默认校验(`verify_ses=auto`):增加 `ses_verification`(提供
`ses_verification_output` 时还有 `wrote.ses_verification`,否则为 null),回显
`requested_options.verify_ses`/`effective_options.verify_ses`(`auto`、`always`
或 `never`)与 `effective_options.verify_ses_ran`,并要求 `success` 同时满足校验
通过。`verify_ses: false`/`never` 关闭校验并恢复校验前的结果形状;
`verify_ses: true`/`always` 即使无输出也强制校验。`drc` 在提供 `ses` 或
`ses_text` 时增加 `ses_verification`,并报告
`effective_options.verify_ses: "always"` 与 `verify_ses_ran: true`。

`POST /layout-feedback` 返回相同的 `layout_profile` 结果形状(`rurouting-agent/1`
信封、`tool: "layout_profile"`、含 `layout_score` 的 `profile`、`manifest` 以及
全为 null 的 `wrote` 路径)。

`reason_codes` 是确定性的有序列表,不是封闭枚举。当前示例:

- route:`route_completed`、`route_partial`、`route_cancelled`、
  `route_failed`、`route_clean`、`route_unrouted_connections`、
  `route_unreachable_connections`、`route_drc_violations`、
  `route_fixed_input_drc`、`route_new_copper_drc`、
  `route_fixed_input_violations`,以及校验运行(默认 `verify_ses=auto` 或显式
  启用)时的 `ses_verified` 或 `ses_verification_failed` 和
  `ses_verification_mismatch`/`ses_verification_drc_mismatch`;
- drc:`drc_clean`、`drc_violations`、`drc_fixed_input_violations`、
  `drc_new_copper_violations`、`drc_fixed_input_clearance_violations`、
  `drc_via_dfm_checked`、`drc_via_dfm_unchecked`,以及提供 `ses`/`ses_text`
  时的同一组 `ses_*` 代码;
- inspect:`inspect_ok` 或 `inspect_input_errors`、`inspect_input_warnings`、
  `inspect_locked_components`、`inspect_fixed_copper_converted`、
  `inspect_fixed_copper_issues`,随后是嵌套画像代码;
- layout_profile:`layout_profile_ok` 或 `layout_profile_blocked`,随后是
  `profile_ok`、`risk_high_fine_pitch_escape` 等画像代码;
- review:`review_{decision}` 加上硬门槛、画像风险、
  `budget_below_recommendation`、DRC 与 `route_result_{assessment}` 代码。

干净完成布线为 `["route_completed", "route_clean"]`;高风险画像的调优评审为
`["review_route_with_tuning", "risk_high_fine_pitch_escape"]`。
`review.route_plan.rationale`/`avoid` 与 `issues` 给出决策背后的局部代码。

带信封与 manifest 的 route 结果:

```json
{
  "schema_version": "rurouting-agent/1",
  "tool": "route",
  "reason_codes": ["route_completed", "route_clean"],
  "input": {
    "kind": "file",
    "design": "path/to/a.dsn+path/to/a.rules",
    "supplements": ["path/to/a.rules"],
    "name": "a",
    "content_digest": "fnv1a64:0123456789abcdef",
    "digest_algorithm": "fnv1a64"
  },
  "manifest": {
    "schema_version": "rurouting-manifest/1",
    "run_id": "rr-0123456789abcdef",
    "tool": "route",
    "engine": {
      "name": "rurouting",
      "version": "0.4.0",
      "agent_schema": "rurouting-agent/1",
      "profile_schema": "rurouting-profile/1"
    },
    "input": { "...": "same input object" },
    "options_digest": "fnv1a64:0123456789abcdef",
    "reason_codes": ["route_completed", "route_clean"],
    "artifacts": [
      {
        "kind": "ses",
        "name": "a.ses",
        "path": "path/to/a.ses",
        "bytes": 1234,
        "digest": "fnv1a64:0123456789abcdef"
      }
    ]
  },
  "status": "completed",
  "success": true,
  "...": "existing route fields plus wrote"
}
```

### 作业工具响应

`job_submit`、`job_status`、`job_stop` 与 `job_cancel` 返回与 `/jobs` HTTP 端点
相同的共享 job snapshot:`job_id`、`tool`、`status`(`queued`、`running`、
`completed`、`partial`、`cancelled` 或 `failed`)、`cancel_requested`、
`stop_requested`、`stop_reason`、`progress`、`elapsed_ms`、`checkpoint`、
`last_checkpoint_ms`、`result`、`error`,以及相对 `status_url`、`cancel_url`、
`stop_url`;配置了产物存储时还包括 `artifacts_url`。完成 job 的 `result` 是 route
工具结果,包含其 `rurouting-agent/1` 信封与 manifest。job snapshot 顶层不携带
代理信封。job 状态位于服务端进程内,与 `/jobs` 共享;`/mcp` 每次请求仍保持无状态。

`job_artifacts` 返回与 `GET /jobs/<id>/artifacts` 相同的列表形状:`job_id`、
`artifacts_url`、`manifest`,以及包含 `kind`、`name`、`bytes`、`digest` 与相对
`url` 的 `artifacts` 条目。`job_artifact` 返回单个 UTF-8 文本产物:
`job_id`、`kind`、`name`、`bytes`、`digest`、`content_type`、
`encoding: "utf-8"` 与 `content`;非 UTF-8 产物会被拒绝,应通过托管 HTTP 端点
下载。

### 输入标识

`input` 在响应与 `manifest.input` 中完全相同:

| 字段 | 含义 |
|------|------|
| `kind` | 使用 `design` 路径时为 `"file"`,使用 `design_text` 时为 `"inline"` |
| `design` | 主设计路径与 `+` 连接的补充文件;内联输入为 `null` |
| `supplements` | 按连接顺序排列的补充文件;内联输入为 `[]` |
| `name` | 解析或提供的设计名 |
| `content_digest` | `fnv1a64:<16 hex>`:对主设计字节及按序追加的每个补充文件字节计算(每个补充文件前有域分隔符),或对内联 `design_text` 计算 |
| `digest_algorithm` | `"fnv1a64"` |

摘要具有确定性且与文件路径无关,因此相同字节在本地与托管传输上得到相同标识。

### Manifest 与产物

manifest 具有确定性:数组有序、不含时间戳与随机值。字段含义:

| 字段 | 含义 |
|------|------|
| `run_id` | `rr-<16 hex>`;对代理 schema、工具名、引擎版本、`content_digest` 与 `options_digest` 计算 FNV-1a 64 |
| `tool` | 产生该结果的工具 |
| `engine` | 引擎名/版本以及代理与画像 schema 版本 |
| `input` | 与响应相同的输入标识对象 |
| `options_digest` | `fnv1a64:<16 hex>`;对功能性工具参数的规范 JSON 计算,排除设计/名称字段与只写路径 |
| `reason_codes` | 与响应相同的有序代码 |
| `artifacts` | 本次调用实际写出的支撑文件 |

每条产物记录包含 `kind`、`name`(文件名)、`path`、`bytes` 与 `fnv1a64:` 内容摘要。
主结果输出与 manifest 文件本身记录在 `wrote` 中,不列入 `manifest.artifacts`,
因为 manifest 无法包含自身的内容摘要。SES、DRC JSON、布局报告以及单独的纯
`profile.json` 等支撑文件会列入。例如,托管路由产物作业会列出 `route.ses` 与
`route.drc.json`,并在 `wrote` 中指明 `manifest.json`;带 `profile_output` 的
`review` 调用会把纯 `profile.json` 列为产物,而 `review.json` 是 `wrote` 中的
主输出。

每个响应都携带 `manifest`。提供 `manifest_output` 时(`route`、`drc`、
`layout_profile` 与 `review` 接受该参数),同一对象会写入该路径,且路径出现在
`wrote.manifest`。硬取消不写任何输出,因此即使请求了 `manifest_output`,被取消
的 route 也没有 manifest 文件;其 manifest 仍在工具结果中。
`POST /layout-feedback` 不接受输出路径也不写文件;其 `wrote` 路径全为 null。

### SES 校验

可选的 route 校验以及带 `ses`/`ses_text` 的 `drc` 以 `ses_verification` 返回
`rurouting-ses-verification/1`,并由 `ses_verification_output` 或 CLI
`--ses_report` 写出。顶层字段为 `schema`、`status`(`passed` 或 `failed`)、
`verified`、`drc_clean`、`session`、`base_design`、`resolution`、`placement`、
`copper`、`library`、`drc`、`counts`、`mismatches` 与 `diagnostics`。
`mismatches` 条目包含 `section`(`header`、`resolution`、`placement`、
`copper`、`library` 或 `drc`)、`code`、`message` 与 `detail`。`copper` 报告固定
与布出 wire/via 计数及匹配标志;`drc` 包含重新加载的 `ses` 报告,route 校验时
还包含 `in_memory` 报告与 `agreement`;独立的 `drc` SES 校验使 `in_memory` 与
`agreement` 为 null。`counts` 按 section 汇总不匹配数以及铜、布局与 DRC 计数。
route 校验会重新加载原始设计、应用 SES 布局、一对一区分固定铜与布出铜,并把
布局、布出铜与精确 DRC 报告同内存路由比较。完整语义、固定铜注意事项与共享的
精确 DRC 引擎见[使用指南](usage.zh.md#独立的-ses-校验)。

### 板级画像

BoardProfile(`rurouting-profile/1`)是板级设计的确定性只读静态视图。
`layout_profile` 将其作为 `profile` 返回,`inspect` 将同一对象作为 `layout`
返回,`review` 将其嵌套为 `profile`。每个 BoardProfile 都包含 `layout_score`
(见下文)。启用可选布局搜索时,其布局报告包含 `baseline_profile`,每个 trial
还包含 `static_delta`(候选减基线:连接数、飞线 HPWL/MST、估算外部交叉、
10 mm 窗口峰值引脚、layout_score 百分比、风险等级与逃逸风险迁移);布局搜索
不属于代理工作流。只读的 `rurouting profile -de <design>` CLI 命令会打印同一
画像与布局评分的简短摘要,不布线也不写文件。

| 分区 | 关键字段 |
|------|----------|
| `design` | `name`、`layers`、`signal_layers`、`nets`、`components`、`placements`、`physical_pads`、`connections`、`existing_traces`、`existing_vias`、`planes`、`keepouts`、`outline_present`、`board_area_mm2` |
| `hard_gate` | `ok`、`reasons`(`code`、`severity`、`message`)、`checked`、`not_checked` |
| `connectivity` | `connections`、`pin_connections`、`plane_connections`、`nets_with_connections`、`dangling_pins`、`nets_with_dangling_pins`、`existing_copper_nets`、`ignored_classes`、`pour_deferred_nets`、`fixed_obstacle_nets`、`do_not_route_nets`、`routing_intent`、`note` |
| `pin_escape` | `grid_pitch_um`、`grid_width`、`grid_height`、`connections`、`reachable_connections`、`unreachable_connections`、`unreachable_sources`、`unreachable_targets`、`unreachable_both`、`unreachable_pins`、`unreachable_pin_refs`、`pad_escape`(或 `null`)、`by_class`、`top_components`、`examples`、`note` |
| `airwire` | `unit`(mm)、`connections_measured`、`connections_without_airwire`、HPWL 总计/p50/p95/max、`mst_total_mm`、`by_class`、`longest` |
| `density` | `pin_pads`、每 100 mm2 的引脚与连接数、10 mm 窗口内的峰值引脚数及中心、单器件最大引脚数、最小引脚间距、最小焊盘到板边距离、`largest_components` |
| `escape` | `risk`、`fine_pitch_components`、`fine_pitch_component_count`、`high_risk_component_count` |
| `crossings` | `estimated_foreign_crossings`、`connections_measured`、`crossings_per_connection`、`method` |
| `risk` | `tier`、`dimensions`、`reason_codes`、`issues`、`note` |
| `layout_score` | `rurouting-layout-score/1` 完成概率估计;见[布局评分](#布局评分) |

`hard_gate.checked` 覆盖 `board_outline`、`net_pin_integrity`、
`pad_layer_integrity`、`fixed_input_drc` 与 `dfm_coverage`。
`hard_gate.not_checked` 明确列出 `plane_topology`、`footprint_body_keepout`、
`thermal_emi` 与 `manufacturing_signoff`;硬门槛之外的项目既未检查,也不代表通过。
`risk.tier` 为 `low`、`moderate` 或 `high`。风险维度包括 `hard_gate`(`ok` 或
`blocked`),以及 `fine_pitch_escape`、`local_density`、`airwire_crossings` 与
`board_scale`(`low`、`moderate` 或 `high`)。

连通性计数来自路由器实际的连接模型(含已有铜与平面),而不是简单的引脚对计数。
`crossings` 是直线飞线相交估算:它是布线压力指标,不是可布通性结论。画像不提供
单一不透明风险标量,除单独暴露的 `layout_score` 外也不提供可布通概率。它绝不
宣称不可布通;`risk.note`、`connectivity.note` 与问题操作说明描述静态依据,并
暴露硬门槛未检查的范围。像 `0496` 这样的细间距/逃逸密集板会以局部原因报告高
风险;干净的两引脚板报告低风险。映射进板的固定铜属于已有铜连接模型;过孔可行性
(过孔入盘、接触焊盘、钻孔间距与钻孔覆盖率)由硬门槛的
`fixed_input_drc`/`dfm_coverage` 检查,而不是单独的
`connectivity.via_feasibility` 字段。

`pin_escape` 是布线预检:它构建与路由器相同的障碍图与可通行引脚过滤,统计在
所选网类线宽/间距与网格间距下没有可通行源或目标引脚单元的连接。
`unreachable_pin_refs` 列出不同的不可达引脚;`by_class` 与
`top_components` 定位问题,`examples` 给出受影响的网络与引脚;存在不可达连接时
会显示 `pin_escape_unreachable` warning 问题。不可达连接不是路由器预算问题;
在规划网格上,更多协商时间无法启动它们,而细网格细化或焊盘逃逸降宽仍可能
恢复其中一部分。配置 `pad_escape_width_um` 时,`pad_escape` 在该降宽宽度下
重新运行过滤并报告 `width_um`、可达/不可达数、`unreachable_pins`、
`recoverable_connections` 与 `by_class`;路由结果的 `pin_escape` 报告最终
网格与实际宽度下仍不可达的连接。

`hard_gate_fixed_input_drc` 消息与 `drc` 报告会对焊盘对发现分类。每个阻塞违规
携带 `fixed_input`、`component`/`pin`(涉及两个焊盘时还有
`component2`/`pin2`),以及 `same_footprint`/`placement_fixable` 标记。报告与
摘要还暴露 `class`/`class2` 网类名、`new_copper_violations`、`fixed_input_clearance_violations`、
`same_footprint_violations` 与 `placement_fixable_violations` 计数。
同封装发现主要是差分对/封装几何问题;跨封装且可摆放修复的发现可由布局负责人
解决。`fixed_input_drc_intra_footprint` warning 问题会指出同封装占比。
硬门槛与问题消息还会为剩余 "other" 发现(例如板边间距)计数,使摆放相关
计数与总数可对账。

每个数组都按稳定键确定性排序。问题尽可能局部化,带 `component`、`net` 与
`location_mm`,并包含 `code`、`severity`、`message` 与 `action`。

### 布局评分

`layout_score`(`rurouting-layout-score/1`)是路由器对齐的静态估计:当前路由器
策略在有限 `time_budget_ms` 内布通所有剩余连接的概率。它包含在每个 BoardProfile
中:`inspect.layout`、`layout_profile.profile`、`review.profile` 与
`POST /layout-feedback` 响应。`layout_profile`、`review` 与 `/layout-feedback`
接受 `time_budget_ms`;`inspect` 始终使用默认 900000 ms。在 `review` 中,请求的
`time_budget_ms` 同时用于布局评分与 `route_plan.budget`。该估计基于默认 90%
焊盘逃逸降宽;配置 `pad_escape_width_um` 会改变路由结果与
`pin_escape.pad_escape` 预检,但不计入完成概率。

| 字段 | 含义 |
|------|------|
| `schema_version` | `rurouting-layout-score/1` |
| `semantics` | 该估计的一句话含义 |
| `time_budget_ms` | 参与评分的有限预算;默认 `900000` |
| `probability` | 估计完成概率,0..1 |
| `percent` | 整数百分比 0..100 |
| `band` | `likely`(>= 0.75)、`possible`(>= 0.45)、`unlikely`(< 0.45)或 `blocked`(硬门槛失败) |
| `probability_by_budget_ms` | 60000、300000、900000、1800000 ms 与请求预算下的概率 |
| `structural_factor` | 压力因子的乘积;硬门槛失败为 0,无剩余连接为 1 |
| `factors` | `{name, level, factor}` 条目,覆盖 `hard_gate`、`fine_pitch_escape`、`local_density`、`airwire_crossings`、`board_scale` 与 `time_budget`(无剩余连接时为 `hard_gate`、`connections`、`time_budget`) |
| `router_policy` | 使用的默认路由策略:`angle_restriction`、`fanout_enabled`、`max_grid_refinements`、`negotiation_rounds`、`optimizer_enabled`、`sequential_retry_enabled`、`via_in_pad`、`via_touching_pad` |
| `estimated` | `connections`、`layers`、基础与规划网格间距/单元数、`grid_pitch_reason`、`grid_refinement_levels`、网格宽高、`grid_cells_per_layer`、`airwire_grid_steps`、`a_star_nodes_per_step`、`a_star_work_units`、`capacity_work_units`、`failure_pressure`、`work_units`、`throughput_units_per_second` 与 `estimated_route_ms` |
| `optimization` | `priority`(`required`、`recommended`、`consider` 或 `none`)、`recommended`(布尔)、`message` 与 `note` |
| `summary` | 人类可读摘要,含百分比、连接数、预算、等级与压力原因 |
| `note` | 提示性免责声明:A* 工作与重试压力是规划近似,route/DRC 仍是事实依据 |

该估计与路由器流水线对齐:剩余连接来自路由器连接模型,网格与细化计划来自
路由器实际网格构造,策略为默认路由策略,压力因子对应静态风险维度。`semantics`
说明该估计是当前路由器策略在 `time_budget_ms` 内布通所有剩余连接的概率,来源
包括路由器连接、规划网格 A* 工作、失败压力重试与布局压力因子。基线工作是
按规划间距与飞线 HPWL 推算的 A* 走廊搜索(`airwire_grid_steps` 乘以
`a_star_nodes_per_step`,本构建为每步 400 个节点);预期协商与拆线工作是全网格
容量(`connections` 乘以规划网格单元数与层数)再乘以 `failure_pressure`
(`1 - structural_factor`,硬门槛失败时为 1)。`work_units` 为两者之和,
`estimated_route_ms` 将其除以校准吞吐量(本构建为每秒 2,000,000 工作单元)。
对硬门槛通过且有剩余连接的板,
`probability = structural_factor * (1 - exp(-time_budget_ms / estimated_route_ms))`;
`probability_by_budget_ms` 展示相同估计在更短与更长预算下的结果。该模型是静态
规划分诊,不是运行时预测;`note` 标明 A* 工作与重试压力是规划近似,route/DRC 仍是
事实依据。由于模型透明,调用方可以直接检查各因子与工作量估计,而不必把评分当作
黑盒。

硬门槛失败会把硬门槛因子置 0,因此 `probability` 与 `percent` 为 0,
`band` 为 `blocked`,`optimization.priority` 为 `required`,
`optimization.recommended` 为 true。硬门槛通过且没有剩余连接的板评分为 1.0
(`likely`,优先级 `none`)。其他情况下,`optimization.priority` 在低于 0.45 时为
`recommended`,0.45 至低于 0.75 为 `consider`,0.75 及以上为 `none`;
`optimization.recommended` 在 `required` 与 `recommended` 时为 true。

硬门槛失败已经使所有预算档位的概率为 0,因此 blocked 摘要不会再把请求预算列为
另一个阻塞原因:在硬门槛修复前,增加时间并不能解锁布线。`time_budget` 因子仍
保留在 factors 中以便查看。`review` 推荐的是风险档位的实用预算(按档位为
120000、300000 或 900000 ms),而不是更大的 `estimated_route_ms`;长估计时两者
的差异可在 `estimated.estimated_route_ms` 与预算扫掠中看到。仅在确实建议布线时,
低于推荐档位预算的请求仍会报告 `budget_below_recommendation`。

`optimization.message` 可能建议改进外部输入布局并重新运行布局反馈;它绝不推荐
内部布局搜索、原理图生成或文本转 PCB。`layout_score` 只是提示:它不是可布通性
保证或不可布通证书,校准刻意保持轻量,route/DRC 结果才是事实依据。布局反馈
不会改写布局或移动器件。

参考值:`0496_kitspace_f-91w` 在默认 900000 ms 预算下报告 27% 完成概率
(`unlikely`),`optimization.priority: recommended`,并给出外部布局改进建议;
干净的两引脚板报告 100%(`likely`,优先级 `none`)。本地记录的 `0496` review 仍返回
`route_with_tuning`;但 0.4.0 默认基准以 83/83 布通 `0496` 且 DRC 干净(见
[0496 指导](#0496-指导)、[验证](#验证)与[基准与性能](benchmarks.zh.md))。

## 工具

五个路由/评审工具与六个 job 工具都可通过 stdio 与 `POST /mcp` 使用。`inspect`
与 `drc` 是同步工具;`layout_profile` 与 `review` 是同步只读工具;`route` 是
唯一 `/jobs` 作业工具类型。五个路由/评审工具返回上述公共信封;job 工具返回共享
job snapshot(见[作业工具响应](#作业工具响应))并管理仅路由作业。
`POST /layout-feedback` 作为独立同步端点返回 `layout_profile` 结果。

- `inspect`:解析设计并返回层、网类、禁布区、已有铜、显式计数、排序后的
  `component_refs`、`locked_components`、`fixed_copper` 转换计数与输入
  `diagnostics`。`layout` 携带默认 900000 ms 预算下的 BoardProfile 与
  `layout_score`。它接受 `design`/`design_text`、可选 `name`、固定铜选项与
  via DFM/钻孔映射参数(`via_drills_um`、`default_via_drill_um`、`via_in_pad`、
  `via_touching_pad`、钻孔间距与 `via_dfm_fixed_copper`),并接受
  `ignore_net_classes` 以限定内嵌画像范围;不写任何文件。
- `layout_profile`:只读静态 BoardProfile 与 `layout_score`。接受
  `design`/`design_text`、可选 `name`、`fixed_copper_nets`/`fixed_copper_map`、
  via DFM/钻孔映射参数、`ignore_net_classes`、`time_budget_ms`(默认 900000),
  以及可选 `output`/`manifest_output`。`output` 写出完整工具结果。它不布线、
  不修改设计,也不宣称可布通性;其 `layout_score.optimization` 建议仅用于外部
  布局分诊。
- `review`:只读布线评审。接受 `design`/`design_text`、可选 `name`、固定铜选项、
  via DFM/钻孔映射参数、`ignore_net_classes`、`time_budget_ms`、`max_threads`、
  `memory_budget_mb`、`include_drc`(默认 true)、`copper_to_edge_um`、可选
  `route_result` 与 `drc_result` 对象,以及可选 `output`、`profile_output` 与
  `manifest_output`。其 `profile` 包含请求 `time_budget_ms` 下的 `layout_score`;
  同一预算也是请求的路由预算。详见
  [Review 决策与指导](#review-决策与指导)。
- `route`:现有 route 工具。字段、成功规则、partial/停止/取消语义与布局研发选项
  均不变;结果增加公共信封、manifest 与可选 `manifest_output`。可选的
  默认校验(`verify_ses=auto`,以及可选的 `ses_verification_output`)会重新读取
  序列化后的 SES,运行独立的精确 DRC 与内存比较并增加 `ses_verification`;
  此时 `success` 还要求校验通过。`verify_ses=false`/`never` 关闭校验;
  `verify_ses=true`/`always` 保持显式启用。route 也接受组合竞赛字段
  `portfolio_enabled`、`portfolio_auto`、`portfolio_variants` 与
  `portfolio_max_variants`。竞赛默认以自动模式开启:baseline 先运行,G-Cell
  只在结构上困难的板上运行,因此当 G-Cell 未严格胜出时布线输出保持与
  baseline 等价;详见
  [使用指南](usage.zh.md#执行生命周期)与
  [布线器架构](router.zh.md#组合竞赛默认自动)。长任务可用 `job_submit` 以相同
  参数异步提交。
- `drc`:现有 DRC 工具。它检查输入板(或带固定铜映射的设计)而不布线,增加公共
  信封、manifest 与可选 `manifest_output`;接受 `ignore_net_classes`,把涉及
  被忽略网类的固定输入发现移入 `ignored_class_violations`;提供 `output` 时
  写出完整结果。提供 `ses`(路径)或 `ses_text`(内联,二者互斥)时独立校验该
  SES:此时 DRC 字段描述设计加 SES 铜,`ses_verification` 携带结构、布局、
  固定/布出铜与 DRC 检查(没有内存路由比较)。
- `job_submit`:提交仅路由异步作业,参数与 route 相同并增加可选 `artifacts`
  (默认 false)。返回排队中的 job snapshot。`artifacts=true` 时要求服务端
  `artifact_dir`、内联 `design_text`,且不允许服务端路径/输出字段(与 `/jobs`
  artifact job 隔离规则相同)。对应 `POST /jobs`。
- `job_status`:按 `job_id` 只读查询 job snapshot;终止后 `result` 是带信封与
  manifest 的 route 结果。对应 `GET /jobs/<id>`。
- `job_stop` 与 `job_cancel`:请求优雅停止或协作式硬取消,并返回更新后的
  snapshot。对应 `/jobs/<id>/stop` 与 `/jobs/<id>/cancel`。
- `job_artifacts`:只读产物列表(`manifest` 与各条目的 `kind`、`name`、`bytes`、
  `digest`、相对 `url`)。`job_artifact`:按 basename 读取单个 UTF-8 文本产物并
  返回内容与摘要;非 UTF-8 产物返回错误并提示使用 HTTP 端点。对应
  `GET /jobs/<id>/artifacts[/<name>]`。

## Review 决策与指导

`review` 结果示例(节选;`profile` 还包含 `layout_score`):

```json
{
  "schema_version": "rurouting-agent/1",
  "tool": "review",
  "reason_codes": ["review_route_with_tuning", "risk_high_fine_pitch_escape"],
  "decision": "route_with_tuning",
  "summary": "High fine-pitch/escape risk; route with fanout, refinement and repair budget.",
  "profile": { "schema_version": "rurouting-profile/1", "...": "BoardProfile with layout_score" },
  "route_plan": {
    "route": true,
    "recommended_options": {
      "time_budget_ms": 900000,
      "max_threads": 0,
      "max_passes": 12,
      "max_ripups": 300,
      "keep_best_pass": true,
      "negotiation_rounds": 4,
      "max_grid_refinements": 2,
      "fanout_enabled": true,
      "fanout_min_pins": 12,
      "optimizer_enabled": true,
      "optimizer_passes": 2,
      "angle_restriction": "45_degree",
      "via_in_pad": false,
      "via_touching_pad": false,
      "hole_to_hole_clearance_um": 250,
      "hole_clearance_um": 250
    },
    "budget": {
      "recommended_time_budget_ms": 900000,
      "requested_time_budget_ms": null,
      "max_threads": 0,
      "memory_budget_mb": null
    },
    "stages": [
      "inspect", "drc", "route",
      "automatic_pad_escape_neckdown", "drc", "review"
    ],
    "rationale": [{ "code": "fine_pitch_escape_risk", "message": "..." }],
    "avoid": [{ "code": "route_passes_before_escape", "message": "..." }]
  },
  "issues": [
    {
      "code": "fine_pitch_escape_risk",
      "severity": "warning",
      "component": "U1",
      "net": null,
      "location_mm": { "x": 58.0, "y": -98.5 },
      "message": "...",
      "action": "..."
    }
  ],
  "next_actions": [
    {
      "code": "route_with_tuning",
      "tool": "route",
      "message": "Run route with the recommended options and reuse the same design input.",
      "reuse_input": true,
      "arguments": { "...": "recommended options" }
    }
  ],
  "drc_summary": {
    "included": true,
    "source": "computed",
    "clean": true,
    "violations": 0,
    "fixed_input_violations": 0,
    "ignored_class_violations": 0,
    "new_copper_violations": 0,
    "fixed_input_clearance_violations": 0,
    "same_footprint_violations": 0,
    "placement_fixable_violations": 0,
    "via_dfm_checked": true
  },
  "route_summary": null,
  "wrote": { "output": null, "profile": null, "manifest": null }
}
```

### 决策值

| 决策 | 含义 |
|------|------|
| `route_now` | 静态风险低;以安全默认值布线。 |
| `route_with_tuning` | 带指导地布线:fanout/细化/协商/修复选项与时间预算。用于静态风险中/高、请求预算低于推荐值,或提供的 `route_result` 非 clean 的情况。即使 `layout_score` 建议改进外部布局,高静态风险仍保持该决策。 |
| `inspect_input` | 硬门槛的输入、网表或完整性问题,需先检查或修复再布线。 |
| `fix_layout` | 硬门槛的板框、焊盘摆放或固定输入物理问题,或阻塞性 DRC 违规,需先修复再布线。 |

硬门槛分类只使用 error 级别的 reason。像 `hard_gate_dfm_coverage` 这样的
warning 仍保留在 `hard_gate.reasons`、`reason_codes` 与 `issues` 中,但不会覆盖
物理性的 `hard_gate_fixed_input_drc` 错误,也不会把它变成 `inspect_input`。
使用 `ignore_net_classes` 时,涉及被忽略网类的固定输入发现会进入
`ignored_class_violations`,并以非阻塞的 `hard_gate_ignored_class_drc` warning
报告,而不是 error。
布线意图的物理网络(`pourNets`、`fixedObstacleNets`、
`__ROUTING_NO_NET_OBSTACLES__`)即使所属网类同时被忽略,仍计入真实
`hard_gate_fixed_input_drc` error;它们仍不出现在剩余连接与
`routing.unrouted` 中。

Review 决策只提供 DSN 布线指导。其中不包含内部布局搜索、原理图、文本转 PCB 或
全局布局字段或建议,`next_actions` 也绝不指向布局工作流。外部布局改进建议只
存在于 `profile.layout_score.optimization`;是否采取行动由调用方在 rurouting
之外决定,review 本身不移动器件。
M0 中高静态风险优先于传入的 clean `route_result`,因此路由后的 `review` 仍可能
返回 `route_with_tuning`;clean 结果在 `route_summary.assessment` 中,调用方不应
仅因该决策而重跑(该限制记录在 issue #62 中;当前不计划修改重跑抑制行为)。

### route_plan

| 字段 | 含义 |
|------|------|
| `route` | 当前是否建议布线。 |
| `recommended_options` | 对 `route_now`/`route_with_tuning`:可直接原样传给 `route` 的路由参数对象;按需覆盖预算、pass/拆线保护、协商、网格细化、pad-escape 宽度、fanout、优化器与角度/过孔 DFM 字段。输入中的 `pad_escape_width_um`、过孔 DFM 与意图字段会被保留。非布线决策为空对象。 |
| `budget` | `recommended_time_budget_ms`、`requested_time_budget_ms`、`max_threads` 与 `memory_budget_mb`。 |
| `stages` | review 建议的有序阶段。`route_with_tuning` 使用 `inspect`、`drc`、`route`、`automatic_pad_escape_neckdown`、`drc`、`review`;其他决策使用更短列表,例如 `route_now` 的 `inspect`、`drc`、`route`、`drc`、`review`,或 `inspect_input` 的 `inspect`、`fix_input`、`review`。 |
| `rationale` | `code`/`message` 条目,解释画像得出的决策。 |
| `avoid` | `code`/`message` 条目,指出不值得花费预算的选项或做法。 |

### 问题与下一步操作

`issues` 与画像问题一致,并附带 review 的操作指导。`next_actions` 条目包含
`code`、`tool`、`message`、`reuse_input` 与 `arguments`。当 `reuse_input` 为 true
时,使用同一设计输入与提供的参数调用指定工具。当前决策中,
`route_now`/`route_with_tuning` 指向 `route`,`inspect_input` 指向 `inspect`,
`fix_layout` 指向 `drc`。`include_drc` 为 true 或提供了
`drc_result` 时给出 `drc_summary`;`source` 为 `computed` 或 `provided`,摘要报告
`clean`、`violations`、`fixed_input_violations`、
`ignored_class_violations`、`new_copper_violations`、
`fixed_input_clearance_violations`、`same_footprint_violations`、
`placement_fixable_violations` 与 `via_dfm_checked`;否则
`drc_summary` 为 `null`。调用方提供的旧版 DRC 摘要缺少这些字段时,四个分类
计数会省略。提供 `route_result` 时给出 `route_summary`,汇总
`status`、`success`、连接/已布通/未布通数、`drc_violations`、
`fixed_input_violations`、`new_copper_violations`、
`fixed_input_clearance_violations`、`new_copper_clean`、
`unreachable_connections`、`stop_reason` 以及 `clean`、`incomplete`、
`drc_failed` 或 `failed` 的 `assessment`;否则为 `null`。调用方提供的旧版
route 结果缺少这些字段时,新计数、`new_copper_clean` 与
`unreachable_connections` 会省略。当 `drc_failed` 仅来自
固定输入发现(`new_copper_clean: true`)时,摘要与 reason 代码会说明没有引入
新的铜违规,`route_result_fixed_input_drc` 代码把它与引入新铜 DRC 的布线区分开。

### 0496 指导

`0496_kitspace_f-91w` 是参考高风险板:两层、0.5 mm 间距的 QFN-64 与密集 fanout。
其画像以局部原因报告高细间距/逃逸与局部密度风险
(`risk_high_fine_pitch_escape`、`fine_pitch_escape_risk`)。在默认 900000 ms
预算下,`layout_score` 报告 27% 完成概率(`probability` 0.273)、`band` 为
`unlikely`、`structural_factor` 为 0.28、`failure_pressure` 为 0.72、
`estimated_route_ms` 约 244575 ms(约 245 s);`probability_by_budget_ms` 在
60000 ms 时为 0.061、300000 ms 时为 0.198、900000 ms 时为 0.273、1800000 ms
时为 0.28。该评分 `optimization.priority` 为 `recommended`,`recommended` 为
true,并建议在布局可改时改进外部输入布局。

`review` 仍返回 `route_with_tuning`,并强调 fanout、逃逸与修复。计划启用 fanout,
倾向保留最佳 pass 与网格细化,为布线分配更大时间预算,其 `avoid` 指导提醒不要
在 fanout/逃逸与修复之前把预算花在额外 pass 上。它绝不推荐内部布局搜索、全局
布局、原理图修改或文本转 PCB。若布局可在外部编辑,调用方可先改进布局并在布线
前重新运行布局反馈;否则调用方按评审计划布线,并接受 route 实际报告的结果。

这是对现有选项的指导,而不是调参:代理层不改变默认策略。在默认 45 度规则与策略
默认值下,0.4.0 基准以 83/83 布通 `0496` 且 DRC 干净(见
[基准与性能](benchmarks.zh.md));27% 的静态评分只是分诊依据,不是布线结果的
预测。`layout_score` 仍是静态估计;route 与 DRC 结果才是事实依据(见
[验证](#验证))。硬门槛失败会更早处理:`layout_score`
为 `blocked`/`required`,`review` 不布线(布局或固定输入物理失败返回
`fix_layout`,输入或网表完整性失败返回 `inspect_input`)。干净的两引脚板仍会得到
`route_now` 这类低风险决策,评分 likely,且提示无需布局返工。

## 本地 MCP 与托管 HTTP

| 接口面 | 端点 | 范围 | 进度与取消 |
|--------|------|------|------------|
| 本地 stdio MCP | `rurouting mcp` | 五个路由/评审工具 + 六个 job 工具 | `route` 每个请求支持 `notifications/progress` 与 `notifications/cancelled`;job 工具轮询 `job_status` |
| 托管 HTTP MCP | `POST /mcp`(别名 `POST /v1/mcp`) | 五个路由/评审工具 + 六个 job 工具 | 同步 JSON-RPC;没有服务器到客户端的通知流;job 工具轮询 `job_status` |
| MCP job 生命周期 | `job_submit`、`job_status`、`job_stop`、`job_cancel` | 仅 route 异步作业,与 `/jobs` 共享 | 轮询 `job_status`;`job_stop`/`job_cancel` 返回更新后的 snapshot |
| MCP job 产物 | `job_artifacts`、`job_artifact` | 仅路由产物 | 只读;`job_artifact` 返回 UTF-8 文本内容 |
| 托管布局反馈 | `POST /layout-feedback` | 同步 `layout_profile` 结果与 `layout_score`;不是作业 | 同步;没有 job id、进度或取消 |
| 托管路由作业 | `POST /jobs` | 仅 `route`(旧 route 参数或 `tool: "route"` 信封) | `GET /jobs/<id>` 进度、`POST /jobs/<id>/stop` 与 `/cancel` |
| 托管路由产物 | `GET /jobs/<id>/artifacts[/<name>]` | 仅路由产物 | 只读 |

本地与托管 MCP 暴露相同的工具、输入/输出 schema 与结果形状,包括相同的
`rurouting-agent/1` 信封、manifest、BoardProfile、`layout_score`、review 决策,
以及相同的 job snapshot 与产物形状。job 状态是与 `/jobs` 共享的服务端进程状态;
`/mcp` HTTP 传输仍保持无状态。
通过 MCP 调用 `layout_profile` 与 `POST /layout-feedback` 返回相同的
`layout_profile` 结果形状;相同输入下 profile/评分一致。该端点不接受输出路径,
因此其 `wrote` 路径为 null,而 `layout_profile` 在提供显式路径时可写出 profile
与 manifest 文件。本地与托管 `/mcp` 的一致性由[验证](#验证)中的 Rust 测试覆盖。
传输差异体现在 `wrote` 路径(托管上为服务器本地路径或逐作业路径)与产物 URL。

同步 MCP 调用(`inspect`、`drc`、`layout_profile`、`review`)与
`POST /layout-feedback` 绕过路由作业准入、工作者与队列限制,绝不会阻塞 `/jobs`。
`job_submit` 与 `/jobs` 使用相同的路由准入、工作者与队列限制;
`job_status`/`job_stop`/`job_cancel`/`job_artifacts`/`job_artifact` 是对共享
注册表的只读/控制调用。托管 MCP 客户端优先使用 MCP job 工具;仅接受路由作业的
`/jobs` 仍是面向非 MCP 客户端的 HTTP API。`drc`、`inspect`、`layout_profile`
与 `review` 不是 `/jobs` 工具。

## 托管布局反馈

### 端点与输入

`POST /layout-feedback` 是与 MCP 服务同一 Rust 二进制中的同步 JSON 端点。它
不是 MCP 工具,也不是 `/jobs` 作业。它接受与 `layout_profile` 相同的设计输入:
`design`(可带 `+` 连接的补充文件)或 `design_text` 恰好一种、可选 `name`、
`fixed_copper_nets`/`fixed_copper_map`、`ignore_net_classes` 与
`time_budget_ms`(默认 900000)。它不接受输出路径(`output`/`manifest_output`
会被拒绝),不写文件,并返回 `layout_profile` 结果(`rurouting-agent/1` 信封、
`tool: "layout_profile"`、含 `layout_score` 的 `profile`、manifest 以及全为 null
的 `wrote` 路径)。

该端点要求 `Content-Type: application/json`,且 `Accept` 必须允许 JSON(未提供
`Accept` 时使用默认值)。无效 JSON 或非法参数返回 `400 Bad Request`;成功调用
返回 `200 OK` 与结果。支持 `OPTIONS` 预检且不要求认证;只接受 `POST`(其他方法
返回 `405 Method Not Allowed` 与 `Allow: POST, OPTIONS`)。设置
`RURUTING_MCP_TOKEN` 后,该端点与 MCP、`/jobs` 端点一样要求
`Authorization: Bearer <token>`。

`GET /health` 声明 `capabilities.layout_feedback: true` 与
`capabilities.layout_feedback_endpoint: "/layout-feedback"`;agent card 声明
`capabilities.layoutFeedback: true` 与
`endpoints.layoutFeedback: "/layout-feedback"`。

### 与路由作业隔离

`POST /layout-feedback` 是同步接口,独立于路由作业系统。它绝不创建 `/jobs` 条目,
绝不出现在 `GET /jobs/<id>` 中,也绝不消耗路由准入:不计入 `max_active_jobs` 或
`max_queue_length`,不预留共享工作线程或软内存准入预算,也不等待排队或运行中的
路由作业。它仍受服务器 HTTP 请求限制(请求头、请求体大小、连接数、套接字超时)
与认证约束。其 `time_budget_ms` 只选择布局评分时间范围,不是路由执行预算。布线
使用 MCP `job_submit`(非 MCP 客户端使用仅接受路由作业的 `/jobs`);布局反馈与评审使用 `/layout-feedback` 或同步的
`layout_profile`/`review` MCP 工具。

## 托管路由作业与产物

MCP job 工具包装这些端点,并与 `/jobs` 共享同一服务端作业注册表、准入限制与产物
目录。对 MCP 客户端,`job_submit` 接受扁平 route 参数与可选 `artifacts` 布尔值,
内部构造 route 信封;`job_status`、`job_stop`、`job_cancel`、`job_artifacts` 与
`job_artifact` 对应 HTTP 的状态/停止/取消/产物操作。`/jobs` 与产物下载端点仍面向
非 MCP HTTP 客户端。

### 作业信封

`POST /jobs` 只接受路由作业。它保留旧请求体(直接传 route 参数),也接受路由
信封:

```json
{
  "tool": "route",
  "arguments": { "...": "route arguments" },
  "artifacts": false
}
```

`tool` 必须为 `"route"`;其他值会返回 `400 Bad Request`,错误信息会指向
`/layout-feedback`(布局反馈)。`drc`、`inspect`、`layout_profile` 与 `review`
不是作业工具;请使用 `/mcp` 或 stdio。`arguments` 按 route 输入 schema 校验
(非产物路由作业允许 `job_config` 引用);`artifacts` 为布尔值(默认 false)。
未知信封字段会被拒绝。请求体只要包含 `tool`、`arguments` 或 `artifacts` 就按
信封处理;其他对象按旧 route 参数处理。提交成功返回 `202 Accepted` 与作业快照。

`GET /jobs/<id>` 返回 `job_id`、`tool`、`status`、`cancel_requested`、
`stop_requested`、`stop_reason`、`progress`、`elapsed_ms`、`checkpoint`、
`last_checkpoint_ms`、`status_url`、`stop_url`、`cancel_url`、`result` 或 `error`。
仅接受路由作业时,`tool` 为 `route`,`result` 是带 manifest 的 route 结果。服务器
配置了产物存储时,快照还包含 `artifacts_url`。

MCP `job_submit`、`job_status`、`job_stop` 与 `job_cancel` 返回相同快照形状。
`job_submit` 直接接受 route 参数(而非 `tool`/`arguments` 信封)并增加 `artifacts`;
`artifacts=true` 与 `/jobs` 具有相同的内联 `design_text` 与 `artifact_dir` 要求,
并拒绝服务端路径与输出字段。不带 artifacts 的 `job_submit` 接受普通 route 输入,
包括 `design` 路径与 `job_config`。

### 产物布局

用 `--artifact-dir <path>` 或服务器配置 `artifact_dir` 设置托管产物根目录。未配置
根目录却请求 `"artifacts": true` 会返回 `400 Bad Request`。路由产物作业只接受
内联 `design_text`,拒绝服务器文件系统路径字段(`design`、`job_config`、
`fixed_copper_map`,以及 `output`、`drc_output`、`manifest_output`、
`profile_output`、检查点与布局输出等显式输出路径)。输出被分配并限制在
`<artifact_dir>/<job_id>/` 内:

| 工具 | 文件 |
|------|------|
| `route` | `route.ses`、`route.drc.json`、`manifest.json` |

路由产物是唯一的作业产物:`/jobs` 只接受 `route`,因此不存在 `layout_profile`
或 `review` 产物作业。通过 `/mcp` 或 stdio 同步调用时,`layout_profile` 与
`review` 仍可在提供服务器本地路径时写出正常的显式输出文件。对路由产物作业,
`manifest.artifacts` 列出 `route.ses` 与 `route.drc.json` 记录,`manifest.json`
记录在 `wrote` 中;主结果输出与 manifest 本身永远不会被列为自己的产物。

### 产物端点

- `GET /jobs/<id>/artifacts` 返回该作业的 `manifest` 与 `artifacts` 列表,每项含
  `kind`、`name`、`bytes`、`digest` 与下载 `url`;列表覆盖作业目录中的每个文件
  (包括 `manifest.json`)。
- `GET /jobs/<id>/artifacts/<name>` 返回产物字节:`.json` 为 JSON,`.ses` 为
  UTF-8 文本,其他为 `application/octet-stream`。下载仅限于该作业目录顶层的
  文件名。
- 未知作业 id 或未配置产物存储时返回 `404`。即使服务器配置了产物根目录,未请求
  产物的作业也没有作业目录。产物端点只暴露路由产物。
- MCP `job_artifacts` 返回与 `GET /jobs/<id>/artifacts` 相同的列表。MCP
  `job_artifact` 返回作业目录列表中某个 basename 对应的 UTF-8 文本产物,包含
  `content_type`、`encoding` 与 `content`;非 UTF-8 产物会被拒绝,必须通过
  `GET /jobs/<id>/artifacts/<name>` 下载。

## 认证与隔离

- **Bearer 令牌。** 在服务器环境设置 `RURUTING_MCP_TOKEN`(绝不写入配置文件或
  作业请求体)。设置后,`/mcp`、`/v1/mcp`、`/jobs`、每个 `/jobs/<id>...` 路径
  (包括 stop、cancel 与产物下载)以及 `POST /layout-feedback` 都需要
  `Authorization: Bearer <token>`。`OPTIONS` 预检仍不要求认证;`GET /health` 与
  `GET /.well-known/agent.json` 仍是公开元数据。MCP job 工具继承 `/mcp` 认证,
  并暴露同一共享作业注册表。绑定非回环地址且未设置令牌时会记录警告。
- **网络来源。** `Origin` 头只允许回环主机,CORS 只回显通过校验的来源。
- **请求与作业限制。** 可配置的请求头/请求体/连接/套接字限制约束所有 HTTP 请求,
  包括 `/layout-feedback`。route 作业还受活动作业与队列上限、共享线程预算、软
  内存准入预算以及默认/最大作业时间预算约束;裁剪与默认值会写入 `diagnostics`。
  `layout-feedback` 与同步 MCP 工具绕过路由准入,绝不阻塞 `/jobs`;它们的
  `time_budget_ms` 不是路由预算。route 作业的 `time_budget_ms` 覆盖准入后的执行
  时间,不包含排队等待。`job_submit` 与 `/jobs` 使用相同的准入、队列与工作者
  限制;job 状态/控制/产物工具不占用准入槽。完整服务器设置见[使用指南](usage.zh.md#配置)。
- **产物隔离。** 路由产物作业只接受内联设计文本,拒绝服务器文件系统路径,并只在
  各自作业目录内写出 `route.ses`、`route.drc.json` 与 `manifest.json`。产物下载
  由作业 id 与顶层文件名定位,调用方无法选择该目录之外的文件。MCP
  `job_artifact` 应用相同的列表限制且只返回文本内容;MCP job 工具与 `/jobs` 共享
  同一作业注册表与产物根目录。作业历史在内存中按服务器上限保留;`artifact_dir`
  下的文件会一直保留,直到运维删除。
- **路径语义。** 非产物 MCP 调用与 `/layout-feedback` 在服务器主机上解析
  `design`、`job_config` 与输出路径。无法与服务器共享文件系统的托管调用方应使用
  带 `design_text` 的产物路由作业,或向 `/layout-feedback` 与 MCP 工具发送内联
  `design_text`。带 `artifacts: true` 的 `job_submit` 要求内联 `design_text`;
  `artifacts: false` 时保持普通服务端路径语义。
- **日志。** 服务日志写入 stderr,绝不包含 Bearer 令牌或内联设计文本。

## 预算、停止与取消

- **`time_budget_ms` 的两种用途。** 在 `route`(及路由作业)上,它是协作式墙钟
  路由预算,在安全边界检查;服务器按默认值与上限解析并报告结果。在
  `layout_profile`、`/layout-feedback`、`review` 与 `inspect.layout` 上,它设置
  布局评分时间范围(默认 900000;`inspect` 使用默认值)。在 `review` 中,请求
  预算同时用于布局评分与 `route_plan.budget`。route 预算耗尽时返回
  `status: "partial"` 与 `stop_reason: "time_budget"` 及最佳完整快照;partial
  结果不运行优化器。布局反馈预算绝不调度、启动或停止路由执行。
- **回退阶段需要先完成协商。** 同网格顺序重试、细网格细化层级与焊盘逃逸降宽
  只在协商轮结束后执行。若时间预算在协商轮内耗尽,路由会在这三个阶段之前
  返回,并报告 `fallback_skipped_time_budget`;需要它们运行时请提高
  `time_budget_ms`。
- **评审预算指导。** 对 `review`,传入请求预算即可判断是否达到
  `route_plan.budget.recommended_time_budget_ms`;更低的请求可能得到带预算指导的
  `route_with_tuning`。同一预算会反映在布局评分与 `probability_by_budget_ms` 中。
- **优雅停止。** MCP `job_stop` 或 `POST /jobs/<id>/stop` 设置 `stop_requested`。排队中的 route
  作业不运行即离开队列;运行中的作业在下一个安全边界停止,保留全局最佳快照,
  运行 DRC,写出配置的输出,并以 `status: "partial"` 与
  `stop_reason: "user_stop"` 结束。重复 stop 或对已终止作业 stop 是无操作。
- **硬取消。** stdio 下,带匹配请求 id 的 `notifications/cancelled` 会取消同步
  route 调用;MCP `job_cancel` 或 HTTP `POST /jobs/<id>/cancel` 取消作业。硬取消返回 `status: "cancelled"` 与
  最佳快照,跳过 DRC,不写输出或 manifest。排队中的作业在准入时离开队列。
- **优先级。** 硬取消优先于优雅停止,优雅停止优先于时间预算截止。CLI 没有优雅
  停止信号:`SIGINT` 会终止进程,最后一份有效检查点仍可用。
- **内存预算。** `memory_budget_mb` 是确定性的准入与网格/搜索预检预算,不是操作
  系统强制内存上限。
  启用组合竞赛(默认自动策略)时,估算为每个额外选中变体预留一个保留的冠军
  结果,而不是额外障碍图或搜索缓冲;跳过在 baseline 之后才决定,因此预留按
  选中变体数计算。
- **检查点。** 长时间运行时,`checkpoint_on_best`、`checkpoint_interval_ms`、
  `checkpoint_drc`、`checkpoint_output` 与 `checkpoint_drc_output` 会原子写入实时
  全局最佳快照及 `.status.json` sidecar。检查点绝不会回退到布通数更低的 pass。
  stop 与取消是 route 作业的生命周期操作;同步路由/评审 MCP 工具与
  `POST /layout-feedback` 是短调用,没有 job id 或停止/取消接口;`job_status`/
  `job_stop`/`job_cancel` 提供作业接口。

## 输出路径

显式路径是工具唯一会写的文件;省略路径即不写文件。`wrote` 报告已写内容,
`manifest.artifacts` 列出带摘要的支撑文件。主输出与 manifest 本身记录在 `wrote`
中,不列入 `manifest.artifacts`。

| 工具 | 输出参数 | `wrote` 键 |
|------|----------|------------|
| `route` | `output`(SES)、`drc_output`、`manifest_output`;可选 `placement_report_output`、`adjusted_dsn_output`、`adjusted_pcb_output`、`ses_verification_output` | `session`、`drc`、`placement_report`、`adjusted_dsn`、`adjusted_pcb`、`ses_verification`、`manifest` |
| `drc` | `output`、`manifest_output` | `output`、`manifest` |
| `layout_profile` | `output`、`manifest_output` | `output`、`profile`(同一路径)、`manifest` |
| `review` | `output`、`profile_output`、`manifest_output` | `output`、`profile`、`manifest` |
| `inspect` | 无 | 没有 `wrote` 字段 |
| `POST /layout-feedback` | 无(会被拒绝) | `output`、`profile`、`manifest` 均为 null |

同一次调用中的路径必须互不相同:`review` 拒绝相等的 `output`、`profile_output` 与
`manifest_output`;`layout_profile` 与 `drc` 拒绝 `output == manifest_output`;
`route` 拒绝 `manifest_output` 等于其 `wrote` 中任何已写输出(SES、DRC、布局报告、
调整后的 DSN/PCB、SES 校验报告)。`ses_verification_output` 需要校验已启用
(`verify_ses` 不是 `false`/`never`)。冲突会在写文件前作为参数错误返回。`route` 的
`include_session: true` 会在结果中返回 SES 文本,不依赖文件。

六个 job 工具是控制面包装,不接受输出或 manifest 参数。`job_submit` 仅在
`artifacts=false` 时接受 route 输出参数;artifact job 分配服务端管理的路径,并用
`job_artifacts`/`job_artifact` 读回。`job_submit` 本身不写文件。

托管路由产物作业拒绝客户端输出路径,并分配[产物布局](#产物布局)中列出的逐作业
路径。请读取 `job_artifacts` 或 `GET /jobs/<id>/artifacts`,不要假设文件名;
`job_artifact` 返回 UTF-8 文本内容,HTTP 下载端点仍可用。非产物托管路由作业的
`wrote` 路径相对于服务器工作目录或作业文件,因此调用方必须能访问该文件系统。
`POST /layout-feedback` 不接受输出路径,也不写文件。

## 安全默认值与限制

代理层不改变路由默认值:

| 设置 | 默认值 |
|------|--------|
| `angle_restriction` | `45_degree` |
| `via_in_pad`、`via_touching_pad` | `false` |
| `hole_to_hole_clearance_um`、`hole_clearance_um` | `250` |
| `via_dfm_fixed_copper` | `warn` |
| `optimizer_enabled` | `true` |
| `fanout_enabled` | `false` |
| `bga_escape`、`bga_escape_min_pads` | `off`(需显式开启)、`16` |
| `diff_pair_routing`、`diff_pair_meander` | `auto`(仅存在显式 `rurouting-diff-pairs/1` 元数据时) |
| `teardrops_enabled` | `false` |
| `octilinear_style_enabled` | `false` |
| `placement_enabled` | `false` |
| `verify_ses` | `auto` |
| 自适应网格细化 | 最多 2 层更细网格 |
| GPU 混合搜索(`gpu_search_policy`、`gpu_search_enabled`、`gpu_search_min_nodes`、`gpu_search_mode`) | `auto`(`states >= 2.5M` 或 `connections >= 40`)，400000 个节点，`prune` |

`layout_profile`、`/layout-feedback`、`review` 与 `inspect` 的
`layout_score.time_budget_ms` 默认为 `900000`。缺少钻孔数据时在 BoardProfile
硬门槛中报告 `hard_gate_dfm_coverage` 警告(`drc`/route 诊断中为
`via_drill_unknown`);在映射钻孔前,`review.drc_summary.via_dfm_checked` 与
`drc.effective_options.via_dfm_checked` 为 false。提供 `via_drills_um`、
`default_via_drill_um` 或 KiCad 工程/网类钻孔数据即可消除该警告。固定输入
铜只报告、不重写。

BGA 逃逸与差分对:

- `bga_escape=auto`(需显式开启;默认 `off`)是仅基于几何的阶段:当某元件的单层 SMD 焊盘构成带内部
  焊盘的规则晶格时,布线器按外环优先、径向向外放置短引线与过孔,并在
  `routing.bga_escape` 中报告结果(阶段未运行时为 null)。不存在此类几何的板
  行为不变;`on` 对密集焊盘组强制启用该规划器,`off` 禁用它。该阶段不从名称
  推断元件角色,也不是联合 BGA 层/通道逃逸规划器。
- 差分对配对关系绝不从网络名推断。通过 `diff_pairs` 或 `diff_pairs_file`
  (CLI 为 `--diff_pairs`/`--diff_pairs_file`)传入显式 `rurouting-diff-pairs/1`
  文档,格式为 `pairs: [{name?, a, b, gap?, width?, target_skew?}]`,单位微米。
  如果调用方要求差分对布线却没有提供元数据,应索要配对清单与约束,而不是根据
  网络名猜测。`diff_pair_routing` 与 `diff_pair_meander`(均为 `auto`)在
  存在元数据时应用差分对线宽、先导优先排序、跟随网络软引导与较短网络蛇形
  等长;`routing.diff_pairs` 逐对报告长度、等长前后 skew、目标、精确最小间距、
  耦合比例与蛇形状态(无元数据时为 null)。应如实报告残留 skew 或低耦合比例:
  两个网络不是作为一个同步耦合整体布线,且声明间距超过两网之间网类间距、或
  差分对线宽超出网类/板级默认线宽范围时会在布线前被拒绝。

代理指导的默认做法:先 inspect 与布局反馈再布线;用
`layout_score` 判断是否值得改进外部布局;原样传入评审选项;请求显式输出;用时间
预算约束长时间路由;托管路由优先使用 MCP job 工具(非 MCP HTTP 客户端使用仅
接受路由作业的 `/jobs`)获取进度与停止;如实报告 partial、未布通或 DRC 结果。

限制:

- **仅限 DSN 布线。** 不提供原理图采集、原理图生成、文本转 PCB、网表综合或全局
  布局,也不推荐内部布局搜索。布局微调是针对现有布局的可选引擎研发功能,不作为
  review 决策或下一步操作暴露,代理工作流也不需要它。`layout_score` 可能建议改进
  外部输入布局,但代理工作流与布局反馈不改写布局、不移动器件;任何外部布局返工
  都是调用方的动作。
- **评分只是提示,不保证可布通。** BoardProfile 与 `layout_score` 是静态预检
  依据,不是可布通概率保证或不可布通证书。模型刻意保持轻量,使用校准的静态吞吐
  量,可能高估或低估;route 与 DRC 结果才是事实依据。硬门槛不检查平面拓扑、封装
  体禁布区、热/EMI 或制造签核。交叉估算基于直线飞线相交。连通性计数来自路由器
  连接模型,不是布线证明。
- **不保证完成。** 即使建议改进外部布局,高细间距/逃逸风险指导后仍可能留下未
  布通连接;`layout_score` 是估计而非承诺。高静态风险并不等于必然失败:0.4.0
  默认基准以 83/83 布通 `0496`,应把评分当作分诊而非判决。基于几何的 BGA
  逃逸/fanout 覆盖检测到的类 BGA 阵列,但联合 BGA 层/通道规划与所有密集焊盘
  区域并不因该指导而解决;差分对需要显式元数据,只做软耦合与蛇形后处理,而不是
  作为一个同步整体布线;详见[布线器限制](router.zh.md#限制)。
- **路由器 DRC 不是制造签核。** 需在下游 KiCad 或制造流程中确认输出。缺少钻孔
  数据、未检查封装体以及固定输入发现都会限制路由器 DRC 的结论范围。独立 SES
  校验器共享同一套精确 `src/drc.rs` 引擎,检查序列化 SES 与重新加载设计之间的
  往返一致性;它不是第二套 DRC 实现,也不替代外部 KiCad 签核。独立的
  `drc` + `ses`/`ses_text` 没有可比较的内存路由;route 时校验有。仅 `-do` 的
  CLI 路由会静默校验,不改变 SES 字节或纯路由输出/退出状态;
  `verify_ses=false`/`never` 恢复校验前的形状。
- **默认规则约束输出。** 与放宽覆盖相比,45 度规则、过孔 DFM 默认值与固定铜保留
  可能增加线长或留下未布通连接。覆盖是调用方的选择,不是 review 默认值。
- **传输与作业限制。** `POST /jobs` 只接受 `route`;`drc`、`inspect`、
  `layout_profile` 与 `review` 通过 `/mcp` 或 stdio 同步调用。MCP job 工具
  (`job_submit`、`job_status`、`job_stop`、`job_cancel`、`job_artifacts`、
  `job_artifact`)包装同一仅路由作业注册表;`job_submit` 接受 route 参数与
  `artifacts`,artifact job 仍要求内联 `design_text` 与 `artifact_dir`。`/mcp`
  每次请求仍无状态且没有进度流,因此 job 进度通过轮询 `job_status` 获取;产物
  文件会保留在配置的根目录下,直到运维删除。非产物托管路径必须在服务器主机上
  有效。

## 代理技能示例

[.agents/skills/dsn-routing-agent/SKILL.md](../.agents/skills/dsn-routing-agent/SKILL.md)
是一份可直接适配的技能模板,适用于通过 MCP 或托管 HTTP 驱动 rurouting 的代理
运行时。它固化了安全工作流、布局评分与外部布局决策、预算与停止/取消行为、显式
路由产物、MCP job 提交/状态/停止/取消与产物读取、0496 类板指导以及禁止内部
布局搜索的规则。把它当作模板:将说明加载给
代理,指向本地或托管服务器,并保留报告要求。该技能不会启动服务器,也不会绕过
服务器认证;按[使用指南](usage.zh.md)配置服务器。

## 验证

代理契约由 Rust 测试(`cargo test`)覆盖:信封与 schema 检查、BoardProfile/
`layout_score` 行为、本地与托管 `/mcp` 一致性、仅接受路由作业的 `/jobs` 与路由
产物、`/layout-feedback` 的隔离与认证、stdio 与托管 MCP 上的 job 提交/状态/
停止/取消/产物工具(含产物读取与隔离错误),以及本地存在参考数据时的可选
`0496` 参考用例。

本地记录的 `0496` 检查报告高静态风险、默认 900000 ms 预算下 27% 完成评分
(`unlikely`)并建议改进外部布局,且 `review` 返回 `route_with_tuning`;0.4.0
默认基准在默认 harness、CPU 障碍图栅格化下以 83/83 布通 `0496` 且 DRC 干净,
耗时 914.49 s(631.113 mm、90 个过孔、526 条走线;见
[基准与性能](benchmarks.zh.md))。本仓库没有外部评估工具或 Python 运行脚本,
也不维护布局基准表;布线器基准结果见[基准与性能](benchmarks.zh.md)。

在 v0.3.0 基线上,开发期验证还对全部 247 块 D* 板(D2 128、D3-A 99、D3-B 10、
D3-C 10)连同其 KiCad 工程/PCB 补充输入运行了 profile/review:重复调用 0 错误、
0 非确定性;当时仅 `0045` 报告 `fix_layout`,`0496` 为 27%(`unlikely`、
`route_with_tuning`)。后续的精确间距边界修复使 `0045` 唯一的固定输入发现变为
合法,因此本地 `0045` 参考用例现在以 97%(`likely`、优先级 `none`)通过硬门槛。
修复后重跑全部 247 块板:0 错误、0 非确定性;仅 `0045` 发生变化(`fix_layout`
-> `route_with_tuning`,97% `likely`),其余 246 块的决策、评分、DRC 计数与推荐
预算均与 `ecb671a` 一致。这些 profile/review 决策依赖静态模型与默认策略,
0.4.0 的路由/密集总线工作没有改变它们;默认路由输出的变化记录在
[基准与性能](benchmarks.zh.md)中(D3-C 10/10、D3-C* 10/10)。

## 相关页面

- [使用指南](usage.zh.md):安装、输入格式、命令行、MCP 服务与服务器限制。
- [基准与性能](benchmarks.zh.md):布线器测量结果与评分边界说明。
- [布线器架构](router.zh.md):布线算法、DRC 与限制。
- [PCBWorld-Bench 工具](../bench/pcbworld/README.zh.md):基准运行脚本。
