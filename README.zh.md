# rurouting

> 面向 Specctra DSN 的确定性 Rust PCB 自动布线器。

[![CI](https://github.com/NIyueeE/rurouting/actions/workflows/ci.yml/badge.svg)](https://github.com/NIyueeE/rurouting/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/NIyueeE/rurouting)](https://github.com/NIyueeE/rurouting/releases)
[![License](https://img.shields.io/badge/license-GPL--3.0--only-blue.svg)](LICENSE)

[English](README.md) | [简体中文](README.zh.md)

一个面向 Specctra DSN 接口的无头 PCB 自动布线器。它读取 `.dsn` 设计,建立
板级与规则模型,用确定性的网格迷宫布线器连接网络,检查间距并写出 `.ses`
会话文件。MCP 服务还提供 DSN 布线代理工作流:带路由器对齐布局完成概率的只读
板级画像、布线评审决策、确定性运行 manifest、独立的同步布局反馈端点,以及
托管路由作业/产物。代理产品只覆盖 DSN 布线,不生成原理图、不从文本合成板级
设计、不执行全局布局,也不执行内部布局搜索。

**PCBWorld-Bench(本地,当前 v0.4.0 代码库;v0.2.5/v0.3.0 基线表保留在基准说明中):**
D2 128/128、D3-A 99/99、D3-B 10/10、D3-C 10/10 Clean Pass,全部 247 个板的
error 级 KiCad DRC 记录为 0;高于本地参考布局(D3-C 9/10)、自报的
TraceMaker 90% 结果、fluxpcb 80%,以及论文时期的 PCBRouteAgent 4/10 与
Freerouting 3/10。D3-C 最后一个缺口 `0496` 在密集总线车道规划把四条面向行的
back 连接打包为嵌套扇出后布通 83/83 条连接,没有非连通性 DRC 错误;扇出把
封装旁的走廊让了出来,受保护恢复随后补上 `/P3`、`/Net-(C1-Pad1)` 与被挤开的
`/Net-(P4-Pad1)`。被困焊盘的 D3-A 板通过自动焊盘逃逸降宽回退布通,
未启用盘内过孔。
四个 split 结果、D3-C 逐板拆分、带协议标注的汇总对照与边界说明见
[基准与性能](docs/benchmarks.zh.md)。
固定关键器件后的 D2*/D3-A*/D3-B*/D3-C* 布局搜索验证也记录在该页
(D2* 128/128、D3-A* 99/99、D3-B* 10/10、D3-C* 10/10;固定器件从未移动)。

## 特性

- 单个无头 Rust 二进制。CLI 与 MCP 服务共用同一引擎,不需要 JVM 或 Python
  运行时。
- 读取 Specctra DSN 与 KiCad/EasyEDA 导出,支持网类、过孔、禁布区、平面、
  锁定布局、KiCad 9 补充规则,以及用于无 net EasyEDA 禁布区/布线的可选
  固定铜网表。
- 确定性网格迷宫布线器,包含迭代拆线、自动细网格细化(默认两层)、可选优化器
  与可选 octilinear 清理,并默认执行 45 度角度规则、过孔 DFM 检查(过孔入盘、
  接触焊盘与钻孔间距)以及 completed 布线仍有未布通连接时的自动焊盘逃逸降宽
  重试。
- 写出 Specctra SES 与 JSON DRC 报告,并通过 stdio 或 HTTP 的 MCP 服务提供
  `route`、`drc`、`inspect`、`layout_profile`、`review` 与 job 工具
  (`job_submit`、`job_status`、`job_stop`、`job_cancel`、`job_artifacts`、
  `job_artifact`),支持
  有界作业配置、服务器共享资源限制、部分结果时间预算、带输出保存的优雅
  停止、原子实时最佳检查点以及协作式进度/取消(HTTP 使用异步路由作业 `/jobs`);
  `drc` 返回输入诊断、固定铜计数与 DRC 有效范围,并把固定输入的过孔 DFM
  发现与阻塞的新布铜违规分开报告。
- 默认开启的独立 SES 校验:布线路由后重新读取序列化后的 SES(`--verify_ses auto`),
  重新加载原始设计,重建布局与固定/布出铜,再次运行精确 DRC 并与内存路由比较。
  仅 `-do` 时静默校验且只在未通过校验时失败;`-drc`/`--ses_report` 报告并以
  干净 DRC 为门禁;`--verify_ses false` 关闭校验,`--ses` 可在不布线时校验已有
  会话。MCP `route` 默认校验(接受 `verify_ses`/`ses_verification_output`),
  `drc` 接受 `ses`/`ses_text`;报告使用 `rurouting-ses-verification/1`,校验
  从不改变布线结果或写出的 SES 字节。
- DSN 布线代理工作流:只读 `rurouting-profile/1` BoardProfile
  (`inspect.layout`、`layout_profile`)与 `rurouting-layout-score/1` 完成概率
  分诊(`layout_score`)、带推荐路由选项/预算/下一步操作的 review 决策、共享
  `rurouting-agent/1` 信封与含输入/选项/内容摘要的确定性
  `rurouting-manifest/1`、显式输出路径、独立的同步认证 `POST /layout-feedback`
  端点,以及仅接受路由作业的托管作业与 `route.ses`/`route.drc.json`/
  `manifest.json` 产物,并通过 MCP job 生命周期与产物工具暴露,以及只读的
  `rurouting profile` CLI 画像与评分摘要。
  代理产品不提供原理图生成、文本转 PCB、内部布局搜索或布局改写;见
  [代理布线指南](docs/agent.zh.md)。
- GPU 障碍图栅格化由 `gpu` Cargo feature 提供,默认使用 auto 建图策略:
  早期建图留在 CPU,只有后续重建位于尺寸窗口内时才尝试 GPU;没有受支持的
  适配器时自动回退 CPU。GPU 混合搜索也通过 `--router.gpu.search_policy=auto`
  默认启用:只对网格层单元数至少 2,500,000 或连接数至少 40 的板计算精确 A*
  cost-to-go 场,在初始化引擎前跳过小板。`always`/`off` 可覆盖策略,旧
  `--router.gpu.search_enabled` 开关保留显式 true/false 的语义;默认 `prune`
  模式保持 CPU 路径,`path` 提取为实验性,回退为 CPU。
  (`--router.gpu.search_enabled`)还可在 CPU 前缀之后为长搜索计算精确的 A*
  cost-to-go 场;默认 `prune` 模式保持 CPU 路径,`path` 提取为实验性,回退为
  CPU;该功能默认关闭。
- 确定性顺序组合竞赛默认以自动模式开启(`--router.portfolio.enabled` 默认
  true;`--router.portfolio.auto` 默认 true):baseline 始终先运行,G-Cell 候选
  只在结构上困难的板上运行,因此 G-Cell 未严格胜出时布线输出保持与 baseline
  等价。always 模式(`portfolio_auto=false`)运行每个选中变体;见
  [布线器架构](docs/router.zh.md)与[基准与性能](docs/benchmarks.zh.md)。
- 其他可选引擎阶段(全部默认关闭):粗粒度 G-Cell 走廊引导
  (`--router.gcell.enabled`)、多引脚网络的铜单元中途接入
  (`--router.attach.copper`)、仅用于软/拆线搜索的近似 PathFinder 风格当前
  拥塞代价(`--router.autorouter.present_congestion`,实验性,不建议用于密集
  总线板)。
- 路由策略可通过 CLI、MCP 与 `rurouting-job/1` 配置:轮/pass 保护条件、
  成本模型、优化器、自适应网格/细化、fanout 与泪滴几何、octilinear 清理、
  角度限制、过孔 DFM 与钻孔映射、GPU 策略/适配器/后端/上限,以及服务器作业
  保留限制,并提供结构化诊断。
- 基于几何的 BGA 逃逸/fanout(`--router.bga_escape`,需显式开启,默认 `off`):仅根据
  焊盘几何识别单层 SMD 的类 BGA 阵列,并按外环优先、径向向外放置短引线与过孔。
  显式 `rurouting-diff-pairs/1` 元数据(`--diff_pairs` 或 MCP
  `diff_pairs`/`diff_pairs_file`;绝不从网络名推断配对关系)可启用差分对
  线宽、先导网络优先排序、跟随网络的软耦合引导,以及较短网络的蛇形等长后处理,
  并在 `routing.diff_pairs` 中报告每对的 skew、精确间距与耦合比例。
- 可选的由布线结果引导的布局微调搜索:在现有布局附近做有界小范围移动
  (默认仅平移,旋转需显式开启)。它是引擎研发选项,不属于代理工作流。锁定与
  用户指定固定器件绝不移动,大器件默认受保护;只有完整布线结果改善时才采用
  新布局;搜索输出试验报告与调整后的 DSN/PCB 副本。该功能默认关闭,CLI 与
  MCP 均可用。

## 快速开始

```bash
git clone https://github.com/NIyueeE/rurouting.git
cd rurouting
cargo build --release
./target/release/rurouting -de tests/fixtures/two_pin.dsn \
  -do /tmp/two_pin.ses -drc /tmp/two_pin.drc.json
```

预编译归档见 [Releases](https://github.com/NIyueeE/rurouting/releases)。
完整 CLI、输入格式与 MCP 说明见[使用指南](docs/usage.zh.md);代理工作流见
[代理布线指南](docs/agent.zh.md)。

## 文档

### 使用

- [使用指南](docs/usage.zh.md):安装、输入格式、命令行、MCP 服务与当前范围。
- [代理布线指南](docs/agent.zh.md):DSN 布线代理工作流、BoardProfile 与
  `layout_score`、布局反馈、review 决策、共享 `rurouting-agent/1` 契约、
  本地/托管一致性、路由作业/产物、MCP job 生命周期工具与示例技能。

### 评估

- [基准与性能](docs/benchmarks.zh.md):PCBWorld-Bench 结果、已发表 peer 对照、
  本地夹具数据、评分方法与数据准备。
- [PCBWorld-Bench 工具](bench/pcbworld/README.zh.md):可运行的基准命令与输出
  目录结构。

### 设计

- [布线器架构](docs/router.zh.md):流水线、布线算法、GPU 障碍图栅格化、
  DRC、SES 输出、先前工作与限制。
- [性能说明](docs/performance-notes.zh.md):为什么本地基准能完成;输入兼容、
  网格分辨率、协商机制与评分公式之间的相互作用。

### 开发

- [检查](docs/checks.zh.md):hook、CI、测试覆盖和仅文档路径。
- [Lint 策略](docs/lint-policy.zh.md):lint 级别与放行规则。
- [发布](docs/release.zh.md):标签审查、归档、SBOM 与 GHCR 镜像。
- [项目结构](docs/structure.zh.md):仓库里每个文件的用途。
- [从本模板派生](docs/using-this-template.zh.md):派生项目的改名清单。

### 项目记录

- [HANDOFF.md](HANDOFF.md):下一会话需要的当前状态、决策与暂缓事项。
- [CHANGELOG.md](CHANGELOG.md):按版本记录的用户可见改动。
- [CONTRIBUTING.md](CONTRIBUTING.md):贡献流程。
- [SECURITY.md](SECURITY.md):漏洞报告。
- [AGENTS.md](AGENTS.md):AI 代理与人类贡献者的仓库守则。

`docs/` 下每个页面都有对应的 `*.zh.md` 简体中文版本,README 也是中英成对。
仓库元文件(`AGENTS.md`、`HANDOFF.md`、`CONTRIBUTING.md`、`SECURITY.md`、
`CHANGELOG.md`)只提供英文。

## 参与贡献

欢迎提交 PR,参见 [CONTRIBUTING.md](CONTRIBUTING.md)。

## 致谢

[Freerouting](https://github.com/freerouting/freerouting)(GPLv3)是
DSN/SES 流水线、板级与规则模型以及布线阶段的参考实现。本仓库包含独立的
Rust 实现,未内置 Freerouting 源码或测试夹具。设计还参考了
[KiCadRoutingTools](https://github.com/drandyhaas/KiCadRoutingTools) 与
[OrthoRoute](https://github.com/bbenchoff/OrthoRoute) 的思路;这两个项目的
代码都没有内置。

## 许可证

rurouting 使用 GPL-3.0-only 许可证。完整文本见 [LICENSE](LICENSE)。
截至 v0.1.1 的已发布版本仍以 MIT OR Apache-2.0 提供。

© 2026 NIyueeE (100502009+NIyueeE@users.noreply.github.com)
