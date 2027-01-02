# 布线器架构

> English | [简体中文](router.zh.md)

`rurouting` 是一个无头 Specctra DSN 自动布线器。它沿用 Freerouting 的流水线
(`DSN -> 板级与规则模型 -> 自动布线 -> DRC -> SES`),同时让实现保持精简、
确定性,并且不包含 GUI 或服务端代码。

安装、输入格式、命令行与 MCP 服务见[使用指南](usage.zh.md);基准结果与本地
性能数据见[基准与性能](benchmarks.zh.md)。

## 流水线

1. `src/sexpr.rs` 对 S-expression 语法做词法解析,包括 DSN 的
   `string_quote` 设置。带引号字符串保留其 UTF-8 字节(仅对无效字节序列回退
   Latin-1),与不带引号原子和 SES 写出器一致,因此带引号的非 ASCII 名称可原样
   往返。
2. `src/dsn.rs` 把解析出的作用域转成 `src/model.rs` 中的板级模型:层、
   板框、焊盘、网络、网类、过孔、禁布区、平面和已有布线。
3. `src/grid.rs` 为每个网类构建一张带间距的障碍图;启用 `gpu` feature 时
   由 `src/gpu.rs`/`src/gpu.wgsl` 在 GPU 上栅格化(默认构建已启用,且要求
   存在合适适配器),否则回退 CPU;`src/dfm.rs` 向布线器与 DRC 共享解析后的
   过孔钻孔与焊盘/钻孔规则。
4. `src/router.rs` 把网络拆成两引脚连接,用 A* 布线,并支持过孔、拆线重布
   和路径拉直;`src/portfolio.rs` 中的可选驱动可以围绕该流水线顺序竞赛一组
   固定选项变体。`src/bga.rs` 仅根据焊盘几何识别类 BGA 阵列供逃逸/fanout
   阶段使用;`src/diff_pair.rs` 解析显式 `rurouting-diff-pairs/1` 元数据,
   对照板子校验、测量差分对间距/耦合,并执行合法蛇形等长后处理。
5. `src/placement.rs` 可选地在最终布线前,以布线结果引导的小范围移动微调
   现有布局。
6. `src/drc.rs` 在每一层上用扫描线检查间距。
7. `src/ses.rs` 写出布线后的会话文件。

`src/intent.rs` 解析可选的 `routing-intent.json` 侧车文件(模式
`easyeda-routing-intent/1`):`pourNets` 是延迟到铺铜的网络,
`fixedObstacleNets` 是无连接目标的固定物理障碍。两者都从自动布线目标与
`unrouted` 结果中移除,但焊盘仍留在每张障碍图与真实 DRC 中。哨兵网络
`__ROUTING_NO_NET_OBSTACLES__` 始终按固定障碍处理。

坐标使用精确整数:DSN 坐标乘以文件 resolution,例如
`(resolution um 10)` 下的坐标 `100` 变成 `1000` 个板级单位。
`src/geom.rs` 用整数运算处理点、线段、多边形和形状距离。

## 布线算法

连接来自显式的 `fromto` 对;没有 `fromto` 时,对网络的焊盘做最小生成树。
每个网络的并查集会合并焊盘、已有走线、已有过孔和平面,从而跳过已经连通的
连接。对于带平面的网络,未接触平面的连通分量会被布线到平面;`(type ...)`
不是 `signal` 的层只用于过孔落点,不做水平走线。

`routing-intent.json`(`pourNets`、`fixedObstacleNets`)与
`ignore_net_classes` 都会把这些网络从连接列表中移除,因此它们不会出现在
`routing.unrouted` 或失败连接结果中;但它们不会被移出障碍图:其铜仍阻挡异网
走线并参与 DRC。

`src/grid.rs` 为每个网类栅格化板边、禁布区、焊盘、已有走线、已有过孔和
板框。单元存 `0`(空闲)、`1 + net`(已知网络的铜)或硬障碍标记。板边间距
单元绝不会被焊盘变为可通行:焊盘 halo 若触及板边间距带,会把这些单元提升为
硬障碍,因此即使焊盘本身落在带内,新铜也不能穿过板边间距带。已落在带内的
引脚在输入修复前保持不可达(或该连接保持未布通);真正的铜冲突同样不能被
覆盖。障碍膨胀量为 `clearance + trace_width / 2`;禁布区、既有铜、平面与
板边会额外增加一个网格步长,以覆盖两个单元中心之间的线段;中心已被异网焊盘
整步长 halo 覆盖的焊盘只增加半个网格步长,其余焊盘仍用整步长。在粗化网格上,
整步长的焊盘余量会封死细间距焊盘排沿长轴方向的合法逃逸走廊,
使相邻 halo 相遇处的焊盘自身单元变成硬障碍;对角步进仍由侧向单元可通行性
检查保护。路径形状按行扫描每个线段周围走廊中的单元,而不是整个包围盒;
存在多个网类和工作线程时,每类障碍图在线程池上并行构建。

硬搜索开始前,连接的源/目标引脚单元会过滤为对该网络可通行的单元。因此,
如果某个焊盘的全部引脚单元都落在异网间距 halo 内,该连接会保持未布通
(或稍后由焊盘逃逸降宽恢复),而不是在非法单元上起线或收线。用于拆线探测的
软搜索仍从全部引脚单元探索;最终铜线都会重新经过可通行单元检查。
换层过孔只在目标层的走线图在该单元可通行时才允许使用,因此从过孔离开的
走线不会起始于比走线自身间距更小的焊盘 halo 内。

同一批障碍图与可通行引脚过滤还驱动引脚逃逸预检(画像与路由结果中的
`pin_escape`)。它统计在所选网类线宽、间距与网格间距下源或目标引脚没有可
通行单元的连接,按网类与组件分组并给出少量示例。这些连接在布线开始前就
无法在该网格上启动:更多搜索时间也无法启动它们,因此会与路由器只是未能布通
的可布连接分开报告。细网格细化与焊盘逃逸降宽仍可能让部分引脚单元变为可
通行;画像摘要基于规划网格计算,而路由结果摘要基于产出该路由的网格计算。
摘要列出不同的 `unreachable_pin_refs`;配置 `pad_escape_width_um` 时,画像
还会在该降宽类宽度下重新运行可通行引脚过滤,报告 `pad_escape` 计数与
`recoverable_connections`。

A* 搜索默认使用八个网格方向(`angle_restriction: 45_degree`),对每个过孔
定义覆盖的可达层做换层,使用八方向启发式与过孔代价。`angle_restriction`
在构造与优化路径时即生效:`90_degree` 在正向与反向搜索中过滤对角移动并使用
轴对齐路径简化,`45_degree` 使用正交/45 度简化,`any_angle` 保留任意角度
视线捷径路径。不符合当前规则的固定输入走线会被计数并报告为
`fixed_non_octilinear_copper`,但绝不会重写。开放集是复用的单调 `radix heap`,键为打包的
64 位 `(f, g)`;一致的八方向启发式和非负边/历史代价保证键单调。每个状态的
generation 与 g 打包进一个 `u64`,另加父指针数组,这些缓冲区在连接之间复用。
过孔链接按过孔定义分组,使每个单元上的每个定义只检查一次可通行性;相同键的
堆元素按插入顺序弹出。每次搜索统计出堆状态数,并在达到
`--router.autorouter.max_steps` 时停止(默认 10,000,000;`0` 表示不限)。
布线器是确定性的:网络和引脚排序,并行批次按连接序号合并。

过孔按网类选择:如果网类声明了 `(circuit (use_via ...))` 且该过孔跨越换层,
就使用它;没有网类选择时回退到第一个跨越层对的过孔定义。DSN 中带
`(type protect)` 的已有铜在布线和 SES 输出中保留该标记;新布出的铜不带。

可选的固定铜网表(`fixed_copper_nets` / `fixed_copper_map`)在构建障碍图
之前解析无 net 的固定铜。匹配的带宽 `keepout` 路径会从禁布处理中移除,
并在其每一层变成受保护的带 net 走线;匹配的具名无 net `wire`/`via`
条目会获得目标 net 与 protect 标记。映射按结构名匹配,未映射的 keepout
保持不变。未知键、目标 net 缺失、非带宽 keepout、与已有命名布线冲突以及
一个键匹配多个条目都会产生显式诊断与逐 net 转换计数,不会静默改写归属。
EasyEDA 风格的 `(grid ...)` 结构作用域没有几何信息,会被忽略且不产生警告。

过孔 DFM 应用到同一批障碍图。`via_in_pad: false`(默认)时,中心落在同网
SMD 焊盘内的单元对过孔封闭;`via_touching_pad: false` 时,过孔铜也不得接触
同网 SMD 焊盘铜。钻孔直径已知时,每个已有或新布过孔都会标记一个钻孔禁入区,
其半径为已有钻孔半径加 `hole_to_hole_clearance_um` 再加最大候选钻孔半径,
因此同网过孔也不能堆叠或重叠。候选路径还会两两检查路径内钻孔间距。钻孔数据
来自显式 `via_drills_um` padstack 映射、`default_via_drill_um`、KiCad JSON
过孔的 `drill` 或 KiCad 工程网类的 `via_drill`;DSN padstack 通常没有钻孔
数据,此时报告 `via_drill_unknown` 且 `via_dfm_checked: false`。DRC 对固定
输入过孔也应用相同的 DFM 规则。完全位于固定输入铜中的发现由
`via_dfm_fixed_copper`(默认 `warn`)与新布铜发现分离:它们进入
`fixed_input_violations` 且不阻挡布线成功;`error` 仍将其放入
`violations`,`ignore` 则省略。任何涉及新布铜的组合都保持为阻塞的
`violations`。

每次搜索前(平面目标搜索除外),会从目标状态出发运行一次有界反向可达性 BFS,
并镜像正向搜索的正交、对角侧边和过孔可通行规则。如果目标连通分量耗尽仍未
到达任一源状态,搜索直接在出堆任何 A* 状态前返回 `None`;如果达到 100000 个
单元的预算,就假定目标可能可达并回退 A*。因此它不会剪掉超预算或平面目标
搜索;目标连通分量在预算内的不可达目标会在 A* 扩展开放分量之前被拒绝,
困住的焊盘与禁布区死角只需数百次单元访问就会失败,而不是数百万次 A* 扩展。
由于预检只拒绝本来就会失败的搜索,它从不改变已布通路径。

连接失败时会退回“软搜索”:允许以高代价穿过其他网络。布线器随后尝试多个
拆线邻域:软路径穿过的网络,以及走线最接近失败引脚的连接。对每个候选,它
先移除这些走线,优先布通失败连接,再恢复被拆走的连接;只有全部连接都布通
才提交该尝试,否则尝试下一个邻域。`--router.autorouter.max_passes` 限制
单个协商轮内的轮数。布出的路径会按当前角度规则在障碍图上做视线拉直,然后
移除共线点。

