# 项目结构

> [English](structure.md) | 简体中文

仓库从
[rust-agents-template](https://github.com/NIyueeE/rust-agents-template)
脚手架派生,沿用其 lint 策略与发布流水线。

| 路径 | 用途 |
|------|------|
| `src/main.rs` | 二进制入口 |
| `src/lib.rs` | 库入口与模块接线 |
| `src/cli.rs` | 无头 CLI 解析、只读 `profile` 摘要与 DSN → 布线 → SES/DRC 流水线 |
| `src/sexpr.rs` | S-expression 词法与语法解析,包括 `string_quote` 与带引号 UTF-8 字符串(无效字节回退 Latin-1) |
| `src/dsn.rs` | Specctra DSN 读取器:structure、placement(含锁定)、library、network、wiring |
| `src/model.rs` | 板、网络、网类、焊盘、过孔与禁布区模型 |
| `src/connectivity.rs` | 对已有焊盘、走线、过孔和平面的并查集分析 |
| `src/engine.rs` | 共享的布线/DRC 流水线与布线配置 |
| `src/intent.rs` | `routing-intent.json` 侧车解析与角色:pour-deferred 网络与无连接固定物理障碍,以及内置 `__ROUTING_NO_NET_OBSTACLES__` 处理 |
| `src/bga.rs` | 仅基于几何的类 BGA 焊盘阵列检测:规则行列晶格、间距与占用率检查、环号与 `auto`/`on`/`off` 逃逸模式,不做基于名称的推断 |
| `src/diff_pair.rs` | 显式 `rurouting-diff-pairs/1` 元数据解析/校验、板级解析、精确间距与耦合测量,以及通过间距检查的较短网络蛇形等长后处理 |
| `src/profile.rs` | 只读、确定性的 `rurouting-profile/1` BoardProfile:硬门、布线器连接模型连通性、引脚逃逸预检(含可选的 pad-escape 预检)、飞线、密度/逃逸、近似交叉、风险问题,以及与布线逻辑对齐的静态完成概率(`layout_score`) |
| `src/agent.rs` | 共享的 `rurouting-agent/1` 信封、输入/选项摘要、运行 manifest 与 artifact 记录,以及 review 决策与布线计划构造 |
| `src/checkpoint.rs` | 实时最佳快照检查点:原子写出 SES/DRC、JSON sidecar 与间隔节流 |
| `src/dfm.rs` | 共享过孔 DFM 规则:钻孔数据解析、同网 SMD 焊盘约束与钻孔间距 |
| `src/kicad.rs` | `KiCad` JSON 板读取器与 `.kicad_dru`/`.kicad_pro`/`.kicad_pcb` 补充 |
| `src/specctra_rules.rs` | Specctra `.rules` 文件支持 |
| `src/geom.rs` | 整数点/线段/多边形几何与形状距离 |
| `src/grid.rs` | 自适应布线网格、走廊式栅格化与按网类的障碍图 |
| `src/gpu.rs` | `wgpu` 适配器选择、tile/job 编码、调度与障碍图 CPU 回退 |
| `src/gpu.wgsl` | 用于 GPU 障碍图栅格化的精确 64 位 WGSL compute kernel |
| `src/gpu_search.rs` | 默认 auto 闸门的 GPU 混合搜索：精确反向 cost-to-go 场、prune 模式 CPU A* 界（默认）与实验性路径提取、策略/auto 闸门、回退原因、进程级引擎缓存与结构化计数 |
| `src/gpu_search.wgsl` | GPU 反向搜索场的 WGSL compute kernel |
| `src/gcell.rs` | 可选的粗粒度 G-Cell 全局规划器:自适应粗网格、由初始障碍图估计的保守容量、终端/平面映射、确定性 PathFinder 式协商,以及供详细 A* 使用的逐连接软走廊引导 |
| `src/router.rs` | 带角度限制、可达性剪枝、引脚逃逸预检、可配置 pad-escape 降宽、基于几何的 BGA 逃逸/fanout、差分对线宽/耦合引导/蛇形集成、状态循环/停滞早停、优雅停止、pass 级全局最佳快照回调、自适应细网格重试、过孔换层与 DFM、拆线重布、优化器、可选正交/45 度风格清理(覆盖会被序列化的快照)、可选 GPU 混合搜索切换及 rayon 工作线程池的 radix-heap A* 布线 |
| `src/portfolio.rs` | 默认开启的确定性组合竞赛与结构化自动门控:有序变体注册表、顺序探测控制竞赛、基于基线证据的 G-Cell 跳过/放行规则(宽总线、小/难板、焊盘、连接数与时轮门)、按 routed/修复/代价/索引的冠军规则、逐变体 GPU 策略聚合、仅冠军的进度与检查点快照,以及结构化逐变体统计 |
| `src/placement.rs` | 可选的由布线结果引导的布局微调:固定/可移动解析、有界候选移动、合法化检查、探测/完整布线评估、无回退比较、含基线画像与逐 trial 静态差值的试验报告,以及 DSN/KiCad 摆放改写 |
| `src/drc.rs` | 间距与配置的过孔 DFM 检查及 JSON 报告,含焊盘 `component`/`pin` 引用、网类归属,以及新铜/固定输入、同封装/可摆放修复分类 |
| `src/ses.rs` | Specctra SES 写出与读取:布局锁定、resolution 作用域、`library_out` 焊盘栈、带引号名称、protect 标记与物理单位换算 |
| `src/verify.rs` | 独立 SES 校验:重新加载设计、重建布局与固定/布出铜、运行精确 DRC、与内存路由比较并输出 `rurouting-ses-verification/1` 报告 |
| `src/mcp.rs` | MCP 2025-06-18 服务:stdio 与无状态 Streamable HTTP、JSON Schema 工具契约、`route`/`drc`/`inspect`/`layout_profile`/`review`,以及包装仅 route `/jobs` 生命周期与产物的 `job_submit`/`job_status`/`job_stop`/`job_cancel`/`job_artifacts`/`job_artifact` 工具;独立同步 `/layout-feedback` 端点、`/jobs` 准入/进度/取消/优雅停止、检查点及 route artifact 端点 |
| `src/mcp_config.rs` | MCP 服务器启动配置:严格 `rurouting-server/1` 解析、CLI 覆盖、校验、限制与可选托管 `artifact_dir` |
| `tests/cli.rs` | 端到端 CLI 测试,包括布线、只读 `profile` 摘要、布局报告、GPU 选项回退、MCP stdio 与 HTTP |
| `tests/fixtures/` | CLI 测试使用的自建 DSN 夹具,包括用于 BGA 逃逸与显式差分对元数据测试的 `bga_escape.dsn`、`diff_pair.dsn`/`diff_pair.json` |
| `bench/pcbworld/` | PCBWorld-Bench 布线/评分工具(可选布局搜索指标)、论文 reward potential、D* 固定器件数据集准备与 PCBench 轮廓去重辅助脚本 |
| `Cargo.toml` | 清单:严格 `[lints]`、调优后的 release profile、运行时依赖(`radix-heap`、`rayon`、`serde_json`)与默认 `gpu` feature 依赖(`wgpu`、`pollster`)、包元数据 |
| `Cargo.lock` | 入库提交(二进制模板惯例) |
| `rust-toolchain.toml` | `channel = "stable"` + clippy/rustfmt 组件 |
| `justfile` | `just setup`(hook + 工具)/ `fmt` / `test` / `check`(本地 hook)/ `verify`(CI/发布确定性门)/ `build-release` / `image`(静态 musl + GHCR smoke test)/ `deps` / `freshness` / `docs-gate-selfcheck` / `tag-check` / `tag` |
| `deny.toml` | cargo-deny 策略:许可证 / 禁用项 / 通告 / 来源 |
| `githooks/pre-commit` | 快门:fmt、secrets、machete、docs、clippy;仅文档改动走两门路径 |
| `githooks/pre-push` | 重门:audit、deny、test;仅文档推送走文档门;`v*` 标签推送先跑发布审查 |
| `githooks/pre-tag` | 轻量发布审查:标签↔版本、`Cargo.lock`、changelog 形态、干净树 / 标签不存在、人工清单 |
| `githooks/docs-only` | 改动集分类器:全部是文档路径 → 两门路径;CI 调用同一个脚本 |
| `githooks/check-docs` | 文档与代码对齐门:双向命令、lint、recipe、镜像、CI/发布接线 |
| `githooks/check-secrets` | 暂存区密钥扫描,或在 CI 中扫描 commit range |
| `.github/actions/rust-setup/action.yml` | composite setup:Rust 工具链、缓存、cargo 工具、可选 `just` |
| `.github/actions/rust-gates/action.yml` | composite gates:`just verify` / `build-release` / `deps` / `image` |
| `.github/targets.json` | release 与 test-build 的目标矩阵:Linux x86_64/arm64、macOS arm64/x86_64、Windows x86_64 |
| `.github/workflows/ci.yml` | CI:分类;diff 密钥扫描;共享 Rust gates;macOS/Windows 测试;actionlint/shellcheck/check-docs 自测;始终存在的 `full check chain` 门 |
| `.github/workflows/release.yml` | 打 `v*` 标签 → preflight → draft release + 五份归档/校验和 + SBOM + attestations + GHCR 镜像 → 受保护的发布 |
| `.github/workflows/test-build.yml` | 从共享目标配置手动为任意 commit 构建测试产物 |
| `.github/workflows/security.yml` | 每周/手动 `cargo audit` + `cargo deny`;建议性 `cargo outdated` |
| `.github/dependabot.yml` | 每周分组升级 actions + cargo 依赖 |
| `AGENTS.md` | AI 编码代理(以及人类)的守则 |
| `CONTRIBUTING.md` | 贡献指南 |
| `SECURITY.md` | 漏洞报告政策 |
| `LICENSE` | GPL-3.0-only |
| `Containerfile` | scratch 镜像;`BIN` build arg 由 `just image` 传入;包含 `LICENSE` |
| `.dockerignore` | 镜像构建上下文:二进制、`LICENSE` 和 `Containerfile` |
| `tests/check-docs.sh` | 自测:坏掉的文档镜像必须失败 |
| `.editorconfig` | 跨编辑器基础格式约定 |
| `.agents/skills/` | 项目级 skill 根目录:每个 `<name>/SKILL.md`(或 `<name>.md`)会被本仓库会话发现;`dsn-routing-agent/SKILL.md` 演示 agent 工作流 |
| `docs/` | 使用、基准、设计与开发文档 |

延伸阅读:[使用指南](usage.zh.md) · [Agent 工作流](agent.zh.md) · [基准与性能](benchmarks.zh.md) ·
[性能说明](performance-notes.zh.md) · [布线器](router.zh.md) ·
[检查](checks.zh.md) · [Lint 策略](lint-policy.zh.md) · [发布](release.zh.md) ·
[从本模板派生](using-this-template.zh.md)
