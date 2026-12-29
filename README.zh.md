# rurouting

> 面向 Specctra DSN 的确定性 Rust PCB 自动布线器。

[![CI](https://github.com/NIyueeE/rurouting/actions/workflows/ci.yml/badge.svg)](https://github.com/NIyueeE/rurouting/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/NIyueeE/rurouting)](https://github.com/NIyueeE/rurouting/releases)
[![License](https://img.shields.io/badge/license-GPL--3.0--only-blue.svg)](LICENSE)

[English](README.md) | [简体中文](README.zh.md)

一个面向 Specctra DSN 接口的无头 PCB 自动布线器。它读取 `.dsn` 设计,建立
板级与规则模型,用确定性的网格迷宫布线器连接网络,检查间距并写出 `.ses`
会话文件。

**PCBWorld-Bench(本地,issue #40-#42 之后的未发布 main):** D2 128/128、
D3-A 99/99、D3-B 10/10 Clean Pass,全部 237 个板的 error 级 KiCad DRC 记录
为 0;固定 10 板 `hard.test` 子集 D3-C 为 9/10,与本地参考布局和自报的
TraceMaker 90% 结果持平,高于 fluxpcb 80%、论文时期的 PCBRouteAgent 4/10 与
Freerouting 3/10。D3-C 唯一未通过的是 `0496`(77/83 条连接,无非连通性 DRC
错误)。被困焊盘的 D3-A 板通过自动焊盘逃逸降宽回退布通,未启用盘内过孔。
四个 split 结果、D3-C 逐板拆分、带协议标注的汇总对照与边界说明见
[基准与性能](docs/benchmarks.zh.md)。
固定关键器件后的 D2*/D3-A*/D3-B*/D3-C* 布局搜索验证也记录在该页
(D2* 128/128、D3-A* 99/99、D3-B* 10/10、D3-C* 9/10;固定器件从未移动)。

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
  `route`、`drc`、`inspect` 三个工具,并支持有界作业配置、服务器共享资源
  限制、部分结果时间预算、带输出保存的优雅停止、原子实时最佳检查点以及
  协作式进度/取消(HTTP 使用异步 `/jobs`);`drc` 返回输入诊断、固定铜计数
  与 DRC 有效范围,并把固定输入的过孔 DFM 发现与阻塞的新布铜违规分开报告。
- GPU 障碍图栅格化默认由 `gpu` Cargo feature 启用;没有受支持的适配器时
  自动回退 CPU。
- 路由策略可通过 CLI、MCP 与 `rurouting-job/1` 配置:轮/pass 保护条件、
  成本模型、优化器、自适应网格/细化、fanout 与泪滴几何、octilinear 清理、
  角度限制、过孔 DFM 与钻孔映射、GPU 适配器/后端/上限,以及服务器作业保留
  限制,并提供结构化诊断。
- 可选的由布线结果引导的布局微调搜索:在现有布局附近做有界小范围移动
  (默认仅平移,旋转需显式开启)。锁定与用户指定固定器件绝不移动,大器件默认
  受保护;只有完整布线结果改善时才采用新布局;搜索输出试验报告与调整后的
  DSN/PCB 副本。该功能默认关闭,CLI 与 MCP 均可用。

## 快速开始

```bash
git clone https://github.com/NIyueeE/rurouting.git
cd rurouting
cargo build --release
./target/release/rurouting -de tests/fixtures/two_pin.dsn \
  -do /tmp/two_pin.ses -drc /tmp/two_pin.drc.json
```

预编译归档见 [Releases](https://github.com/NIyueeE/rurouting/releases)。
完整 CLI、输入格式与 MCP 说明见[使用指南](docs/usage.zh.md)。

## 文档

### 使用

- [使用指南](docs/usage.zh.md):安装、输入格式、命令行、MCP 服务与当前范围。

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

- [HANDOFF.md](HANDOFF.md):下一会话需要的当前状态与开放事项。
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