多引脚网络按铜线分组上的最小生成树拆解。此类网络的连接在主导通轮中布线时,
A* 源集合还会加入同一网络里已经通过已提交走线与连接 `from` 引脚连通的
所有引脚焊盘,使分支就近接到已连通的引脚焊盘,而不必总是回到 MST 父焊盘。
每条走线记录其铜线真实起始引脚,连通分量跟踪使用这个真实端点,因此后续拆线
或优化器重布不会把分支悬在已移除的铜线上。该扩展对受引导的密集总线连接、
交叉数至少 8 条的交叉密集总线板(此时通道由结构化车道规划器负责),以及
末段窗口与密集总线修复都跳过——这些修复保持已验证的引脚对引脚布线。两引脚
网络、显式 `fromto` 对和平面目标保持不变。

默认情况下该扩展只使用引脚焊盘。可选 `copper_attach`
(`--router.attach.copper`)还会把连通分量内已布同网走线铜与过孔形状中的
可通行网格单元加入 A* 源集合。锚点仍是所属走线已经位于连通分量中的端点
引脚,每条接入走线记录父走线序号与接入单元。依赖跟踪据此保持铜线连通:拆线
会扩展到全部传递铜依赖,末段窗口修复会把依赖纳入窗口,优化器会跳过拥有铜
接入子走线的走线(接受候选时还会再次检查,因为子走线可能在 pass 中途接入)。
`octilinear_style` 清理会跳过父走线,缩颈恢复不使用铜接入,存在任意
`bus_group` 或 `bus_crossing` 链路的板保持只用焊盘接入,以免影响密集总线
车道规划与窗口。最终出口检查会在父铜不再覆盖接入单元时丢弃该分支,而不是
输出悬空铜。可选功能的测量见[基准与性能](benchmarks.zh.md)。

首轮开始前,连接先按优先网类排序,再按是否连接密集元件(至少 8 个唯一引脚)
排序,最后按两引脚直接距离排序。带有规划层偏好的连接(下文所述密集总线
连接)先于其他密集元件连接布出,让总线在本地电源与信号短连线占满之前先
拿到自己的通道。连接密集元件的走线因此会先于无关的点对点
网络布出,不会让长绕行先占掉它们的逃逸与总线通道。一轮结束后仍有未布通
连接时,布线器会沿每个失败连接两引脚之间的曼哈顿走廊向网格单元累加整数
历史代价,并用全新的障碍图开始下一轮。下一轮会把失败连接排在前面,优先
网类仍排在普通网类之前,其后按失败次数、两引脚直接距离和序号排序。A* 步进代价包含进入单元的历史代价,因此后续布线会
尽量避开反复争用的走廊。布线器保留布通连接数最多的一轮;连续没有提升的轮数达到
`--router.autorouter.stagnation_round_limit` 时会提前停止(默认 2;`0`
表示关闭该提前停止,仍受轮数上限、时间预算与下文振荡检测约束)。
`--router.autorouter.negotiation_rounds` 设置轮数上限(默认 4;`1` 表示
关闭)。停滞触发时,`negotiation_stopped` 报告 `"stagnation"`、已用轮数与
最佳布通数。`--router.autorouter.oscillation_detection`(默认 true)会独立
跟踪每一轮排序后的失败连接集合:当未提升轮连续重复同一失败集合,或在两个失败
集合之间交替,且匹配次数达到
`--router.autorouter.oscillation_round_limit`(默认 2;0 表示关闭该提前
停止)时,协商提前结束,报告 `negotiation_stopped: "oscillation"`、结构化的
`oscillation` 对象(`pattern` 为 `repeated` 或 `alternating`,以及
`round`、`matches`、`failed_connections`、`rounds_without_improvement`)
和 `negotiation_oscillated` 诊断。任何提升最佳布通数的轮都会清零匹配;停滞
检查先于振荡检测执行,因此在默认 `stagnation_round_limit` 为 2 时仍报告
`"stagnation"`,默认布线结果保持不变。该检测只缩短失败集合反复出现且没有
进展的尝试(例如关闭停滞检测或把上限调高时);将 `oscillation_detection`
设为 false 或 `oscillation_round_limit` 设为 0 可关闭。
`--router.autorouter.priority_net_classes` 给出
网类名列表(逗号分隔,大小写不敏感),这些网类在每一轮都先于其他网类布线。

`--router.autorouter.present_congestion=true` 为精细 A* 启用可选的近似
PathFinder 风格当前拥塞代价。启用后,每张障碍图额外携带逐层、逐单元的
已布通铜负载(`u16`):每条新布通走线或过孔都按阻塞走线图使用的走线侧
净空足迹(间距 + 半个网类线宽 + 1 个网格间距的保守余量)覆盖其单元并
累加负载,过孔使用同一走线侧足迹;板材既有铜不计入;该表面只在选项开启时分配
(每个网类每层单元 2 字节,计入布线内存估算)。当前拥塞代价只在软搜索/
拆线重布中计费,且只作用于被异网占用的单元(阻塞值既非 `0` 也非当前网),
因此本网铜与空单元免费;硬搜索仍只走合法单元,从不计当前拥塞代价。每个
异网单元在步进代价上增加 `present_congestion_weight * min(load, 16)`,
过孔换层对出发单元按同样规则计费。负载在一次搜索内固定,因此八向启发式
保持一致、单调 `(f, g)` 堆不变量成立,全部使用饱和非负算术。这是软搜索/
拆线路径中的近似当前代价协商,而非逐资源完整 PathFinder:不会临时共享异网
单元,也不依赖最终合法化。

一轮结束后仍有未布通连接时,除原有的走廊历史累加外,还会在失败连接走廊
中、于该连接所属网类图上被异网铜占用的单元上,每轮每单元按排序后的确定
顺序累加一次 `present_congestion_history_step`;本网铜、硬障碍与板边单元
跳过。失败优先排序与最佳轮/合法结果保留不变。
`present_congestion_weight=0` 保留反馈但关闭当前代价;
`present_congestion_history_step=0` 只保留原走廊历史。默认值为关闭、
权重 8、历史步进 0:除非显式设置正的历史步进,否则过度占用反馈关闭;该反馈
造成了 247 板中唯一的几何变化(`0626`),并主导了加门控前的密集总线回退。
GPU 混合搜索在当前拥塞代价生效时必须回退到 CPU 搜索
(`soft && present_weight > 0 && !map.present.is_empty()`);G-Cell 粗引导
与当前代价叠加或按同一判定回退。

当前拥塞在具有结构化交叉密集总线的板上会自动关闭:`present_congestion_dense_bus_gate`
匹配任何被分配进密集总线组的连接,是宽交叉总线 attach 门控的超集。被门控的
运行使用与 flag-off 相同的障碍图、搜索代价与反馈,报告
`present_congestion: false` 与 `present_congestion_gated: true`(且
`effective_options.present_congestion: false` 并带同一门控标记),结果与
flag-off 逐字节一致;`0496` 上开启该选项现在重现 83/83 Clean Pass 以及与基线
完全相同的 SES、节点数和几何,而加门控前它曾回退到 79/83。该选项仍属实验性且
默认关闭:默认配置下 247 板中唯一的几何变化是 `0473`(+0.2 mm 线长),且没有
失败夹具得到改善。见[基准测试](benchmarks.zh.md)与下文限制。

首轮开始前,布线器还会为密集元件总线规划层。两个各至少 8 个引脚且相对
的元件构成总线:它们相对行之间的连接按行排序,两条连接若顺序相反则记为
交叉。只要存在至少一处交叉,就对交叉图做二染色:一种颜色留在焊盘层,
另一种颜色优先把相对信号层作为主干。两个密集元件之间的连接,若任一端
引脚位于其元件背向另一元件的远半侧,则视为绕行并偏好相对层;两端都位于
面向另一元件的近半侧的连接留在焊盘层,避免把从封装侧边扇出的连接绕到
背面。密集元件引向非密集部分的长连接(≥6 mm)同样偏好相对层。搜索对
“偏好背面”的连接每个焊盘层步进额外加 2,对“偏好正面”的连接每个背面层
步进额外加 1;过孔代价仍然计算,因此短局部连接留在焊盘层。没有交叉密集
总线的板保持默认层行为与布线顺序。

一次尝试的协商轮结束后仍有未布通连接时,布线器在优化前再做一次局部窗口
协商。对每条未布通连接,按与引脚走廊的距离排列异网走线,取 2 mm 内最近的
8 条,移除后重布该窗口:先布失败的连接,其余按引脚距离排序,允许 A* 搜索
与既有局部拆线;再次失败的连接会被提到下一窗口轮的最前面(最多 3 轮)。
窗口内若被提升后的排序与已尝试排序重复,该轮提前结束,因为相同排序会重复
相同的确定性搜索。只有窗口内全部连接都布通才提交,因此不会回退最佳状态。`0496` 上该阶段
多救回 1 条密集总线连接(81/83)。在协商轮内就已全部布通的板不会进入该修复。

当协商轮与局部窗口修复之后,存在交叉密集总线的板仍有不超过两条连接未布通时,
布线器会执行结构化密集总线修复。它为该组规划有序的车道引导:焊盘层正面连接、
相对层主干连接与绕行连接,包含错开的入口过孔槽位、嵌套的绕行扇出以及针对四条
面向行 back 连接的嵌套扇出,并按车道顺序、严格层锁定布线该组,同时尝试交叉对的
两种染色和若干相位顺序。引导连接
偏离规划车道时按单元计罚,且引导连接跳过几何捷径优化,避免捷径横切后续布出
的车道。修复先只重布该组;若仍不能闭合,则重布整块板:总线先占用其车道,其余
连接围绕它重新落位。仍与新总线保持间距的异网走线保留原路径,被挤开的连接
绕行重布;仍然失败的连接交给恢复阶段:先用局部窗口修复与软路径重试,把已提交
的总线连接视为硬障碍,最后再做一次不带保护的重协商,允许移动总线连接。窗口
只有在该组成员全部布通时才提交,若修复结束时未布通连接数没有减少,整次修复
回滚。该修复报告为 `dense_bus_recovered`,并保留更细网格细化路径。当四条面向行
的 back 连接共享两条密集行之间的狭窄通道时,车道规划把它们打包为嵌套扇出:
外侧源过孔落到自己的车道行,最内侧源过孔移到目标行并位于前一源过孔列,中间车道
先在源过孔行与前一条下沉车道下方绕过,再回到自己的车道;外侧车道在更内侧车道
左边下行。这样就去掉了原先封住封装旁走廊的源过孔栅栏,为侧引脚逃逸与另一侧
连接留出空间。在 `0496` 上,窗口修复补上 `/LCD_COM3` 与 `/LCD_SEG7`;嵌套
扇出让恢复阶段补上 `/P3`、`/Net-(C1-Pad1)` 与被挤开的 `/Net-(P4-Pad1)`,
整板以 83/83 结束且 DRC 干净。最终布局把 `/Net-(C1-Pad1)` 直接在 QFN 下方的
B.Cu 上走直,`/P3` 与 `/Net-(P4-Pad1)` 经左侧走廊并用过孔,`/LCD_SEG13`
保持在深源过孔上。

