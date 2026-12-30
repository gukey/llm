# Changelog

本文件记录 `gukey/llm` 自维护增强版（`llm-yak` 分支）的对外发布变更。上游基线版本与增强修订号规则见 [docs/维护手册.md](docs/维护手册.md)。

## v0.7.2-2

- 新增原生 `/perf`，提供任务统计、运行中查询、工具排行、模型选择原因和时间轴，并可导出 JSON。
- 区分墙钟、累计与并行重叠时间。任务结束前已发出的请求全部计数，仍在处理的请求会标记为未完成。
- 保持官方 `v0.7.2` 基线，维护修订递增至 2。Windows 单文件由维护版 Release 提供。

## v0.7.2-1

- 同步上游插件搜索、独立暴露和启动策略，以及可选的历史输入搜索和压缩前缀示例。
- 保留默认自动模型路由和增强压缩引擎。新增路由状态快捷命令 `/r`，支持 Low 的模型生成内置摘要时优先使用 Low。
- [上游同步差异](docs/upstream-changelog/v0.7.2.md)

## v0.7.1-3

- DeepSeek Flash 在没有显式思考偏好时默认使用 Auto。会话、目录和全局的手动档位仍可覆盖自动分流。
- 在模型菜单中选中 DeepSeek Flash 后即可开始对话。Windows x64 安装文件见 [GitHub Release](https://github.com/gukey/llm/releases/tag/llm-yak-v0.7.1-3)。

## v0.7.1-2

基于上游 `v0.7.1`（`34a3e6f`），增强修订号为 2。Windows x64 下载与校验文件见 [GitHub Release](https://github.com/gukey/llm/releases/tag/llm-yak-v0.7.1-2)。

- DeepSeek Flash 新增 `/thinking auto`。简短问答、翻译和总结选择 Low，编程、排查和复杂任务选择 High。连续工具调用时沿用当前任务的档位，累计两次工具失败后升到 High。新任务重新判断。
- 自动分流使用本地规则，最高选择 High。用户仍可手动固定 Low 或 High。遇到带有工具调用但缺少思考记录的历史时，自动模式关闭思考以兼容 DeepSeek 的历史回放要求。
- 本地模拟接口覆盖 Low、High、任务间档位重置、手动覆盖和工具失败升档。分流测试使用模拟服务。

## v0.7.0-10（2026-12-26）

对应上游基线 `v0.7.0`，发布标签 `llm-yak-v0.7.0-10` = `9ce494e`（2026-12-26 正式发布，`fork-release` run `51821641645` 全绿）。CI Windows MSVC 正式资产 `yak.exe` 6,673,408 字节，SHA-256 `e65b6f7de30370d48a78156ec87e643ff54cef97df60a7a5c34abd9d8a3b144b`；Release 同时发布图标三件套。本版包含 v0.7.0-9 正式版之后的全部补充整改，并新增 Yak 图标与附件长期可靠性收尾；已发布的 `llm-yak-v0.7.0-9` 标签与资产保持不变。

### 图标与构建

- 使用用户提供的牦牛线稿重新生成高清图标：紧贴主体裁切、最大化显示（牛身宽度约占图标宽度 96.5%），平滑放大到 2048/1024，输出 16/24/32/48/64/128/256 多尺寸 ICO，保留白底原图风格。
- 图标资源纳入 `assets/`（`yak-icon.ico`、`yak-icon.png`、`yak-icon.svg`），不依赖本机绝对路径。
- 新增纯 Rust `build.rs`：在 Windows x86_64 构建阶段把 ICO 转换为标准 COFF `.rsrc` 对象并交给链接器，不依赖 `rc.exe` / `windres`，GNU 与 MSVC 工具链均可嵌入；非 Windows 目标直接跳过，不影响 Linux/macOS 构建；保持单 EXE、无新增运行时依赖。
- 新增 `.github/check_exe_icon.py` 并在发布/同步工作流中校验生成的 EXE 确实包含 7 个尺寸的 `RT_ICON` / `RT_GROUP_ICON` 资源且载荷与 ICO 一致。
- Release 资产追加 `yak-icon.ico`、`yak-icon.png`、`yak-icon.svg`。

### 版本与发布

- 增强修订号由 `9` 提升为 `10`：`src/version.rs`、`.github/upstream-baseline.json`、README、维护手册、CHANGELOG、版本更新说明与测试验收报告统一为 `v0.7.0-10`；`yak --version` 输出 `yak, version 0.7.0-10`。
- 新标签 `llm-yak-v0.7.0-10` 从 `llm-yak` 分支发布；`llm-yak-v0.7.0-9`（`bf0b7f9`）标签、Release 与资产不移动、不覆盖。

### 附件管理与长期运行

- 包含 v0.7.0-9 发布后的补充整改：基于会话引用与状态的附件生命周期（`tmp/attachments/registry.json`）、原始图片会话副本、Ctrl+U/Ctrl+C 草稿语义、Alt+V 备用剪贴板粘贴、长文本附件与 `read` 工具按需读取。
- 注册表写入增加进程内互斥 + 跨进程文件锁串行化，修复同进程多线程并发写 registry 可能相互覆盖的风险；新增损坏注册表保守跳过测试与 8 线程并发无损测试。
- 完成 100/500/1000/5000 会话规模的交互启动、首次输入、内存、CPU、附件扫描与 registry 读写性能审计；5000 会话启动约 0.45s、RSS 约 10.8 MiB、5000 条 registry（685 KB）粘贴端到端仍约 7ms，未发现需要重构的性能问题。
- 完成 8 个 Yak 进程并发创建附件审计（8 条 registry 记录、8 个会话副本、JSON 完整）与异常退出遗留附件分析：`draft`/`sending`/`failed`/`legacy` 继续保守保留，不增加统一时间阈值误删，不新增后台轮询或常驻线程。

### 验证

- `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`（793 单元 + 13 集成通过 / 0 失败 / 9 ignored）、`cargo build --release --locked` 全部通过。
- 9 个 Windows 原生 conhost 套件与 9 个 Python/插件/E2E 套件全部通过；`check_exe_icon.py` 校验 7 个尺寸载荷一致。
- 真实 DeepSeek 小规模验收通过：多轮中文、长文本附件 `read` 工具读取、真实 PNG 图片识别、流式输出期间追加指令；7 次请求，输入 28,153 / 输出 1,089 Token。
- 详见 [docs/版本更新说明-v0.7.0-10.md](docs/版本更新说明-v0.7.0-10.md)、[docs/测试与验收报告-v0.7.0-10.md](docs/测试与验收报告-v0.7.0-10.md) 与 [docs/能力基线-v0.7.0-10.md](docs/能力基线-v0.7.0-10.md)。

## 历史版本

- **v0.7.0-9**：Windows 原生控制台中文输入/长会话/长文本粘贴/图片粘贴修复；发布后补充附件引用感知生命周期、Ctrl+U/Ctrl+C 语义与 Alt+V 备用粘贴。详见 [v0.7.0-9 版本更新说明](docs/版本更新说明-v0.7.0-9.md)、[测试与验收报告](docs/测试与验收报告-v0.7.0-9.md)。
- **v0.7.0-8**：压缩收益门槛、真实 DeepSeek 抽样验收与 Windows 控制台专项。详见 [v0.7.0-8 版本更新说明](docs/版本更新说明-v0.7.0-8.md)、[测试与验收报告](docs/测试与验收报告-v0.7.0-8.md)。
- **v0.7.0-7**：上下文压缩与持久化、用量统计、多 Agent、权限与操作审计等基础增强能力。详见 [发布前稳定性收尾报告](docs/发布前稳定性收尾-v0.7.0-7.md)。
