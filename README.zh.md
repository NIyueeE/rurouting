# rurouting

> 面向 Specctra DSN 的确定性 Rust PCB 自动布线器。

[![CI](https://github.com/NIyueeE/rurouting/actions/workflows/ci.yml/badge.svg)](https://github.com/NIyueeE/rurouting/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/NIyueeE/rurouting)](https://github.com/NIyueeE/rurouting/releases)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE)

[English](README.md) | [简体中文](README.zh.md)

一个面向 Specctra DSN 接口的无头 PCB 自动布线器。它读取 `.dsn` 设计,建立
板级与规则模型,用确定性的网格迷宫布线器连接网络,检查间距并写出 `.ses`
会话文件。

**PCBWorld-Bench(v0.1.1,本地复现):** D2(128/128)、D3-A(99/99)、D3-B(10/10)全部
100% Clean Pass,且 KiCad DRC 为 0。见[基准结果](#pcbworld-基准)。

仓库从
[rust-agents-template](https://github.com/NIyueeE/rust-agents-template)
脚手架派生,沿用其严格 lint 策略与分层检查流水线:pre-commit、pre-push 与 CI。

## 特性

- 无头 CLI:`rurouting -de design.dsn -do design.ses`;没有 GUI,也没有 REST
  API 服务。MCP 服务支持 stdio 与 HTTP。
- 单个无头 Rust 二进制,不需要 JVM 或 Python 运行时;CLI 与 MCP 服务共用同一
  布线引擎。
- Specctra DSN 读取器:支持 structure、placement、library、network、wiring,
  包括网类、过孔、禁布区、已有铜以及锁定的器件布局。
  它接受 KiCad 导出的带旋转 image pin、带 `-pin` 后缀的引号引脚引用、
  image keepout 与层别名;`.kicad_pcb`/`.kicad_pro` 补充文件会加入铜文字
  keepout 与板级规则中的板边间距。
- 补充输入:Specctra `.rules`、`KiCad` `.kicad_dru`/`.kicad_pro`/
  `.kicad_pcb`,以及作为主输入的 `KiCad` JSON 板。
- 确定性网格迷宫布线:按网类构建障碍图,带有限反向可达性剪枝的单调
  radix-heap A* 搜索、走廊式障碍栅格化、障碍图复用与 rayon 并行工作线程,
  通过过孔换层,`fromto` 与 MST 连接规划,拆线重布,状态循环/轮内停滞提前
  结束,两级自适应细网格细化,路径拉直,以及可选的正交/45 度风格重写。
- 设计规则检查(JSON 报告)与 Specctra SES 写出。
- 可选的 GPU 障碍图栅格化:启用 `gpu` Cargo feature
  (`cargo build --release --features gpu`) 后,通过 `wgpu` 31 与精确 64 位
  WGSL compute 在 Windows/Linux 的 Vulkan/DX12 上执行;没有合适适配器时
  自动回退 CPU/rayon(见
  [GPU 栅格化](docs/router.zh.md#gpu-障碍图栅格化))。
- 最新 stable 工具链:`rust-toolchain.toml` 声明 `channel = "stable"`,
  任何人 clone 后 rustup 都会解析当时的最新 stable 版本,并自带
  `clippy` 与 `rustfmt` 组件。
- 严格 lint:`unsafe_code = "forbid"`,clippy `all` 与 `pedantic` 均为
  `deny`(见 [Lint 策略](docs/lint-policy.zh.md))。
- 分层检查门:pre-commit 运行快检查,pre-push 运行重检查;CI 另外运行 release
  构建、macOS/Windows 测试、镜像 smoke test,以及 workflow/hook lint
  (见 [检查](docs/checks.zh.md))。
- 先审查、再打标签的发布:`just tag` 在本地运行发布审查。推送 `v*` 标签后
  发布 draft release,包含五份归档(Linux x86_64/arm64、macOS
  arm64/x86_64、Windows x86_64)、SHA-256 文件、CycloneDX SBOM、build
  attestations 以及 GHCR 镜像(见 [发布](docs/release.zh.md))。
- Rust 2024 edition。

## 快速开始

```bash
git clone https://github.com/NIyueeE/rurouting.git
cd rurouting

# 每个 clone 一次:激活 hook + 安装缺失工具
just setup   # (或手动:git config core.hooksPath githooks)

# 布线一个夹具,写出 session 和 DRC 报告
cargo run -- -de tests/fixtures/two_pin.dsn \
  -do /tmp/two_pin.ses -drc /tmp/two_pin.drc.json

# 可选:构建带 GPU 障碍图栅格化的版本
cargo build --release --features gpu

# 随时跑完整的本地检查链(pre-commit + pre-push)
just check

# 可选:本地构建并 smoke test GHCR 镜像
# (仅 Linux;需要 musl-tools 和 docker 或 podman)
just image
```

## CLI

```text
rurouting -de <design.dsn> -do <output.ses> [-drc <report.json>] [options]
```

- `-de <file>[+<extra>...]`:主输入为 Specctra `.dsn` 或 `KiCad` `.json` 板,
  可用 `+` 追加 `.rules`、`.kicad_dru`、`.kicad_pro` 与 `.kicad_pcb`。
- `-do <file>`:输出 Specctra SES。
- `-drc <file>`:写出 JSON 间距报告。给出 `-do` 时报告包含新布的铜;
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
- `--router.max_threads <n>`:推测式并行布线线程数;0 使用全部可用核心
  (默认)。
- `--router.autorouter.ignore_net_classes <a,b>`:跳过这些网类的网络。
- `--router.grid_pitch_um <um>`:覆盖自适应网格间距(同时禁用自动细网格重试)。
- `--router.copper_to_edge_clearance_um <um>`:板边间距(默认 250 um)。
- `--router.plane_as_obstacle <true|false>`:把平面作为其他网络的障碍
  (默认 false)。
- `--router.fanout.enabled <true|false>`:为引脚数不少于
  `--router.fanout.min_pins` 的元件预放过孔(默认 false,12)。
- `--router.teardrops.enabled <true|false>`:在焊盘与走线交界添加加宽的
  teardrop 短线段(默认 false)。
- `--router.octilinear_style.enabled <true|false>`:在存在清晰 45 度连接时
  把最终走线重写为经间距检查的正交/45 度线段(默认 false;MCP 为
  `octilinear_style_enabled`;可能略增线长或弯折)。
- `--router.gpu.enabled <true|false>`:在以 `--features gpu` 构建时尝试
  GPU 障碍图栅格化(默认 false;否则回退 CPU)。
- 为兼容性接受 `--gui.enabled=false`、`--api_server.enabled=false` 与
  `--mcp_server.enabled=false`。
- `rurouting mcp`:stdio 按行分隔 JSON-RPC 2.0;`rurouting mcp --http <addr>`
  在 `POST /mcp`(别名 `/v1/mcp`)提供无状态、仅 JSON 的 MCP 2025-06-18
  Streamable HTTP 服务,另有 `/health` 与 `/.well-known/agent.json`。要求
  `Content-Type: application/json`,校验本地回环 `Origin` 与可选的
  `MCP-Protocol-Version`;设置 `RURUTING_MCP_TOKEN` 时要求 Bearer 认证。工具:
  `route`、`drc`、`inspect`,提供 JSON Schema 2020-12 契约与结构化结果。
- `rurouting hello`:镜像 recipe 使用的 smoke test 命令。

架构、算法与当前限制见 [docs/router.zh.md](docs/router.zh.md)。

## 实现状态

已实现:DSN structure/placement/library/network/wiring 解析、网类与间距矩阵
(按项类型与类对)、焊盘与过孔几何、已有走线与平面连通、带单调 radix-heap、
有限反向可达性剪枝、走廊式障碍栅格化、障碍图复用和 rayon 并行建图/搜索
工作线程的网格 A* 布线、过孔换层、`fromto` 与 MST 连接规划、拆线重布、
协商拥塞历史轮、优先网类、确定性搜索步数上限、状态循环/轮内停滞提前结束、
两级自适应细网格细化、布线后优化器、可选的正交/45 度风格重写、锁定布局保留、
确定性推测式多线程、DRC 与 SES 输出、
Specctra `.rules` 与 `KiCad` `.kicad_dru`/`.kicad_pro`/`.kicad_pcb`/JSON
输入、可选的 fanout 与 teardrop 阶段。

已实现:MCP 2025-06-18 服务(stdio 与无状态 Streamable HTTP、经过校验的
JSON-RPC、带 JSON Schema 契约和结构化结果的 `route`/`drc`/`inspect` 工具、
Origin/CORS 校验与可选 Bearer 认证),以及可选、按 feature 开关的
`wgpu`/WGSL GPU 障碍图栅格化与 CPU 回退。

尚未实现:GUI 与 REST API、几何推挤式 shove、初始 `.ses` 会话输入,以及完整的
`KiCad` 热焊盘/反焊盘/拓扑建模。

## PCBWorld 基准

这里保留了覆盖 PCBWorld-Bench 全部三个官方 split 的本地运行:D2(128 个合成
2 层板,官方 `generate_2layer_v2` 任务参数,seed 9999)、D3-A(全部 99 个小型
真实 `PCBench` 板)和 D3-B(全部 10 个中型真实 `PCBench` 板)。数据由官方链路
生成或预处理;D3-A 中有 3 个板的 `Edge.Cuts` 含重复线段,使用
`bench/pcbworld/` 的辅助脚本去重后通过预处理(stock KiCad 9.0.2 会以
`invalid_outline` 拒绝它们,官方 9.0.8 Engine 包含这 3 个板)。每个板都用匹配
的无走线 `.kicad_pcb` 与 `.kicad_pro` 补充文件从 DSN 布线,采用默认配置
(优化器、四轮协商、自动网格细化、20 个逻辑 CPU、正交/45 度风格关闭),再用
PCBWorld 的 `ses_to_kicadpcb.py` 转回 KiCad 板,并用 stock KiCad 9.0.2 评分。
Clean Pass 表示所有连接布通且无 error 级 DRC 违规;Routability 为已布通必需
连接比例。Potential gain 按论文时期的 `drc_dense_promoted` 奖励,由
`bench/pcbworld/score.py` 的独立等效评分器计算(官方公式、stock KiCad DRC,
不构建 PCBWorld Engine)。

| Split | 板数 | Clean Pass | DRC 错误 | Routability | Pot. | 平均线长 | 平均过孔 | 平均时间 |
|-------|------|------------|----------|-------------|------|----------|----------|----------|
| D2,合成 | 128 | 128/128 (100%) | 0 | 1.00 | 17.25 | 325.0 mm | 3.70 | 1.09 s |
| D3-A,真实 | 99 | 99/99 (100%) | 0 | 1.00 | 23.73 | 116.5 mm | 3.05 | 0.52 s |
| D3-B,真实 | 10 | 10/10 (100%) | 0 | 1.00 | 66.05 | 418.2 mm | 17.6 | 2.72 s |

全部 237 个板的所有连接都已布通,且 error 级 KiCad DRC 违规为 0。复现工具与
精确命令见 [`bench/pcbworld/README.zh.md`](bench/pcbworld/README.zh.md)。

下面的已发表 peer 行取自 PCBWorld v1.2.2 / arXiv:2607.05915 Table 3
(未在本地重跑);每个单元格为 D2、D3-A、D3-B 三列对应的
`CP / Pot. / Rout. / Time (s)`。本地行是 v0.1.1 发布,使用论文奖励,不是
官方排行榜提交。本地时间是 20 逻辑 CPU 容器上的进程墙钟时间,不能与论文的
引擎/硬件环境直接比较。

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
| **rurouting v0.1.1(本地)** | **1.00 / 17.25 / 1.00 / 1.09** | **1.00 / 23.73 / 1.00 / 0.52** | **1.00 / 66.05 / 1.00 / 2.72** |

在这次本地复现中,v0.1.1 的 Clean Pass 与 Potential gain 在每个 split 上
都达到或超过已发表最佳值。D2 耗时仍慢于最快的已发表 D2 基线,不同实现的本地
耗时不能直接横向比较。

## 文档

| 文档 | 内容 |
|------|------|
| [docs/router.zh.md](docs/router.zh.md) | 流水线、算法、CLI、性能与限制 |
| [docs/using-this-template.zh.md](docs/using-this-template.zh.md) | 从本模板派生新项目:改名清单 |
| [docs/checks.zh.md](docs/checks.zh.md) | 检查门、仅文档路径、分层 hook、CI |
| [docs/lint-policy.zh.md](docs/lint-policy.zh.md) | 每条 lint 与级别、放行规则 |
| [docs/release.zh.md](docs/release.zh.md) | 标签审查,以及归档、校验和与 GHCR 镜像 |
| [docs/structure.zh.md](docs/structure.zh.md) | 仓库里每个文件的用途 |
| [HANDOFF.md](HANDOFF.md) | 交接文档:当前工作状态、决策与开放事项 |
| [CONTRIBUTING.md](CONTRIBUTING.md) | 如何参与贡献 |
| [SECURITY.md](SECURITY.md) | 漏洞报告 |
| [AGENTS.md](AGENTS.md) | AI 编码代理(以及人类)的守则 |

`docs/` 下每个页面都有对应的 English 版本(同目录下去掉 `.zh` 后缀),
README 也是中英成对;仓库元文件(`AGENTS.md`、`HANDOFF.md`、`CONTRIBUTING.md`、
`SECURITY.md`、`CHANGELOG.md`)只提供英文。

## 参与贡献

欢迎提交 PR,参见 [CONTRIBUTING.md](CONTRIBUTING.md)。

## 致谢

[Freerouting](https://github.com/freerouting/freerouting)(GPLv3)是
DSN/SES 流水线、板级与规则模型以及布线阶段的参考实现。本仓库包含独立的
Rust 实现,未内置 Freerouting 源码或测试夹具。

## 许可证

基于 MIT OR Apache-2.0 许可证分发,详情见 [`LICENSE`](LICENSE)。

© 2026 NIyueeE (100502009+NIyueeE@users.noreply.github.com)