当上述基线配置仍无法闭合窗口时,布线器会为基线窗口修复以及(若执行过)密集
总线修复之后仍未布通的连接尝试确定性的备用窗口配置:
`--router.autorouter.window_repair_alternates`(默认 false,需显式开启)启用
4 mm 内最多 12 条异网走线的更宽窗口、1 mm 内最多 6 条的更窄窗口、异网优先、长度降序与
走廊排名排序,以及针对最多四条连接窗口、最多 12 种排序的有界精确枚举。一次
布线尝试的所有备用试验共享 20 次确定性预算,并在各配置间公平分配;每次试验
之间检查时间预算与取消,不引入新的求解器依赖,并通过相同的全有或全无窗口
提交门。在 SMD demo、CONGFLOCK、Issue558 与 `bm06` 失败样例上,这些变体没有
多救回任何连接,却增加了 A* 工作量,因此保持默认关闭;基线修复已闭合的板不
会运行备用配置,协商轮内全部布通的板不进入任何修复。
`routing.window_repair_recovered` 与 `routing.dense_bus_recovered` 报告救回
的连接数,`routing.window_repair_alternate_recovered` 单列备用配置的贡献,
`routing.window_repair_variants` 逐配置列出尝试次数与救回数。

步进代价模型:正交步进为 10,对角步进为 14;过孔增加 `via_cost`(默认 80),
软搜索穿过异网增加 `foreign_net_penalty`(默认 200),失败连接沿走廊累加
`history_step`(默认 10),走廊半宽为 `history_band_pitches`(默认 8)个网格
间距。反向可达性剪枝上限为 `reachability_budget_cells`(默认 100000;0 表示
关闭剪枝)。这些都是路由选项,并会回显在 requested/effective options 中。

协商轮内的 pass 循环由具名保护条件控制。`--router.autorouter.max_passes`
(默认 10;`0` 表示不限)限制每轮 pass 数,`--router.autorouter.max_ripups`
(默认 200;`0` 表示不限)限制拆线事件数。`pass_no_progress_limit`(默认 1)
在连续这么多 pass 没有新布通连接时结束本轮;`pass_no_ripup_limit`(默认 1)
在连续这么多 pass 既没有拆线也没有推迟并行批次冲突时结束本轮;任一值设为 0
即关闭对应启发式。`pass_no_improvement_limit`(默认 0)在连续这么多 pass 没有
超过本轮最佳布通数时结束本轮。移除 pass 上限并关闭这些启发式后,轮内只会在
完成、真正的完整状态循环、时间预算耗尽或取消时停止。循环检测默认启用,比较
走线、排序后的 pending 集合,并在 `max_ripups` 有限时比较剩余拆线预算;将
`cycle_detection` 设为 false 可关闭。每轮通过 `routing.rounds` 报告
`end_routed`、`best_routed`、`passes` 与 `stopped_by` 原因。
`keep_best_pass`(默认 false)会返回本轮最佳 pass 而不是最后一个 pass,即使后续
拆线导致回退,优化器也会使用该保留状态。下一协商轮仍从全新的障碍图、走廊
历史代价和失败连接优先排序开始。

布线后优化器在布线轮次结束后运行。带过孔、或路径比引脚间曼哈顿距离长
50% 以上的连接,会在完整障碍图上重新布线;当前路径带过孔时还会再尝试
一次无过孔布线。加权代价(曼哈顿路径长度加上每个过孔十个网格间距)决定
是否接受候选。某一轮总代价改进低于
`--router.optimizer.improvement_threshold` 百分比,或达到
`--router.optimizer.max_passes` 时停止。优化器第一轮复用胜出布线圈的最终
障碍图,后续轮次需要清除旧铜障碍时才重新建图。

过孔惩罚为 `--router.optimizer.via_penalty_pitches`(默认 10)个网格间距,
绕路阈值为 `--router.optimizer.detour_threshold_percent`(默认 50)个百分点;
`--router.optimizer.no_via_retry`(默认 true)控制额外的无过孔尝试。
`optimizer_candidates`、`optimizer_cost_before` 与 `optimizer_cost_after`
报告优化范围和结果。优化器只在布线以 `completed` 结束时运行:时间预算
partial、优雅停止或取消的快照会跳过优化;请求了优化但被跳过时,结果会报告
`optimizer_skipped_partial` 且 `effective_options.optimizer_applied: false`。

当 `--router.max_threads` 大于 1(或为默认值 `0`,使用全部可用核心)时,
大小为工作线程数的 `rayon` 线程池把待布连接按不同网络分批,在不可变的障碍
快照上并行评估推测路径。结果按连接序号合并;与同批中已被接受铜冲突的候选会
被推迟,然后在已稳定的障碍图上顺序重搜一次,之后才退回软搜索(穿过异网)。
工作线程的搜索缓冲区在批次和轮次之间复用,同一线程池也会并行构建每个网类的
障碍图。固定线程数和输入时输出是确定性的。

如果多线程布线轮结束后仍有未布通连接,同一网格会再用单线程重试一次,并保留
布通连接数更多的结果;下面的细网格重试也使用单线程。
`--router.autorouter.sequential_retry_enabled`(默认 true)控制这次重试,
`--router.autorouter.refinement_threads`(默认 1;0 使用全部核心)控制细化
工作线程。这样推测式批次冲突不会变成布线质量损失。

启用 `--router.fanout.enabled` 时,引脚数不少于 `--router.fanout.min_pins`
的元件上的 SMD 焊盘会得到一条短引线,连到首个空闲环形位置(距焊盘
2-16 个网格)的过孔;`fanout_min_distance_cells` 与
`fanout_max_distance_cells` 设置该窗口上下界(默认 2 与 16)。
`fanout_candidates` 与 `fanout_skipped` 报告考虑的焊盘数与跳过数。

**BGA 逃逸/fanout。** `--router.bga_escape <auto|on|off>`(默认 `off`,需显式
开启)
在轮循环之前运行仅基于几何的逃逸规划器。`src/bga.rs` 按元件对单层 SMD
焊盘分组,只有焊盘构成规则晶格时才接受:至少 `bga_escape_min_pads` 个焊盘
(默认 16)、至少三行三列、行/列间距是同一方形化基本间距的整数倍(x/y 间距比
不超过 1.5 倍)、至少存在一个内部焊盘(从而排除双列封装和仅外围的 QFN 环)、
晶格占用率至少 25%、间距偏差不超过 20%;绝不检查元件名、封装名或网络名。
每个检测到的阵列包含行列间距、中心以及逐焊盘环号(0 = 最外环)。`on` 会
对任意足够稠密的单层焊盘组强制执行该规划器而不做规则性检查;`off` 禁用它。

规划器按元件顺序处理阵列,并按 `(环号, 角度, 引脚)` 处理焊盘,因此外环优先、
每环按径向扫过。焊盘的过孔偏移窗口为 `fanout_min_distance_cells` ..
`max(fanout_max_distance_cells, 1.5 倍阵列间距 + 2 个网格)`(使外环过孔能越过
附近禁布带),先按与径向向外
方向的余弦对齐度、再按距离排序,使外环过孔落在阵列外、内环过孔填入最近的
空隙 dog-bone 位置。候选只有在所选过孔定义覆盖焊盘层和另一信号层、每一过孔层
`via_passable` 成功、角度策略允许短引线且 `line_clear` 确认焊盘层短引线对
精确网类图合法后才被接受。每条被接受的走线和过孔立即写入障碍图,使后续焊盘与
主布线器都能看到已提交的逃逸铜;过孔入盘、接触焊盘与孔间距等 DFM 阻挡已经在
这些图中栅格化。通用 `fanout` 会跳过检测到的阵列的所有焊盘,避免两阶段重复
逃逸。`routing.bga_escape`(以及 CLI 的 `bga_escape:` 行)报告模式、阵列数、
元件引用、候选数、过孔数与跳过数;阶段未运行时为 null。该阶段是逐焊盘局部
逃逸/fanout 规划:不分配信号层、不联合规划过孔场与通道,也不改变连接器主布线
在现有密集优先排序之外的顺序。

