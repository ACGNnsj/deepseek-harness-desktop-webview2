# G3 收口定稿：批次、门槛、不做清单与交接

## 基线与证据
- 基线：远端 main 93f8fb78（v0.35.7），本地等价树 HEAD 7ecd6805。
- 证据一（F1/#98）：01-entry-runtime-and-ipc.md @4f1b63ab —— P1 三证收口；P3 发起窗口 3→2 次 IPC；P4 逐条三件套消除为 120ms/200 条一批；启动两段代码自 2026-10-29 未变，12-08 六样本 context_ready 中位 280ms 沿用。
- 证据二（F2/#96）：02-disk-growth.md @54694f9a —— guest 现存 0，泄漏三窗定位；dependencies 合计 3808.49MiB，prune 应删未删 rc.3+rc.4=1331584044 字节，静默双门定位。
- 证据三（F3/#95）：03-alpha2-and-payloads.md @9402c2f6 —— alpha.2 桌面侧仅 appearance.tsx +1 行；main-*.js 800.86kB 超默认警告无回退证据；拖拽 base64 膨胀在 guest 子模块跨仓；clipboard 先全图解码再缩。

## 已拍板决策（Q1-Q22）
- 目的地与范围（Q1-Q4）：证据化规格，图内不改代码；远端 main 93f8fb78 基线，本仓 Wry 发布形态，Windows 优先；启动/IPC日志/包体积/磁盘累积四类可测指标，先测后进批次。
- 旧图关系（Q3）：复用 #40 作历史证据抽样复核，P1 只做产物复核。
- guest 策略 #99（Q1）：保持现语义——非共享释放即删、共享保留登录态；只补孤儿启动清扫、创建失败清理、删除失败记日志；不全保留、不设配额 LRU。
- 槽位回收 #97（Q2-Q6）：目录型槽纳入自动回收（非当前/未占用/超保留数）；prune 记候选数与跳过原因及删除结果，占用跳过本轮下次再试；悬空 alpha.2 tag 启动校验清标记回落、不自动下载；dsh-src 约 657MB 维持手动卸载；SLOT_PRUNE_KEEP=2 不变。
- 冷启动（Q7/Q19）：规格验收前有人值守补测十次定门槛，不阻塞其余批次；阈值规则为中位比较——补测中位超旧中位 280ms 的 50% 才立项优化，绝对值补测后回填规格，不在本图写死。
- 设置与日志（Q8-Q10）：setting_updated 直消费 payload 立项；批内逐条格式化不立项；P1 接受三证收口不做解包。
- 包体与构建（Q11-Q13）：main chunk 不拆、阈值不动列观察；shell inlineDynamicImports 改 codeSplitting:false 立项；Windows 补 rust-cache 对齐单独立项。
- 载荷读取（Q14-Q16）：read_run_logs 改 seek 尾读立项；clipboard 解码前取 DIB 尺寸早缩立项；拖拽流式跨仓不纳入本图实施。

## 实施批次（Q17）
- A 低风险配置与读取：shell 改 codeSplitting:false；Windows workflow 补 rust-cache；read_run_logs 改 seek 尾读。冷启动补测在 A 批前有人值守时做，只定门槛。
- B 磁盘回收：guest 孤儿启动清扫与创建失败清理、删除失败留痕；目录型槽纳入 prune 与跳过留痕；悬空 tag 清标记回落。
- C 运行时小修：设置直消费 payload；clipboard 解码前尺寸早缩。
- 三批互相独立验收，可任意顺序实施；B 批预期回收 rc.3+rc.4 约 1.33GB。

## 验收门槛（Q18，同口径复跑，不设体感标准）
- prune：复跑 disk-measure.ps1 见 rc.3/rc.4 回收量，prune 日志含候选数、跳过原因、删除结果。
- guest：清扫后无存活租约孤儿清零，共享 profile 与活跃租约保留，创建失败不留空目录，删除失败有日志。
- 设置：发起窗口不再恒多一次重读，以单测计数核验。
- 日志尾读：只读尾部字节，不整文件读入。
- clipboard：超大位图在解码前被尺寸门拒绝或早缩，不再出现整图 RgbaImage 峰值。
- 冷启动：按 Q19 中位比较规则判定。

## 不做清单（Q21）
- 批内逐条 stdout 格式化计量（有新证据再开）。
- P1 安装包解包逐文件核验。
- main chunk 拆分或调 chunkSizeWarningLimit。
- 拖拽大图跨仓 guest 流式改造（登记为跨仓前置观察项）。
- dsh-src 自动回收（只登记手动可回收）。

## 交接（Q20/Q22）
- 本定稿后另立规格票（规格容器 + 按 A/B/C 批次拆实施票，父级挂规格不挂地图 #94），规格引用三份报告与本定稿。
- 规格落票后关闭地图 #94；功能地图 #86 不在此轮动。