**差分对。** `src/diff_pair.rs` 解析显式 `rurouting-diff-pairs/1` 元数据
(绝不从网络名推断,详见[用法](usage.zh.md#差分对元数据)),并在布线前对照板子
解析。线宽可把差分对走线变窄(使障碍图保持保守),但必须位于板级默认线宽与各
网类线宽之间;声明间距不得超过两网之间的网类间距,因此普通精确间距图仍是硬
合法性门槛。配对成员会被赋予差分对线宽,并在启用布线时获得带目标中心距
`(width_a + width_b) / 2 + gap` 的耦合链接。

先导 `a` 连接排在跟随 `b` 连接之前,`next_distinct_batch` 会把先导与
跟随排除在同一推测式并行批次之外。布线跟随网络时,先导已提交的走线构成平面
视图的 `LaneGuide`,其 `offset` 为差分对中心距、权重为
`DIFF_PAIR_GUIDE_WEIGHT`(4):跟随网络在目标距离所在网格行上免费,每偏离
一个网格间距付出 4 个步进代价单位,且不改变任何合法性规则。密集总线通道/过孔
引导优先;先导尚未布通时跟随网络无引导。引脚级的窗口/密集总线修复不使用该
引导,A* 内部也不以精确间距检查拒绝候选:精确间距由图强制,布线后报告测量
实际几何。

在优化器与 octilinear 清理之后,若初始长度 skew 超过 `target_skew`,蛇形后
处理会作用于较短网络(0 表示在几何允许范围内尽量贴近;目标为 0 时容差为
一个板级单位)。它最多扫描四条走线、每条走线六个最长的轴/45 度线段,依次尝试
递增的凸起幅度、45 度折腿(`--angle_restriction 90_degree` 下为 90 度)与
候选数量,并用精确间距引擎(`drc::shape_is_clear`)、板边间距和板框包含关系
校验每条候选折线,精确检查上限为 240 个候选。残差 skew 不超过目标的合法候选
会被接受;否则保留残差最好的凸起并报告 `best_effort`,没有合法几何时报告
`infeasible`。`routing.diff_pairs` 逐对报告:声明线宽/间距、网类间距、有效
间距、目标中心距、长度、等长前后 skew、目标与 `skew_ok`、同层精确最小边缘
间距与 `gap_ok`、耦合比例(与配对走线距离在 2 倍间距带内的采样长度)、蛇形
状态、凸起数、增加长度与被拒候选数。没有配对元数据时这些字段为 null。
启用 `--router.teardrops.enabled` 时,接触同网焊盘的布线端点会得到加宽短段,
宽度和长度分别为线宽乘以 `teardrop_width_ratio` 与 `teardrop_length_ratio`
(默认均为 2),并可用 `teardrop_*_um` 最小/最大边界夹紧;只有通过针对异网铜
的精确间距检查后才会添加。`teardrops_skipped` 报告被拒绝的候选。

网格间距是自适应的:默认取最小间距除以 `adaptive_grid_pitch_divisor`
(默认 4),并夹在 `adaptive_grid_pitch_min_um` 与
`adaptive_grid_pitch_max_um`(默认 25 与 100 um)之间;没有正间距时以上界
作为回退。每层
超过 `--router.max_grid_cells_per_layer` 个单元(默认四百万)的网格会自动变粗。
`grid_pitch_reason` 报告 `explicit`、`adaptive`、`coarsened`、`fallback` 或
`refinement`。

未显式给出 `--router.grid_pitch_um` 且所有协商轮结束后仍有未布通连接时,
`route_board` 会按 `--router.autorouter.max_grid_refinements` 最多重试若干
细网格层(默认两层);`grid_refinement_factor` 设置每层间距倍率(默认 2)。
每层名义目标向下取整到
整数微米;若名义目标超过单元上限,布线器会向上搜索低于当前间距且仍满足
`max_grid_cells_per_layer` 的最细整数微米间距,因此可行的中间层不会被静默
跳过;有效间距与上一层相同的级别会跳过。只有在布通数更多时才用细网格结果
替换当前最优结果。所有尝试的 A* 节点数、pass 数和 GPU 建图数都会累加,报告
最终网格几何;`grid_refinements` 统计接受的层数,`grid_refinement_attempts`
统计实际尝试布线的层数,`grid_refinement_skipped` 统计没有可行更细间距而跳过
的层数。显式网格间距会禁用这些细网格重试;多线程尝试后仍有未布通连接时仍会
进行同网格顺序重试。

如果完整布线(包括细化层级)后仍有未布通连接,布线器会再做一次自动的焊盘
逃逸降宽重试。默认把受影响网类的宽度降到原宽度的 90%(不低于板上最窄网类
宽度)后重布;`pad_escape_width_um` 则指定绝对逃逸宽度,允许低于最窄网类与
板默认线宽,用于受控的局部逃逸。随后把每个在标称网类宽度下仍然合法的线段
恢复为标称宽度。只有无法使用标称宽度的线段(例如被困 SMD 焊盘的逃逸段或
其他局部狭窄处)保留降宽后的宽度,因此降宽只留在逃逸处。
重试沿用当前角度限制、过孔 DFM 与网格细化选项;它跳过 fanout、teardrop、
octilinear 风格清理与优化器,保留原始网格点,以便逐格检查线段。它不会
启用盘内过孔。只有重试布通数更多时才替换此前结果;若重试期间发生停止、取消
或时间预算耗尽,最终状态会如实反映,而不是静默保留之前的快照。CLI 输出增加
`neckdown: N trace(s) keep a reduced pad-escape width`;MCP 增加
`escape_width_neckdown` 诊断;走线本身带有降宽后的逃逸宽度。

同网格顺序重试、细网格细化层级与焊盘逃逸降宽重试都只在协商轮结束后执行。
如果 `time_budget_ms` 在协商轮内耗尽,布线器会返回这些回退阶段之前的最佳
快照,并报告 `fallback_skipped_time_budget` 诊断;需要它们运行时请提高预算。
引脚逃逸预检发现不可达连接时,该诊断还会报告其数量,同网格协商阶段无法减少
它们;被跳过的同网格重试、细网格细化与焊盘逃逸降宽仍可能恢复一部分。

上面的默认 `45_degree` 规则已经让新布铜线(包括 partial 与 stopped 快照)
严格保持正交/45 度。启用 `--router.octilinear_style.enabled`(MCP 为
`octilinear_style_enabled`)时,额外的一遍后处理会在存在清晰的一段或两段
连接时,把每个会被序列化的最终走线改写为正交/45 度线段(水平、垂直或
45 度)。它覆盖 completed、时间预算
partial 与优雅停止快照;硬取消仍跳过清理且不写输出。
`octilinear_max_iterations` 限制每条走线的简化迭代数(默认 3)。
确定性的贪心扫描从每个拐点出发,尝试最远的后续折线点和斜线+直线、直线+斜线、
L 形连接的候选拐点,按最低正交/45 度步进代价选择,并用网格的间距感知直线检查
验证两段。没有清晰正交/45 度连接的分段保留原几何,因此不会强行引入额外阶梯。
每接受一条走线,立即把它与旧铜一起加入所有网类障碍图,使后续走线的间距检查
保持保守;该处理复用胜出轮/优化器障碍图,不额外建图。它可能增加线长,并在
45 度连接需要额外拐点时增加弯折,所以默认关闭。CLI 输出
`style: N trace(s) rewritten with octilinear segments`,CLI 与 MCP 统计都包含
`style_traces`;route 结果还会发出 `octilinear_cleanup` 诊断(硬取消时为
`octilinear_skipped_cancelled`,选项关闭时为 `octilinear_skipped_disabled`)。

全局最佳检查点使用独立回调,只在严格的已布通数最佳值提升时触发。只要某个
pass 提升保留的最佳值,回调就会在该协商轮内部提供快照,轮边界也会提供;
回退的 pass 绝不会交给该回调。可选的 MCP/CLI writer 会原子序列化保留的铜线,
可同时运行检查点 DRC,把 `checkpoint_interval_ms` 作为跨 pass 的最小间隔
(包括 on-best 写入),并写出 `<output>.status.json` sidecar;最终输出或
优雅停止输出会替换最后的检查点并在 sidecar 中记录最终结果的 round/pass。

`(lock_type position)` 会被解析进布局模型,由 SES 写出器原样写回,并被可选的
布局微调搜索当作硬固定器件执行(见[布局微调搜索](#布局微调搜索));其他锁定
类型忽略。布局搜索默认关闭,并且绝不会移动被锁定或固定的器件。

## 粗粒度 G-Cell 走廊引导

粗粒度 G-Cell 引导是可选的实验性全局规划器,用软走廊影响详细 A* 搜索。默认
关闭;选项位于 `--router.gcell.*` 与 MCP `gcell_*` 参数(见[用法](usage.zh.md))。
启用后,每次 `route_board_once` 尝试只在初始障碍图、引脚状态与初始连接顺序
就绪之后、第一轮协商之前规划一次:

- **结构与代价门控。** 在任何粗规划之前,含至少 8 条交叉密集总线连接的板
  (`gcell_gate_wide_bus`,默认 true;与让多引脚附着在 `0496`/`0033` 上保持
  仅引脚布线的宽总线模型相同)会跳过规划;连接数低于
  `gcell_min_connections`(默认 24)且细障碍图单元数低于
  `gcell_min_grid_cells`(默认 3,000,000)的小型/简单板也会跳过。大而稀疏的
  `0083` 以及连接数高于阈值的小板(`0003`、`0005`)仍会规划。粗协商之后,若
  规划所需迭代数超过 `gcell_max_plan_iterations`(默认 2)、未收敛或耗尽扩展
  预算(`0` 关闭代价门控),则丢弃全部走廊引导。丢弃引导后详细轮次与基线一致;
  `routing.gcell.skipped_reason` 与 CLI `gcell: skipped (...)` 行会报告原因
  (`wide crossing dense bus`、`small board with few connections`、
  `coarse plan ...` 或 `coarse expansion budget exhausted`)。
- **粗网格与容量。** 网格覆盖板包围盒,自适应 0.5 mm / 1.0 mm 间距
  (`gcell_target_cells`,默认 20000);当粗单元数超过 `gcell_max_cells`
  (默认 65536)或单个粗单元窄于最宽活动网类的走线节距时,间距按 1.5 倍增大。
  每层粗容量由最宽活动网类的初始细障碍图估计:
  `floor(free_cells * p^2 / (G * L))`,再乘 `gcell_capacity_scale_permille`,
  且每个可通过单元至少有 1 条参考车道。所有可通过引脚状态都会成为终端状态
  并抬高其单元容量,因此大焊盘与密集引脚行不会饿死端点。每个已映射连接需求
  为 1 单位;尚未实现混合线宽需求加权。平面目标按其层上的平面形状映射。
- **粗协商。** 确定性的单线程 A*:仅在信号层做 8 方向移动,使用网类过孔拓扑
  (`use_via`),步代价 10/14,弯折代价(默认 2),过孔代价(默认 20),到目标
  包围盒的八方向启发式。当前拥塞(`gcell_present_weight`,默认 60)与历史
  (`gcell_history_weight`,默认 40)驱动至多 `gcell_max_iterations`(默认 4)
  轮固定连接顺序的 PathFinder 式扫描;按
  `(overflow, unrouted, base_cost, iteration)` 保留最优分配。确定性扩展预算
  (`gcell_max_expansions`、每连接上限)约束规划;耗尽时保留最优完整快照并报告
  `budget_exhausted`。
- **走廊交接。** 粗路径转化为带层位的走廊单元集合及
  `gcell_corridor_dilation`(默认 1)近邻环。粗路径跨度少于
  `gcell_min_corridor_cells` 个单元的连接会被跳过;除非
  `gcell_guide_bus_links` 为 true,密集总线/层偏置连接也会被跳过。详细
  `Searcher` 在进入走廊外粗单元时收取有限的按粗单元计入惩罚:走廊外
  `clamp(round(10 * alpha * G / p_fine), 20, 2000)`(`gcell_off_penalty_factor`,
  默认 0.5),近邻环减半。`gcell_layer_agnostic`(默认 false)按层掩码匹配
  走廊单元;设为 true 时忽略层掩码,在每一层匹配平面走廊单元,避免偏置层选择。
  该代价作用于水平移动与过孔松弛,始终非负,不改变可通过性、角度规则、过孔槽
  位或 DRC。
- **优先级与抑制。** 已有通道/过孔引导优先于粗走廊。软重试/拆线重布、窗口与
  密集总线修复(除非设置 `gcell_repair_guidance`)、优化器、pad-escape 缩颈
  以及布局快速探测均抑制粗引导;并行批次复用逐连接引导。
  `gcell_max_guided_rounds`(默认 0,即每轮)可把走廊限制在前 N 轮协商。
- **诊断与门控。** `routing.gcell`(MCP)、CLI `gcell:` 行与 `RouteStats.gcell`
  报告网格、映射/走廊/跳过数量、迭代数、溢出、收敛、预算状态与发出的惩罚。
  `gcell_enabled=false` 时不调用规划器,布线输出(SES 走线、过孔、DRC、节点数、
  pass 数以及所有既有统计与选项字段)与无 G-Cell 的构建完全一致;仅新增可加的
  `routing.gcell: null` 与 `gcell_*` 选项回显字段。门控仅限验证层面:默认关闭,
  用于显式 A/B 对比或作为组合竞速变体;走廊可能改变详细拆线轨迹,不保证在每块
  板上都不回退。

## GPU 障碍图栅格化

`gpu` Cargo feature 默认启用,为带间距的障碍图增加 `wgpu` 31 + WGSL compute
路径。默认构建使用 `auto` GPU 障碍图策略:一次路由的前 `gpu_min_builds`
(默认 8)次建图在 CPU 上完成,之后的重新建图只有在 `gpu_auto_min_elements`
到 `gpu_auto_max_elements` 层单元之间(默认 1000000 与 20000000,上限同时受
`gpu_max_elements` 限制)时才尝试 GPU。这样单次建图的板不必支付每进程 GPU
初始化成本,GPU 工作只用于实测更有利的尺寸窗口内、会多次重建障碍图的板。
建图次数按顶层路由的所有建图累计,包括修复试验、优化器重建、顺序重试、
细化与焊盘逃逸降宽。`--router.gpu.policy always`(MCP `gpu_policy: always`)
恢复无条件尝试以便 A/B 对比;`off` 或 `--router.gpu.enabled=false`(MCP
`gpu_enabled: false`)完全不使用 GPU。`cargo build --release
--no-default-features` 生成不带 `wgpu`/`pollster` 的 CPU-only 二进制。

GPU 路径会枚举 Vulkan 与 DX12 适配器,忽略 CPU/软件适配器,要求
`SHADER_INT64` 与足够的存储缓冲容量,优先独立 GPU;同等设备类型下优先 Vulkan。因此
Linux 需要 NVIDIA 驱动与 Vulkan ICD,以及 Vulkan loader(`libvulkan1`);精简
容器还需要 GLVND 运行时(`libegl1`)才能加载 NVIDIA ICD。Windows 使用 NVIDIA
Vulkan 驱动;只有适配器暴露 `SHADER_INT64` 时才会选择 DX12 后端(否则回退 CPU)。
macOS 以及其他没有 Vulkan 或 DX12 适配器可选的平台,在默认启用 GPU 的构建
中也会回退 CPU。
`--router.gpu.adapter`(默认 `auto`)按适配器名称子串限制选择,
`--router.gpu.backend` 可选择 `auto`、`vulkan` 或 `dx12`。

CPU 编码器与 GPU kernel 共用相同的膨胀量与阶段语义。CPU 把每条板框边、
圆、多边形、路径线段及逐层操作编码为 8x8 单元 tile;`src/gpu.wgsl` 使用精确
有符号 64 位整数谓词测试单元中心(点线段距离包含 128 位乘积比较),并按照
原始阶段顺序用原子操作归并板边、硬障碍、焊盘和已有铜标记。全过程不使用浮点
几何。具有保留语义的平面在下载后由 CPU 应用,最终 blocked 与 via_blocked
值与 CPU 栅格化逐单元一致。带 feature 的单元测试会构建包含圆、多边形、路径、
禁布区、焊盘、走线、过孔和平面的多网类多层合成板,并在两种
`plane_as_obstacle` 模式下逐单元比较。

在以下情况 GPU 路径会回退 CPU:未编译 feature、找不到支持 `SHADER_INT64`
的硬件适配器、超出限制、坐标超出 ±2^29 板级单位安全范围、单个映射目标超过
`gpu_max_elements`(默认 40M 层单元)或 `gpu_max_tiles`(默认 400 万 tile),
或膨胀量为负。在 `auto` 策略下,早期建图以及不在
`gpu_auto_min_elements..gpu_auto_max_elements` 窗口内的映射会按设计留在
CPU;这些是策略跳过,不是回退。`--router.gpu.min_builds 0` 与
`--router.gpu.auto_min_elements`/`--router.gpu.auto_max_elements` 可覆盖策略
窗口用于实验,`always` 会完全绕过该窗口(上面的硬限制仍然生效)。请求 GPU
但没有实际栅格化时,CLI 提示会带上策略或回退原因并报告 0 张 GPU 障碍图。
CLI 输出新增 `gpu: N obstacle map(s) rasterized`;MCP route 结果包含
`gpu_maps`,`effective_options` 报告 `gpu_enabled`、生效的 `gpu_policy`、
`gpu_min_builds`、auto 窗口字段、`gpu_used`、`gpu_attempted`、选中的
适配器/后端/设备/驱动,真实 GPU 尝试失败时的 `gpu_fallback_reason`,以及
auto 策略留在 CPU 的 `gpu_policy_skips`/`gpu_policy_reason`。`gpu_used` 表示
至少一次建图在 GPU 上完成(含中间修复/轮次重建),而 `routing.gpu_maps` 与
CLI `gpu:` 统计报告结果中保留的映射数。诊断会记录
真实回退(`gpu_fallback`)、成功时的适配器(`gpu_adapter`)和有意使用 CPU
(`gpu_policy_skipped`);`GET /health` 报告最近一次真实 GPU 尝试或失败以及
`retained_jobs`/`max_retained_jobs` 与配置大小限制。±2^29 板级单位范围仍是
固定安全不变量。

默认由 GPU 执行基础障碍图栅格化与下方受闸门控制的 GPU 混合搜索;A*、拆线重布、
优化器、DRC 和 SES 写出仍为精确 CPU 代码。GPU 混合搜索只把 A* 代价场计算移到
GPU,并用精确场界剪枝继续运行的 CPU A*,CPU 搜索仍作为精确回退与校验器。该 feature 不依赖 CUDA toolkit;每次路由选择一个适配器,
不会把工作拆分到多个 GPU。已对
`x86_64-pc-windows-msvc` 与 `x86_64-unknown-linux-musl` 做交叉编译检查;
运行时验证使用 RTX 2060 宿主机上的 Linux Vulkan。

## GPU 混合搜索

GPU 混合搜索是面向高开销 A* 搜索的默认启用 Stage 2 路径,由
`--router.gpu.search_policy`(MCP `gpu_search_policy`)控制:`auto`(默认)、
`always` 或 `off`。`auto` 只对网格层单元数(`grid.cells() * layers`)至少
2,500,000 或连接数至少 40 的板启用 GPU 场,因此小板在初始化引擎前即被跳过;
`always` 对超过 `gpu_search_min_nodes` 的每次搜索都尝试;`off` 关闭。独立总开关
`--router.gpu.search_enabled`(MCP `gpu_search_enabled`)默认 true:`false` 强制
关闭,未同时指定搜索策略的显式 `true` 保持旧含义 `always`;矛盾的显式组合
(`search_enabled=false` 配 `auto`/`always`,或 `search_enabled=true` 配 `off`)
由 CLI/MCP 校验拒绝。该搜索还需要带 `gpu` feature 的构建且启用 GPU 建图
(`gpu_enabled=true`,策略不为 `off`)。一次搜索先运行普通 CPU A*,在弹出
`gpu_search_min_nodes` 个节点(默认 400000)之前不会切换。阈值按 CPU 弹出数计,
因此短搜索以及可达性剪枝已在 CPU 上判定的失败搜索会直接在 CPU 完成,不会接触
GPU;被 `auto` 跳过的板不会初始化 `wgpu` 搜索资源。首次尝试支付一次性引擎与
shader 初始化成本,这正是 `auto` 对小板设闸门的原因;`gpu_search_min_nodes`
(0 用于小板与测试)可调整卸载时机,基准扫描保持 400000,因为更高阈值会损失大部分
节点节省。`--router.gpu.search_mode`(MCP `gpu_search_mode`)选择 `prune`(默认)
或 `path`(实验性)。在 `auto` 下,未通过闸门的板都会被跳过;显式 `always`(包括旧
`search_enabled=true`)复现策略引入前的行为。`path` 模式在所有策略下仍为实验性。

### Prune 模式(默认)

`src/gpu_search.rs` 在与障碍图栅格化相同的 `wgpu` 设备上计算搜索图的精确反向
cost-to-go 场(`src/gpu_search.wgsl`)。该场建模 CPU 搜索图的硬/软可通行性、10/14
步长代价、45/90 度对角规则与拐角规则、过孔连接、层惩罚、历史代价、异网惩罚与
`forbid_vias`,以及精确的源/目标集合(包括 attach 源与软模式下的阻塞源)。交接时
返回该场与最优代价界 `C = min dist[source]`;当目标分量耗尽仍未到达任何源时,界
不可达并返回 `NotFound`,与 CPU A* 失败一致。继续运行的 CPU A* 保留其堆、octile
启发式、父指针与松弛顺序,并剪枝任何满足 `g + dist[state] > C` 的弹出或松弛
(未到达的状态会被剪枝)。最优路径上的每个状态都满足 `g + dist <= C`,因此剪枝
不会移除最优路径;又因平局顺序属于 CPU,最终路径与未剪枝 CPU 搜索一致。这消除了
路径提取带来的平局驱动走线变化。剪枝前会用回读场在主机侧校验该界;不一致或回读
失败会回退 CPU A*。全局步数或时间预算仍约束剪枝后的 CPU A*;由于入队状态更少,
剪枝可在未剪枝 CPU A* 会耗尽步数的情形下于 `max_steps` 内完成,因此受
`max_steps` 限制的开启/关闭结果在边界上可能不同。

### Path 模式(实验性)

`gpu_search_mode=path` 按固定方向/过孔顺序从场中提取完整路径,并在接受前用 CPU
规则(`path_cost`)重新校验每条转移。该路径对该搜索最优,但固定平局顺序可能与 CPU
A* 不同;配对实测运行改变了协商 pass 与布线代价(见
[基准](benchmarks.zh.md#gpu-混合搜索))。

所有不支持或无法定论的情形都会回退到 CPU A* 循环,保留其堆与状态并正常继续:
平面目标(`plane_targets`)、lane/via 引导(`lane_guide`、`via_guide`)、G-Cell 粗
引导(`coarse_guidance`,由 `Searcher::coarse` 检测)、PathFinder present 拥塞代价(`present_congestion`,由 `Searcher::present_congestion_active` 检测)、
零代价过孔(`zero_cost_via`)、空或过大的网格(`empty_grid`,超过 16M 层单元为
`too_large`,超过 31 层为 `too_many_layers`)、形状不匹配(`map_shape`、
`history_shape`)、缺失或不支持的设备(`device_unavailable`、
`engine_init_failed`)、前沿溢出(`overflow`)、场未收敛(`unresolved`)、代价达到
饱和值(`cost_overflow`)、超出 GPU 工作预算(`budget`)、路径或界未通过校验
(`path_invalid`)、设备/回读失败(`device_error`)以及取消(`cancelled`)。每次搜索
的首个回退原因在 `gpu_search.reasons` 中记一次;回退后又在 CPU 上成功的搜索仍
报告 `fallbacks` 与该原因。实际被禁用时,`enabled` 为 false,
`reasons` 给出原因之一:`gpu_feature_missing`(构建未带 `gpu`)、`gpu_disabled`
(`gpu_enabled=false`)、`gpu_policy_off`(`gpu_policy=off`)或 `auto_skipped`
(`auto` 板级闸门排除);`gpu_search_disabled` 作为防御性回退保留。`auto` 跳过会
记入 `reasons`,但不是回退,不计入 `fallbacks`。原因优先级依次为 feature、
`gpu_enabled`、GPU 建图策略、`auto` 闸门。闸门按每次路由尝试/网格评估:一条
路由尝试多个细化或重试网格层时,低于阈值的粗层被跳过(`auto_skipped`),更大的
层则尝试 GPU 场,因此合并后的 `routing.gpu_search` 统计可在 `enabled=true` 且有
尝试的同时于 `reasons` 中报告 `auto_skipped`(例如 `0024` 与 D3-B `0004`);
路由与 SES 不受影响,被跳过的层只是少做 GPU 工作。启用 G-Cell 时,多数受引导搜索会回退
(`coarse_guidance`),未受引导搜索仍可 prune;启用 `present_congestion` 时,软搜索
回退(`present_congestion`),硬搜索仍可 prune。在同时启用 G-Cell、当前拥塞与 GPU
搜索的 `0473` 上,164 次尝试中 102 次回退、53 次 prune,且 SES 与 CPU 运行一致;
在启用当前拥塞的 `0546` 上,669 次尝试中 6 次回退、655 次 prune。

`routing.gpu_search` 报告 `enabled`、`policy`、`searches`、`fields`、`pruned`、
`routes`、`uploads`、`fallbacks`、`ms` 与按原因统计的 `reasons`。`enabled` 仅在
解析后的策略创建了搜索运行时(带 `gpu` feature、GPU 建图启用且板通过 `auto`
闸门或策略为 `always`)时为 true;`policy` 为解析后的策略(`auto`、`always` 或
`off`)。`fields` 统计完成的精确场
(prune 模式的路由界、path 模式的提取路径或已证明不可达);`pruned` 统计把界交给
继续 CPU A* 的 prune 交接次数(交接计数:受步数或时间预算影响,搜索仍可能无路径
结束);`routes` 统计 path 提取或重叠捷径返回的路径;`uploads` 统计地图快照与
历史上传。`routing.nodes` 与 `search_steps` 仍只统计 CPU 弹出(被剪枝的弹出在剪枝
检查前已计数),GPU 场工作量体现在 `gpu_search` 而非 `nodes`。`max_steps` 限制 CPU
弹出;GPU 工作量另按剩余 CPU 步数预算的 4 倍(`remaining_steps * 4` 个前沿项)
限制,因为前沿项与 CPU 弹出不是同一单位。超出时以 `budget` 原因回退,CPU A* 按
原有剩余步数预算继续。当 GPU 搜索有尝试、在非 `auto` 策略下实际启用或记录了不可用原因时,CLI 打印一行
`gpu search: enabled=..., policy=..., mode=..., N attempt(s), F field(s),
P prune(s), R path(s), U upload(s), B fallback(s), T ms reasons [...]`。默认
`auto` 策略在跳过板或没有尝试时保持安静,因此小板的默认运行不打印 GPU 搜索行。

搜索引擎按设备选择(`backend` + `adapter`)进程级共享,在首次 GPU 尝试时惰性
创建,并被后续尝试、细化层与顺序重试复用。它保存已编译 pipeline、按 `MapSet`
快照 id/版本索引的最多三个网类地图快照缓存,以及按已见最大状态空间(上限 16M
层单元)分配的工作缓冲(进程生命周期内保留)。GPU 尝试在调度与回读场期间持有引擎
互斥锁,因此并发 worker 与同一服务器上的并发路由的 GPU 场会串行执行;尝试前后的
CPU A* 不被阻塞。地图快照与历史的上传计入 `uploads`,在快照 id/版本和历史值未变
时跳过;`MapSet::clone`(修复、试验与软重试地图)会分配新的快照 id,因此这些地图
会重新上传。GPU 搜索已启用且 GPU 仍可用时(对 `auto` 还须板通过尺寸/密度闸门),
`memory_estimate_bytes` 包含 `gpu_search` 分项,覆盖工作缓冲、最多三个网类地图
快照、历史、prune 模式下每个活跃 worker 持有的 prune 场(每 worker 每层单元 4
字节)与辅助余量;它是预检估算而非
强制限制,不含一次性 pipeline/shader 内存。`gpu_search.ms` 是 GPU 尝试的墙钟时间,
首次尝试包含一次性引擎初始化与 shader 编译,以及等待引擎互斥锁的时间,因此只作
诊断,不代表确定性工作量。

## 设计规则检查

`src/drc.rs` 对每一层上不同网络的焊盘、走线和过孔做精确形状距离检查。
扫描线用于缩小候选集合。它还会按配置的铜到板边间距检查铜与板框的距离。
还会检查配置的过孔 DFM 规则:同网 SMD 过孔入盘与接触焊盘、所有过孔对
(包括同网对)的钻孔间距,以及过孔钻孔到异网铜的间距。固定输入过孔的 DFM
发现按 `via_dfm_fixed_copper` 单独报告;阻塞的 `violations` 与
`fixed_input_violations` 使用相同的 JSON 条目形状;涉及
`ignore_net_classes` 中网类的固定输入发现报告到
`ignored_class_violations`,新铜对被忽略铜的发现仍会阻塞。结果是 JSON 文档,
包含层、网络、项类型、位置和所需间距;通过 CLI 或 MCP 工具返回时还包含
焊盘 `component`/`pin` 引用与焊盘对的
`same_footprint`/`placement_fixable` 分类标记、`class`/`class2` 网类名,
以及诊断、固定铜计数与 DRC
有效选项。阻塞违规拆分为 `new_copper_violations` 与
`fixed_input_clearance_violations`;固定输入焊盘对发现再拆分为
`same_footprint_violations` 与 `placement_fixable_violations`,因此不会把
没有引入新铜 DRC 的布线同固定输入自身的布局缺陷混为一谈。硬门槛与画像问题
消息还会报告剩余 "other" 发现(例如板边间距),使同封装与可摆放修复计数
与总数可对账。

布线意图的物理网络(`pourNets`、`fixedObstacleNets` 以及始终生效的
`__ROUTING_NO_NET_OBSTACLES__`)会覆盖上述被忽略网类作用域:即使所属网类也在
`ignore_net_classes` 中,其固定输入发现仍留在真实阻塞的 `violations` 中。没有
意图角色的被忽略网类仍移入 `ignored_class_violations`。

焊盘对间距会采用网类局部的带类型规则,例如同网类 SMD-SMD 焊盘上的
`(clearance 0.2 (type smd_smd))`;不同网类保持 class-to-class 间距。正间距是
最小值:间隙恰好等于要求值合法,而形状重叠或零间距接触仍属违规。这样恰好落在
间距下限上的数据手册间距焊盘不会被误报;这也是几何检查对正间距使用严格 `<`
而不是 `<=` 的原因。

故意放在板框上或贴近板框的焊盘会被报告为板边间距违规,完整的 DRC 也会
这样报告。传入 `--router.copper_to_edge_clearance_um=0` 可以关闭板边检查。

## SES 输出

`src/ses.rs` 写出 placement、用到的过孔焊盘栈,以及每个网络的
`network_out` 条目,其中包含 `wire` 路径和 `via`。已有保护铜带
`(type protect)`;新布出的铜不带。坐标和宽度使用板级单位,并沿用输入文件的
resolution。同一模块也解析该语法:`session`、`base_design`、布局元件与放置
(含 `lock_type position`)、两个 resolution 作用域、`parser`、`library_out`
焊盘栈以及带引号名称与 protect 标记的 `network_out` wire/via。SES 单位按声明的
resolution 物理换算为板级单位;相同 resolution 缩放因子为 1。

## 独立的 SES 校验

`src/verify.rs` 实现 CLI `--verify_ses`/`--ses` 与 MCP
`route.verify_ses`/`drc.ses`/`drc.ses_text` 背后的独立校验。它默认对布线路由
运行(`verify_ses=auto`):MCP `route` 报告结果并要求其通过;`-drc`/`--ses_report`
报告并以干净 DRC 为门禁;仅 CLI `-do` 时静默校验,只在校验本身失败时失败。
`--verify_ses false`/`never` 关闭校验;`true`/`always` 强制布线并报告,且以干净
DRC 为门禁。它从源重新加载原始设计,重新解析序列化后的 SES,并用与布局搜索
相同的姿态/焊盘变换应用 SES 布局,重建布局调整后的板。SES 布局会与内存中的最终布局比较,因此布局搜索
移动在往返一致时合法,不一致时报为不匹配;翻面只报告不重建。

固定铜与布出铜通过把 SES wire/via 与重新加载板的已有铜一对一匹配来区分:
wire 按网络、层、宽度与端点,via 按网络、焊盘栈与中心。先尝试包含 protect
标记的精确匹配;随后仅按几何匹配以检测 protect 漂移且不重复计数。已匹配条目
保留在板的固定铜中,不进入布出铜数组,因此即使原有铜未标 protect,精确 DRC
引擎也只会看到它一次。未匹配的固定铜报告为缺失或改动,未匹配的 SES 铜作为新布
铜进入 DRC;protect 标记、焊盘栈形状、resolution、`base_design` 与布局都以结构化
不匹配报告。

校验器使用与路由相同的已解析 `RouteConfig`(铜到板边、DFM、过孔钻孔映射、固定
铜映射、忽略网类与布线意图)运行 `drc::check_board_with_options`,并以相同方式
作用域处理被忽略网类。随后把 `violations`、`fixed_input_violations` 与
`ignored_class_violations` 的完整违规多重集、分类计数、`items_checked` 与
`fixed_input_dfm_findings` 与内存 DRC 报告比较。几何引擎是共享的精确
`src/drc.rs` 实现,不是第二套 DRC;独立性来自重新加载设计与重新解析 SES,而不是
复用路由状态。代价在于设计重载、SES 重新解析、比较与第二次精确 DRC 遍历,而不是
布线:在 release 构建上,对 D2、D3-A、D3-B、D3-C `0473` 与 `0496` 样本运行独立
校验的 CPU 时间为 0-13 ms(`0473` 约 13 ms,`0496` fan SES 约 10 ms);route 时
auto 与 never 的 CPU 差在调度噪声内(-0.14 s 至 +12 ms),默认校验
从不改变写出的 SES 字节或纯路由的 stdout/退出状态。独立的 `--ses` 校验没有可比的
内存路由,只报告结构与精确 DRC 检查。报告 schema 为
`rurouting-ses-verification/1`;CLI 与 MCP 接口见
[使用指南](usage.zh.md#独立的-ses-校验)。

## 布局微调搜索

`src/placement.rs` 实现 `--router.placement.enabled` 背后的可选搜索。它是对
**现有**布局的细化,不是全局布局器:不改变正反面;未显式请求旋转时只做
平移;每个元件距原始位置的位移有上限;每轮贪心最多接受一个元件移动。默认
两轮因此最多移动两个元件。

先解析不可移动集合:DSN 中的 `(lock_type position)`、从补充 `.kicad_pcb`
导入的 KiCad `(locked yes)` 封装,以及 `fixed_components` 中列出的位号。
自动模式下,引脚数超过 `max_movable_pins`(默认 40)的器件也保持原位,除非
列入 `movable_components`;显式允许列表是大器件参与移动的显式开关。没有
被布线焊盘、没有网络,或所属网络已有固定走线/过孔的元件会被跳过。锁定与
显式固定优先于可移动列表。报告列出固定、锁定、配置与可移动位号,以及带
原因的跳过位号。

候选位姿是 `radius_um` 内、`step_um` 网格上的平移,可选叠加旋转偏移。候选
按网络半周长线长变化排序;接触基线未布通连接的元件优先。每个元件最多保留
两个合法候选,每轮跨元件最多选出 `max_candidates` 个移动。合法化是布线前的
硬门槛:焊盘包围盒必须位于外轮廓内并满足铜到板边间距;移动焊盘须按间距矩阵
与逐焊盘本地间距避开其它焊盘、禁布区、固定走线与固定过孔;不同元件的同网
焊盘也不得物理重叠。焊盘对间距取建模间距与网类/默认间距下限的较大值,因此
小于网类间距的 DSN `smd_smd` 例外不会引入 KiCad 可见的间距错误。建模间距与
DRC 使用同一网类局部带类型规则。封装 keepout
不与可移动元件关联,保持固定;会重叠
keepout 的移动会被合法化门槛拒绝,因此 image keepout 覆盖自身焊盘的元件会
保持原位。已有铜从不移动,所以所属网络已有走线或过孔的元件会被跳过。

基线先用完整参数布线。`quick` 模式(默认)下,候选探测只做一轮协商、不做
细网格细分、顺序重试与优化器,最多四个 pass;贪心轮结束后,选中布局再用完整
参数布线一次。`full` 模式下每个候选都用完整参数,并复用被接受候选的布线
结果。候选探测不发出进度与快照回调,但共享作业的截止时间、取消与停止标志。
只有字典序分数严格改善时才替换当前最佳:完整评估为
`(未布通, DRC 违规, 代价, 位移)`,quick 探测为
`(未布通, 代价, 位移)`;其中代价为欧氏布线线长加上每个过孔 2 mm(避免为
微小线长收益增加过孔,同时仍允许足够大的收益使用过孔)。探测指标与 KiCad
走线长度指标一样使用欧氏长度。最终完整布线与基线完整布线比较,只有目标严格
改善才采用新布局;否则保留原始布局与布线结果。因此原始布局不会在未布通
连接、路由器 DRC 或加权布线代价上回退。候选阶段有可选的 `time_budget_ms`;
MCP 作业预算仍然生效;最终布线被中断时回退基线。布局搜索与检查点互斥,因为
实时 SES 快照按原始布局写出。

`adjusted_dsn` 与 `adjusted_pcb` 只改写原文本中发生移动的摆放,保留其它所有
字节。DSN 写入器更新 `(place ...)` 的用户单位坐标/旋转;KiCad 写入器更新每个
移动封装直接的 `(at x y rot)`,背面 DSN 旋转按 `180 - rotation` 换算为 KiCad
封装旋转。报告记录有效选项、基线/最终指标、移动元件、每次实际布线评估的
试验、筛选计数、位移、耗时与回退状态。

## 组合竞赛(默认自动)

`src/portfolio.rs` 实现 `--router.portfolio.enabled`(默认 `true`,采用 `auto`
策略)背后的组合驱动。它把一次普通布线包装成对固定有序 `RouterOptions` 变体
列表的确定性顺序竞赛。当前注册表包含 `baseline`(关闭可选 G-Cell 走廊规划的
当前选项)与 `gcell`(开启 G-Cell 走廊引导的相同选项);后续 `PathFinder` 变体
可通过增加枚举分支与选项变换注册。`--router.portfolio.variants` 选择并排序该
列表且必须以 `baseline` 开头;`--router.portfolio.max_variants` 将其确定性
地截断到 1-8 项,并把截断记录为 `variants_truncated`。baseline 始终是索引 0,
是其它变体必须击败的回退结果。

### 自动策略

`--router.portfolio.enabled` 接受 `true`、`false` 或 `auto`;`true` 与 `auto`
都启用竞赛,`--router.portfolio.auto <true|false>` 选择策略(默认 `true`)。
自动策略下 baseline 始终先运行,驱动依据刻意保持结构化的基线证据决定是否启动
后续 `gcell` 变体:连接数、焊盘数、细网格面积(`grid_width * grid_height`)、
轮次与密集总线跨越链路数。它不使用报告的 A* 节点数,因为 GPU 混合搜索会剪枝
搜索,并在不改变布线的情况下改变该计数;因此 GPU 搜索关闭或开启时会选中相同
的板。

当基线证据表明板子简单、不安全或代价过高时,自动策略跳过 `gcell` 变体,把首个
原因记录在 `routing.portfolio.auto_skip_reason`,并在 `variants_skipped` 中计数:

- **宽跨越密集总线**:`dense_bus_crossing_links >= 8`,与多引脚连接及共享
  G-Cell 结构门相同的 `WIDE_CROSSING_BUS_LINKS` 阈值。
- **连接很少的小板**:`connections < 24` 且细网格单元 `< 3,000,000`(共享
  G-Cell 小板门),除非基线至少需要 15 轮。深度基线协商证明小板并不简单;
  对该候选,自动策略只解除共享小板阈值(`min_connections = 0`、
  `min_grid_cells = 0`),同时保留宽总线与粗规划代价门。
  单轮小板保留在基线上,因为其加权代价差异属于平局打破噪声,第二条布线几乎
  无法回本。
- **连接数超过 100**、**焊盘数至少 250** 以及 **过度工作的中等板**
  (`connections >= 24`、`passes >= 10`、细网格单元 `< 3,000,000`):全量基线
  扫描显示这些板会出现大量过孔增加、额外轮次或墙钟时间翻倍,或属于高扇出板,
  粗规划会与扇出竞争。
- **基线轮次过多的大板**:网格至少 3,000,000 单元且 `passes >= 20`(0496
  形态);在那里再跑一次完整布线需要数分钟,因此即使跨越计数变化,自动策略
  也让它留在基线上。

自动跳过门不会覆盖显式选择:当配置选项已启用 G-Cell(`gcell_enabled=true`)时,
G-Cell 候选总会在 baseline 之后运行(不带竞赛的独立 G-Cell 需要
`portfolio_enabled=false`)。

启用竞赛且 `--router.portfolio.auto=false` 时为 **always** 模式:运行每个选中
变体并按得分选出冠军。禁用竞赛(`--router.portfolio.enabled=false`)时走单次
布线代码路径,除选项回显外输出不变。解析后的策略在
`requested_options.portfolio_policy` 中报告(`off`、`auto` 或 `always`),
`routing.portfolio.auto_mode` 与 `auto_skip_reason` 描述自动决策。

每个变体都走与单独调用相同的单次布线路径,包括同网格顺序重试、自适应细网格
细化、焊盘逃逸降宽与优化器。每个变体开始前会重置线程本地 GPU 建图策略状态,
结束后按单独布线相同的方式聚合该变体的 `GpuStatus`,因此 `auto`、`always`、
`off` GPU 策略与建图计数都与单独运行该变体一致。变体在调用线程上顺序执行:
配置的线程预算不会倍增,同一时刻只有一套障碍图与工作线程搜索池存活,也不会
创建嵌套线程池。因此预检内存估算不倍增障碍图或搜索缓冲;它为每个额外选中
变体预留一个保留结果,用于下一个候选运行期间保留的冠军铜。

非获胜候选在 `RouteControl::for_probe()` 下运行:共享真实截止时间、取消与停止
标志,但不发出进度、轮次或快照回调。所有有资格的候选结束后,冠军按
`(routed 降序、repair_recovered 升序、route_cost 升序、variant_index 升序)`
选出,绝不按耗时选择。`route_cost` 是最终铜(含 fanout 与 teardrop 走线)的
曼哈顿长度之和,加上过孔数乘以基准网格间距与 `optimizer_via_penalty_pitches`
的乘积;所有变体使用同一基准过孔惩罚,因此若某变体改变网格间距,直接比较前
需要先做代价归一化。`repair_recovered` 统计仅由最后一段窗口或密集总线修复
恢复的连接数。

只有已完成的变体才有资格,且 baseline 始终第一个运行。若后续变体被截止时间、
优雅停止或取消打断,竞赛停止并返回最佳已完成冠军,结果报告停止状态,并在
`routing.portfolio.stop_reason` 与 `champion_completed: true` 中记录;若
baseline 自身被打断,则保留其部分结果与状态。这与单次布线的细网格细化/降宽
路径一致:它们也返回停止状态并保留最佳已完成状态,同时保持硬取消不写输出。
达到 `max_variants` 且所有选中变体都完成,属于正常的 completed 竞赛。对于
固定输入、选项集合、线程数与非约束预算,选择是确定性的;与单次布线 partial
路径一样,在真正约束的墙钟截止时间下,哪些工作能先完成可能依赖机器速度。

只有冠军通过真实控制上报:其轮次摘要通过轮次进度回调重放,发出一次终止布线
进度事件,并向检查点接收器提交一次冠军铜的最终 `RouteSnapshot`。非获胜者不会
写检查点或进度,因此检查点只包含冠军;在长板上,检查点接收器在整个竞赛结束前
不会收到实时最佳快照。选择使用布通连接、修复恢复数与加权布线代价,不包含 DRC:
布线合法性未变(G-Cell 引导只是软惩罚),DRC 仍是布线后检查。布局快速探测会
关闭组合竞赛;启用该选项的完整布局布线仍正常竞赛,布局与检查点仍不能同时
启用。顶层布线统计(`routed`、`nodes`、`passes`、`gpu_maps`、优化器计数、
`rounds`、`gcell`)描述冠军;逐变体结果与汇总工作量位于 `routing.portfolio`。
逐变体的 `gpu_search_*` 计数与 `total_gpu_search_*` 总计记录 GPU 混合搜索工作量;
顶层 `routing.gpu_search` 仍描述冠军,`gpu_search_ms` 仅用于诊断,绝不参与选择。

选择假设各变体的布线器报告结果在物理上连通且 DRC 干净:它比较布线器自身的
`routed`、`repair_recovered` 与加权 `route_cost`,不会对导出的 SES 重跑连通性
或 DRC 检查。因此,若布线器缺陷把某连接报告为已布通、却输出空路径或断开的
铜,该比较无法发现;这类缺陷应在源头修复,并在启用后配合布线后 DRC/连通性
检查验证。G-Cell 优化器单格候选保护就是一个例子:缺少它时,D3-B
`0003_sensorboard_DiffIR` 的 G-Cell 候选报告 32/32 布通且加权代价更低,但
实际留下一个未连接网络。

## 先前工作

批量流水线沿用 Freerouting。带单元历史代价和失败连接优先排序的协商拥塞轮
改编自 [ecto/vcad#357](https://github.com/ecto/vcad/pull/357) 中的
PathFinder 风格循环与 McMurchie/Ebeling 的 PathFinder 表述(FPGA 1995);
确定性的搜索步数上限和停滞保护机制参考了 Freerouting 上游工作
([#1340](https://github.com/freerouting/freerouting/pull/1340)、
[#1352](https://github.com/freerouting/freerouting/pull/1352)、
[#1335](https://github.com/freerouting/freerouting/pull/1335))。后续算法优化
引入了有界反向可达性剪枝(经典双向迷宫搜索剪枝)、确定性路径状态循环检测与
无拆线早停(受本地 Freerouting 参考实现中的拆线代价、rip-up 记忆与
board-history 停滞逻辑启发),以及两次自适应细网格重试(多分辨率网格布线),
但都直接实现在本仓库的整数网格模型中,没有移植其代码。Topor 与 pcb-rnd 等
无网格拓扑布线器使用了不同的搜索结构,经过调研但未移植。

作为两层细网格、并行冲突重搜与四轮协商上限的设计参考,还对照了
[KRT](https://github.com/drandyhaas/KiCadRoutingTools) 的 finer-grid-rung、
history-congestion/last-mile 说明,以及
[OrthoRoute](https://github.com/bbenchoff/OrthoRoute) 的自适应参数研究。这些
思路在本仓库中独立实现,未内置外部布线器源码。

布局微调搜索同样沿用已有工作,而非提出新的布局算法。
[TraceMaker 的 placement
closure](https://github.com/DingoOz/TraceMaker/blob/a094810f37f86bfaffc489b730796ae2a684fff9/docs/how-to/placement-closure.md)
先布线,再以布线器作为裁判对未锁定器件尝试有界移动;
[KiCadRoutingTools](https://github.com/drandyhaas/KiCadRoutingTools) 使用
布线 → 诊断 → 移动 → 重布的循环,并限制最大位移、保持锁定器件;
[kicad-tools](https://github.com/rjwalters/kicad-tools/blob/main/docs/guides/placement-optimization.md)
从当前布局热启动,并有 route-check 接受路径。
[KiCad Autoplacer](https://github.com/ivarhak/Kicad-Autoplacer) 以及 Eremex
TopoR、Pulsonix、Allegro、Altium 等商业工具把预摆放/锁定器件、禁布区和朝向
约束纳入布局问题。这里的布线器在环搜索使用有界局部移动集合、显式固定列表、
字面合法化门槛,并直接以现有网格布线器作为适应度;试验日志与 D* 数据集是我们
的验证协议,因为 PCBWorld 本身固定布局且没有发布布局基线。该一般思想也对应
VLSI 的 detailed/ECO placement 与 macro legalization,并适配到 PCB 间距与
KiCad 原生流程。

## 限制

- 没有几何推挤式 shove:冲突通过拆线重布与优化器重布/拉直解决。通用
  `fanout` 使用启发式环形搜索;可选的基于几何的 `bga_escape` 阶段为检测到的
  类 BGA 阵列提供径向、外环优先的逐焊盘逃逸/fanout,但仍没有联合 BGA 过孔场/
  层分配规划器,也不检测旋转(非轴对齐)阵列。teardrop 是加宽直线段,不是渐缩
  多边形。
- 差分对不是作为一个同步耦合整体布线。提供显式 `rurouting-diff-pairs/1`
  元数据时,差分对线宽、先导优先排序与跟随网络软距离带引导叠加在普通单网 A*
  之上,较短网络由通过 DRC 的蛇形后处理等长;声明间距不得超过两网之间的网类
  间距,声明线宽不得超过网类线宽,多引脚或明显不对称的差分对可能残留 skew 或
  耦合比例偏低,报告会如实展示而不是隐藏。
- 不支持以初始 `.ses` 会话作为布线输入;`.ses` 只作为校验输入接受。校验器共享
  精确的 `src/drc.rs` 几何引擎,不实现第二套 DRC。它要求 `library_out` 与设计的
  过孔焊盘栈一致,翻面只报告不重建;在 `--ses` 模式下,被改动的固定铜条目同时按
  会话在原板上新增的铜处理(并报告为不匹配)。由于应用路由已解析的 DFM 默认值,
  密集过孔区域可能产生 KiCad 默认 DRC 不检查的过孔钻孔间距发现(例如 0.4.0
  `0496` 的 SES 在默认 250 um 钻孔间距下);这是 DFM 策略差异,不是 SES 漂移。
  `.kicad_dru` 会解析
  `NetName`/`NetClass` 条件,其他条件项保守地应用规则;`.kicad_pcb` 读取 setup
  下限、铜皮间距下限与顶层铜层 `gr_text` keepout,但不建模热焊盘、反焊盘拓扑、
  铜皮区域或封装内文字。`.json` 读取器期望 Freerouting 的 `KiCad` JSON 模式,
  不是把 `.kicad_pcb` 改名为 `.json`。
- 已有走线被视为固定铜;布线器不会优化已有走线。
- 除非启用 `--router.placement.enabled`,否则器件布局固定。可选搜索只对现有
  布局做有界小范围细化,不移动锁定/固定器件,不翻面,仅在显式请求时旋转;
  它不是全局自动布局器,不把封装 keepout 与移动器件关联,不移动已有铜,且
  不能与检查点同时启用。`quick` 模式的候选探测是近似评估,最终完整布线比较
  用于防止回退;但布局合法化只是完整 DRC 的几何近似(例如用焊盘包围盒与
  轮廓、keepout 形状零间距检查,不检查平面或 KiCad 全部封装规则)。
- 默认的 45 度规则在路径构造与优化时即强制执行。正交/45 度风格清理是额外的
  可选纯几何处理:只在一段或两段正交/45 度捷径清晰时改写走线,可能增加线长
  或弯折,不改变布线决策与过孔数量。
- 过孔 DFM 钻孔检查只覆盖已解析钻孔数据的 padstack;DSN 没有
  `via_drills_um`、`default_via_drill_um` 或补充文件钻孔数据时会报告
  `via_drill_unknown`,无法检查钻孔间距。入盘与接触焊盘检查针对 SMD 焊盘,
  不覆盖通孔焊盘钻孔。
- `.kicad_pcb` 读取器会导入 setup 下限、铜皮间距下限、铜层文字 keepout/
  重灌提示以及逐封装/逐焊盘的局部间距覆盖。局部间距按元件引脚保存,在障碍图
  与 DRC 中作为保守下限应用到该引脚的所有层。Specctra padstack 用弦多边形
  近似圆角焊盘;过孔图保留 10 um 的保守几何余量,使放置的过孔也能避开 KiCad
  DRC 检查的精确圆角矩形边角。
- 禁布区间距被简化为禁布形状加半个走线宽度。
- 协商拥塞是基于网格单元历史代价的粗粒度启发式,不是完整的 PathFinder
  按资源占用协商,因此高密度板仍可能留下未布通连接。可选的
  `present_congestion` 在软搜索/拆线中为异网单元增加非负当前代价近似,
  (以及可选的基于走廊的过度占用历史),但不允许临时共享异网单元、不建模逐资源
  容量,硬搜索仍只走合法单元。它在具有交叉密集总线组的板上会自动关闭,
  因此 `0496` 及其他密集总线板保持基线不变;加门控前 `0496` 曾从 83/83
  Clean Pass 回退为 79/83,并出现 4 条未连通与 4 个 DRC 错误。该选项仍属
  实验性且默认关闭,过度占用历史反馈默认关闭
  (`present_congestion_history_step=0`),更高的权重或历史步进可能用墙钟时间
  换取拥塞规避(见[基准测试](benchmarks.zh.md))。单次搜索的
  `max_steps` 上限也可能让大规模搜索提前放弃。反向可达性剪枝有 100000 单元
  预算,也没有跨连接缓存;更大的不连通分量仍会回退 A*。自适应细网格重试
  针对自适应默认间距做最多 `max_grid_refinements` 层(默认两层)尝试,且只在
  布通数增加时替换当前结果;
  物理上无法进入的焊盘仍需显式更细的 `--router.grid_pitch_um`、fanout 或
  缩颈线宽支持(例如默认设置下 SMD demo 仍为 4/6、CONGFLOCK 为 5/10,而
  `Issue558` 经过两层细网格后达到 94/94,但在验证容器上单线程需要约一分钟)。
- GPU 加速通过 `gpu` feature 进入默认构建,且需要支持
  `SHADER_INT64` 的 Vulkan/DX12 适配器;GPU 栅格化只覆盖障碍图,且默认遵循
  `auto` 建图策略(早期建图与窗口外映射留在 CPU;`always` 恢复无条件尝试)。
  A*、拆线重布、优化器、DRC 与 SES 仍为 CPU 代码,平面在 GPU 栅格化之后由
  CPU 应用;feature、适配器或 GPU 限制不可用时回退 CPU/rayon。当前不支持
  CUDA/OpenCL 后端或多 GPU 拆分。GPU 混合搜索通过
  `--router.gpu.search_policy=auto` 默认启用(`--router.gpu.search_enabled` 是总
  开关,默认 true):`auto` 只对网格层单元数至少 2,500,000 或连接数至少 40 的板
  计算精确反向 cost-to-go 场;`always` 尝试超过 `gpu_search_min_nodes` 的每次搜索,
  `off` 关闭。默认 `prune` 模式保持 CPU A* 路径与平局顺序,`path` 提取为实验性,
  因为其固定平局顺序曾改变 `0599`/`0496` 的协商结果。`auto` 在一次性引擎初始化
  前跳过小板;在 `always` 下小板可能承担该开销,单个引擎互斥锁会串行化并发 GPU
  场;平面目标、引导、粗粒度 G-Cell 引导与当前拥塞搜索会回退 CPU。
- 粗粒度 G-Cell 引导为可选实验特性,只增加有限的走廊惩罚:没有粗层偏好、过孔
  容量资源、混合线宽需求加权、跨重试的计划缓存或运行中重规划,且在宽网类板上
  粗网格可能被加粗到 1.0-1.5 mm。由于它会改变详细轮次轨迹,启用变体在某些板上
  可能增加 A* 节点数或丢失连接;除非逐板对比或组合竞速支持,否则请保持关闭。
- MCP HTTP 是无状态且仅返回 JSON:没有 SSE 流、会话/断点续传、服务端发起请求、
  OAuth/OIDC 或内置 TLS。远程暴露应使用 TLS 反向代理并设置
  `RURUTING_MCP_TOKEN`;协议仅支持 2025-06-18(请求其他版本时会协商到该版本)。
- 组合竞赛默认为自动模式且顺序执行:变体不在独立核心上并行,同一时刻只有一套
  障碍图/搜索池。自动策略在 baseline 之后决定是否运行 G-Cell,只在结构上困难
  的板上运行;但未被跳过的选中变体都会执行完整布线,因此 always 模式
  (`portfolio.auto=false`)会使每块板的工作量翻倍,预检内存也为每个选中变体
  预留一个保留结果。选择只使用布通连接、修复恢复数与加权布线代价(不含 DRC 项),
  `route_cost` 假设共享基准网格间距,且进度/检查点回调只由冠军发出(仅一次
  最终快照,而非竞赛期间的实时最佳)。选择假设各变体的布线器报告结果物理连通
  且 DRC 干净;它不会对导出的 SES 重跑连通性或 DRC。当前注册表提供 `baseline`
  与 `gcell`;PathFinder 与 copper-attach 候选因实测结果混合或退化而未注册。
