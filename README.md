# Yak 自维护增强版

<img align="right" src="assets/yak-icon.png" width="96" alt="Yak 图标">

基于原作者 [imjiaoyuan/yak v0.7.0](https://github.com/imjiaoyuan/yak) 开发。本分支是 `gukey/llm` 的独立维护分支，加入了思考强度快捷选择、任务运行期间实时追加指令，以及二进制内置并默认启用的 `providers` 与 `export` 插件；修订 7 进一步加入上下文自动压缩与持久化、会话 Token/缓存/费用统计、进程内多 Agent 协同、默认完整授权与可选权限模式及操作审计。发布前收尾进一步完善七种语义状态、压缩生命周期与防抖、带持有者信息的会话锁回收、协作取消与 worktree 保护、跨工具写入协调和逐请求用量账本。修订 10 正式集成用户提供牦牛线稿的高清图标（Windows 构建期嵌入 EXE）并完成附件管理长期运行审计与并发可靠性收尾。

- [main 分支](https://github.com/gukey/llm/tree/main)：同步原作者代码。
- [llm-yak 分支](https://github.com/gukey/llm/tree/llm-yak)：自维护增强版完整源码。
- [上游 PR #4](https://github.com/imjiaoyuan/yak/pull/4)：向原作者提交的两项交互改进。

## Windows 下载

**[下载 yak.exe（v0.7.0 增强版修订 10，Windows x64 正式发布，内嵌 Yak 图标）](https://github.com/gukey/llm/releases/download/llm-yak-v0.7.0-10/yak.exe)** · [SHA-256 校验文件](https://github.com/gukey/llm/releases/download/llm-yak-v0.7.0-10/yak.exe.sha256)

[版本更新说明](docs/版本更新说明-v0.7.0-10.md) · [最终测试与验收报告](docs/测试与验收报告-v0.7.0-10.md) · [工程能力基线](docs/能力基线-v0.7.0-10.md) · [CHANGELOG](CHANGELOG.md) · [正式 Release](https://github.com/gukey/llm/releases/tag/llm-yak-v0.7.0-10)。`llm-yak-v0.7.0-10` 已于 2026-12-26 正式发布，发布工作流 `fork-release` run `51821641645`（verify/test/windows-build/release）全绿；CI Windows MSVC 正式资产 `yak.exe` 为 **6,673,408 字节**，SHA-256 **`e65b6f7de30370d48a78156ec87e643ff54cef97df60a7a5c34abd9d8a3b144b`**（`yak.exe.sha256` 为 74 字节且匹配），下载后复核 `--version` 输出 `yak, version 0.7.0-10` 且 `check_exe_icon.py` 验证 7 个尺寸图标载荷一致。Release 同时附带高清图标 `yak-icon.ico`（41,306 字节，SHA-256 `dcbb18c67dc8bb555f91b156a2ae78b48e8fa541ca75b5d0fe41fe9fe9b455d9`）、`yak-icon.png`（122,553 字节，SHA-256 `7de71317b81a34c474da9b5b7a25bc6d88ad29691aeb29d61eb0c3a247ad8878`）、`yak-icon.svg`（163,571 字节，SHA-256 `f594e46a08cfd6125815c0027038a3004615d831b03e44a4bdada86ba800860f`）。本机 GNU 候选 `target/release/yak.exe` 为 5,477,376 字节，SHA-256 `4b33a2241202e2b5d302718b4bf9dc58c9fc9c54c0655be0b6b8197b6a647be3`。历史版本 `llm-yak-v0.7.0-9`（`bf0b7f9`，6,481,408 字节，SHA-256 `afe98d7e0d499282a435db936c370540ae3398b7429644408b87a643a09882ee`）、`llm-yak-v0.7.0-8`、`llm-yak-v0.7.0-7` 标签与资产保持原样，未移动。

在 CMD 或 PowerShell 中运行 `yak.exe` 即可进入交互模式；`yak --version` 会显示增强版版本号（当前正式版本 `0.7.0-10`，即上游基线 `0.7.0` + 增强修订号 `10`）。已有配置、会话及插件可以继续使用，插件仍需遵循上游版本的迁移说明。

增强版更新请使用 `install-llm-yak.ps1`（默认只从本仓库的 `llm-yak-v*` 发行获取，不会用原作者官方版本覆盖增强版）：

```powershell
powershell -ExecutionPolicy Bypass -File install-llm-yak.ps1
```

## Linux x86_64 下载（Debian 13，历史 v0.7.0-8 资产；v0.7.0-10 当前仅发布 Windows x64）

**[下载 Linux tar.gz（Yak v0.7.0-8，glibc 2.17 基线，Debian 13 实测）](https://github.com/gukey/llm/releases/download/llm-yak-v0.7.0-8/yak-v0.7.0-8-linux-x86_64-debian13.tar.gz)** · [SHA-256](https://github.com/gukey/llm/releases/download/llm-yak-v0.7.0-8/yak-v0.7.0-8-linux-x86_64-debian13.tar.gz.sha256)

同一 Release 还提供单独 ELF `yak-linux-x86_64-v0.7.0-8`（5,411,736 字节，SHA-256 `9e74f45e4c409c68b9199ae7f64eca8b6d8c6ba10e6a26d7d39c1a59a246bd00`）。压缩包内保留 `0755` 权限并含 `yak.sha256`、`README.txt`；在 Debian 13.8（trixie，glibc 2.41）容器中对精确二进制实测 `ldd`、`--version`、`--help`、RPC 会话启动与退出通过。详见 [Linux x86_64 说明](docs/Linux-x86_64说明-v0.7.0-8.md)。Windows 正式资产与 `llm-yak-v0.7.0-8` 标签保持不变。

维护、上游同步、冲突处理、回归测试与回滚流程见[中文维护手册](docs/维护手册.md)。

### 内置 providers 与 export 插件

本分支的二进制自带上游 0.7.0 移出核心的 `extensions/providers` 插件（`/login`、`/logout` 及全部服务商预设）和 `extensions/export` 插件（`/export` 会话导出），并在首次会话启动前自动释放到 `%USERPROFILE%\.yak\extensions\providers`、`%USERPROFILE%\.yak\extensions\export`（设置了 `YAK_USER_PATH` 时为 `$YAK_USER_PATH\extensions\...`），默认启用，无需再手工复制文件。只装一个 `yak.exe` 即可直接使用 `/login` 配置服务商和默认模型，并使用 `/export` 导出当前会话。

释放的内置文件由各插件目录下的 `.yak-bundled.json` 记录 SHA-256：后续二进制升级只替换未被用户修改的内置文件；用户自己维护或修改过的插件文件不会被覆盖。项目级 `.yak/extensions/<插件名>` 仍然优先于用户目录，`config.json` 的 `extensions.disabled` 也仍可显式禁用插件。该功能需要本机 `PATH` 中有 Python（插件只用标准库），与上游 `providers`、`export` 插件的要求相同。

## 功能一：任务运行期间实时追加指令

采用类似 Codex CLI 的自然连续对话布局：状态栏与可编辑输入栏始终紧跟在最后一条对话/工具内容之后，而不是强行吸附到终端窗口底部。内容尚未填满窗口时，剩余空白留在输入栏下方；随着模型流式输出、工具执行或新内容产生，状态栏和输入栏被内容自然向下推动；当内容达到窗口高度后进入正常滚动模式，状态栏与输入栏自然到达窗口底部。新一轮对话紧接上一轮结束位置开始，终端尺寸变化时重新计算布局；用户主动向上滚动查看历史时，后台流式输出会暂存待用户回到底部后再刷新，不会主动拉回底部。用户随时可在输入栏输入补充要求、纠正方向或修改任务目标，按回车提交，流式输出不会丢失正在编辑的内容。

状态栏根据真实任务生命周期切换，仅圆点与状态名使用对应颜色；思考强度、分隔符等辅助信息为低亮度灰色，不使用闪烁、渐变或彩色背景：

| 状态 | 含义 | 颜色 |
| --- | --- | --- |
| `Ready` | 空闲 | 灰色 `#9CA3AF` |
| `Thinking` | 思考中 | 蓝色 `#60A5FA` |
| `Running` | 任务执行中 | 绿色 `#22C55E` |
| `Waiting` | 等待模型响应 | 黄色 `#EAB308` |
| `Compacting` | 上下文压缩中（自动/手动/溢出强制压缩统一） | 紫色 `#C084FC`，256 色 `141` |
| `Interrupted` | 任务已中断 | 橙色 `#F97316` |
| `Error` | 执行异常 | 红色 `#EF4444` |

支持真彩色的终端直接使用以上 RGB，其余 ANSI 终端回退到最接近的 256 色。底部不再常驻快捷键提示，完整说明统一通过 `/help` 查看。

已接受的补充消息按提交顺序在安全执行节点注入当前任务。正在执行的工具可以正常结束，尚未执行的工具计划会依据最新指令重新评估。模型准备结束时如果还有追加消息，会继续当前任务，直到处理完毕。

| 操作 | 效果 |
| --- | --- |
| 普通输入 + Enter | 向当前任务追加指令 |
| `/next <新任务>` | 等当前任务完成后执行独立新任务 |
| `/thinking <强度>` | 运行期间调整下一次模型请求的思考强度 |
| Esc / Ctrl+C | 中断当前任务，保留待处理输入；选择器打开时 Esc 取消选择 |

RPC 客户端可以通过 `steer` 追加指令，使用 `task_id` 和 `message_id` 关联当前任务及去重。显式的 `follow_up` 用于独立后续任务。

![实时追加指令与底部输入栏](docs/assets/maintained-steering.png)

*从实际 Windows 原生控制台缓冲区捕获。状态栏和输入栏紧跟内容之后并随输出自然下移，空白始终留在输入区域下方。*

## 功能二：思考强度快捷选择

DeepSeek Flash 支持 `/thinking auto`。普通问答、简短翻译和总结使用 Low，编程、排查和复杂任务使用 High。同一任务遇到至少两次工具失败也会升到 High。自动模式最高选择 High，下一项任务重新判断。用 `/thinking low` 或 `/thinking high` 可手动固定档位。

1. 输入 `/th`，按 Tab 自动补全为 `/thinking`。
2. 按 Enter 打开当前模型的思考强度选择器。
3. 使用方向键选择所需强度，再按 Enter 确认。

运行过程中同样支持上述选择方式，可在同一任务中多次打开选择器。若旧选择器尚未确认，直接输入新的 `/th` 或其他文字会关闭旧选择器并回到输入编辑，Tab 始终将 `/th` 补全为 `/thinking`。当前请求正常完成，新强度从下一次模型请求开始生效；最后一轮才提交的设置会保存到后续任务。待生效强度会显示在状态行中，重复提交同一个强度不会进入任务队列。

每个对话会单独记住自己的思考强度（保存在会话线程与 `threads/thread-prefs.json`）：退出后重新恢复同一对话会自动沿用该对话的等级，不需要每次重新设置，也不会被其他对话或全局默认值覆盖；新建对话仍使用 `config.json` 中的全局默认值。

保留原有的 `/thinking <level>` 参数形式，并与 `/model` 共用模型能力选择逻辑。不同厂商和模型使用对应的思考强度选项，优先通过官方模型元数据获取能力信息，其余使用对应的预设配置。例如 DeepSeek 支持 low、high、max 等选项及显式关闭思考，GPT-5.5 则支持 none、low、medium、high、xhigh。

![思考强度选择器](docs/assets/maintained-thinking.png)

*实际 Windows 原生控制台运行截图。工具执行期间可在底部选择模型支持的思考强度。*

## 功能三：上下文自动管理与压缩

- **80% 自动触发**：根据模型窗口动态计算可用容量；默认在上下文占用达到窗口 80%（预留 20%）时触发压缩。`agent.compact_buffer` 可改预留（Token 数或百分比），`agent.compact_at_tokens` 可收紧阈值或设 `0` 关闭。
- **容量识别与保守估算**：依次使用模型级 `context_window`、Provider 选项、内置已知模型目录、Provider 插件 `model_info`（`codex` 以元数据为准）、`agent.context_window`；都没有时按保守的 **64K** 估算窗口工作，并在 `/context` 与底部状态栏用 `~` 明确标出估算。
- **分层压缩**：先折叠重复工具输出、裁剪超长过期结果、降级旧附件（不调用模型、幂等）；仍超限时再对较早对话做结构化摘要，保留最近约 20K Token 的完整尾部与当前任务上下文。切点只落在安全回合边界，绝不拆散工具调用与工具结果。
- **核心任务锚点**：无论摘要模型怎么写，核心都会确定性保留并跨多次压缩累积：原始任务目标、后续用户补充/限制、实际成功修改的文件、最近失败/错误；扩展替换摘要时同样附加。
- **自动恢复**：每次请求前检查，恢复超窗历史也会先压缩；Provider 返回上下文超限（含静默 usage 溢出）时强制压缩并重试当前任务；压缩失败保留原始历史并明确提示。
- **持久化与可恢复**：自动/手动压缩都会立即把“摘要 + 保留尾部”作为 Summary 开头的回合追加写入线程文件；原始回合仍完整保留在更早的 append-only 记录中。重启或 `/resume` 从摘要继续，不重放已折叠旧回合、不重复压缩。压缩就绪时若后台预摘要仍在运行，会等待并复用该次调用，避免重复付费。
- **命令**：`/compact [说明]` 立即压缩（可指定要保留的重点）；`/context` 查看当前占用、阈值、容量来源与估算组成。压缩期间状态栏显示紫色 `Compacting`（复用同一 live writer，不新增重绘线程），期间仍可输入，输入保留为草稿/追加；完成后立即刷新上下文容量并显示 `✓ 上下文压缩完成：104K → 28K（释放 73.1%）`，失败/取消保留原始上下文并显示明确原因。

详见[增强功能使用说明：上下文管理](docs/增强功能使用说明.md#2-上下文管理)。

## 功能四：Token、缓存命中与费用统计

- **统一用量模块**：适配 Anthropic、OpenAI Chat/兼容接口、Responses 与 Provider 插件 usage 帧；统一映射输入、输出、推理、缓存读取、缓存写入与未命中 Token，避免重复计数。
- **未知不填零**：Provider 未报告推理 Token 显示“未知”，未报告缓存统计显示“不支持”；缓存写入未报告时显示“未知/未报告”，本地估算与 API 实际用量明确区分。
- **缓存命中率**：仅按真实报告缓存字段的请求聚合 `缓存读取 / 输入 Token`；未报告缓存的请求不进入分母，不将公共前缀模拟值当作真实命中率。
- **会话累计与费用**：`usage/<thread>.json` 升级为兼容 v1 的逐请求账本（schema v2），记录 Provider、限定模型、请求时单价快照、各 Token 类型、耗时与本地估算费用；切换模型或改配置单价不会重算历史，旧版聚合只作 legacy 展示且费用未知。子 Agent 请求归集主会话并保留 scope 明细。
- **简洁展示**：底部状态栏保持 `上下文 ~32.4K/128K │ 缓存 92% │ Token 186K` 三段；`/usage` 查看当前模型、累计请求/Token/推理/缓存读写/命中率/未命中/耗时、按请求快照累计的费用、压缩次数与前后变化及逐请求明细。
- **缓存友好**：系统提示、工具定义及顺序、项目规则保持稳定；缓存锚点/Anthropic 显式断点/`prompt_cache_key`/`cache_ttl` 继续生效；低压力时不改写历史；先做免费裁剪再决定是否摘要，避免频繁压缩导致缓存反复失效。

详见[增强功能使用说明：Token、缓存与费用统计](docs/增强功能使用说明.md#3-token缓存与费用统计)。

## 功能五：轻量级多 Agent 协同

- **主 Agent + 子 Agent**：内置 `subagents` 工具在同一 `yak` 进程的 Rust 工作线程中运行子 Agent，复用同一 Agent 循环、工具和 Provider 适配器；子 Agent 拥有独立上下文，只把最多约 4000 字符的最终摘要返回主会话。简单任务由主 Agent 直接完成，不强制拆分。
- **调度**：支持串行、并行、`depends_on` 依赖图、单任务超时、取消、失败重试、结果汇总、批次 `token_budget` 与并发上限；默认并发 3、硬上限 8、默认禁止嵌套（`allow_nesting: true` 时也只多一层）。Ctrl+C 取消整个批次。
- **模型分配**：任务级 `model` > `agent.subagents.models[类型]` > 继承主会话模型；支持内置与 Provider 插件提供的模型类型。默认继承主会话 Provider 配置，不绑定任何厂商。
- **文件修改冲突控制**：重叠 `write_scope` 的任务串行；`write`/`edit` 按文件占用登记并在写完成后仍由活线程持有，主 Agent 与子 Agent 均不能重叠写同一路径；任意 `bash`（含 PowerShell/CMD）取得进程级独占写闸门，与所有结构化写入及其他 shell 串行，期间不靠解析命令字符串猜测写入范围。`worktree: true` 提供独立 Git 工作区/分支；只有确认干净且成功完成的 worktree 才自动移除，脏树、未跟踪文件、失败/超时/取消任务的工作树与分支一律保留并报告路径。写入闸门是进程内的，跨进程协调不在其范围。
- **任务追加与 `/next`**：运行中 Enter 补充仍进入当前主任务；`subagents` 批次返回后的下一个安全边界会处理补充并重新评估后续工作；`/next` 保持独立排队。主 Agent 在批次返回（所有子任务到达终态）后才继续最终回答。
- **界面与恢复**：子任务以 `Agent 1`、`Agent 2`… lane 显示阶段/状态，默认不展开完整输出；`/agents` 查看最近一批任务状态、耗时、Token、目标与结果摘要；任务板持久化到 `agents/<thread>.json`，重启把未完成的 running/pending 标记为 cancelled。

详见[增强功能使用说明：多 Agent 协同](docs/增强功能使用说明.md#4-多-agent-协同)。

## 功能六：默认完整授权、可选权限模式与操作审计

- **默认 `full` 完整授权**：普通读写、命令执行、编译测试、Git 与已配置工具无需逐条审批；不绕过 OS/账户权限、Provider 认证或外部工具自身授权。
- **可选模式**：`confirm` 对写文件与执行命令确认；`readonly` 只读分析，拒绝写/执行；`/permission` 查看与切换，写入 `config.json` 的 `agent.permission` 并持久化。子 Agent 严格继承主 Agent 的权限上限，`confirm` 子 Agent 无交互确认入口时直接拒绝需要确认的操作；`readonly` 子 Agent 保持只读。
- **目标校验不打断开发**：所有模式下直接拒绝明显误操作（不弹审批）：写入根目录/盘符根/目录/受保护系统目录（含 `..` 穿越），以及 `rm -rf /`、`~/*`、`$HOME`、盘符根、`Remove-Item -Recurse C:\`、`format`、`mkfs`、`dd of=/dev/...`、`shutdown`/`reboot`/`Stop-Computer` 等不可逆形态；普通 `/tmp/build` 清理不受影响。
- **可追溯审计**：`write`/`edit`/`bash` 每次调用（含失败与被拒原因）写入私有追加式 `audit/audit.jsonl`，记录时间、工具、层级、cwd、预览、脱敏截断参数、结果、原因与耗时；配置中的 API Key、auth token、常见 Token 形状与 Authorization/x-api-key 等标记自动脱敏；`/permission` 显示审计路径与最近 5 条记录。
- **已有 gate 插件继续有效**：`approval` 与 `blacklist` 扩展仍是独立的安全层；扩展 `deny` 优先，扩展 `ask` 与核心 `confirm` 合并为一次确认，扩展 `allow` 不能绕过核心 `readonly`/`confirm`。

详见[增强功能使用说明：权限模式与审计](docs/增强功能使用说明.md#5-权限模式安全校验与审计)。

## 源码与测试

- 同步候选 `0.7.1-1` 基于上游 v0.7.1（`34a3e6f`），包含 RPC V4 握手、目录级模型和思考参数及压缩 mock 稳定性修复，保留原生 `/thinking` 和最后 60 ms 补充窗口。候选已通过本地融合与回归，尚未提交或发布；下载区指向正式版 `0.7.0-10`。详见[上游同步记录](docs/upstream-changelog/v0.7.1.md)。
- 正式发布增强修订 **10**（2026-12-26 正式发布，标签 `llm-yak-v0.7.0-10` = `9ce494e`，发布工作流 `fork-release` run `51821641645` 全绿；CI 正式资产 `yak.exe` 6,673,408 字节，SHA-256 `e65b6f7de30370d48a78156ec87e643ff54cef97df60a7a5c34abd9d8a3b144b`；`llm-yak-v0.7.0-9` 标签 `bf0b7f9` 与资产保持不动）：新增用户提供牦牛线稿高清重制图标（紧贴主体裁切、牛身占图标宽度约 96.5%、2048 主图、ICO 16/24/32/48/64/128/256 七尺寸），资源纳入 `assets/`，由纯 Rust `build.rs` 在 Windows x86_64 构建期转换为 COFF `.rsrc` 嵌入 EXE，不依赖 rc.exe/windres，Linux/macOS 构建跳过，保持单 EXE 无新增运行时依赖；发布/同步工作流新增 `check_exe_icon.py` 校验嵌入载荷与 ICO 一致并上传图标三件套。本版包含 v0.7.0-9 全部能力及发布后补充整改：附件引用感知生命周期（`tmp/attachments/registry.json`、活会话/压缩后旧回合永久保留、删除会话 7 天、孤立 orphan 30 天、未发送移出 24 小时、草稿/失败/旧版保留、路径越界与符号链接/Junction 防护）、原始图片会话副本、Ctrl+U/Ctrl+C 语义、Alt+V 备用粘贴。新增加固：registry 更新与 GC 增加进程内互斥 + 跨进程文件锁；补充损坏 registry 不误删/不覆写与 8 线程并发无损 2 项单元测试；8 进程并发创建附件实测无丢失。完成附件长期运行审计：100/500/1000/5000 会话真实交互启动约 110/150/177/451ms、RSS 约 10.8MiB、首次输入 <5ms、5000 条 registry（685KB）粘贴约 7.0ms，不修改现有扫描实现；异常退出遗留 draft/sending/failed/legacy 保守永久保留（已知磁盘占用限制）。真实 DeepSeek 小规模验收通过（7 次请求，输入 28,153 / 输出 1,089 Token）。详见[版本更新说明](docs/版本更新说明-v0.7.0-10.md)、[测试与验收报告](docs/测试与验收报告-v0.7.0-10.md)、[工程能力基线](docs/能力基线-v0.7.0-10.md)与 [CHANGELOG](CHANGELOG.md)。
- 历史正式发布增强修订 **9**（`llm-yak-v0.7.0-9` = `bf0b7f9`，2026-12-25 发布，发布工作流 `fork-release` run `51811255611`；正式资产 `yak.exe` 6,481,408 字节，SHA-256 `afe98d7e0d499282a435db936c370540ae3398b7429644408b87a643a09882ee`）：修复 Windows 原生控制台中文输入光标跳动/异常重绘、IME `VK_PROCESSKEY` 阻塞、长会话上滚后输入不可见；长文本粘贴附件与 `read` 工具按需读取（默认 4000 字符/50 行）；图片粘贴（GDI/PNG 流/复制图片文件、多图混合、纯文本模型警告）。该标签发布后的补充整改（引用感知附件生命周期、Ctrl+U/Ctrl+C 语义、Alt+V、原始图片会话副本等）已正式纳入 v0.7.0-10；v0.7.0-9 标签/Release 资产保持未移动。详见[历史 v0.7.0-9 版本更新说明](docs/版本更新说明-v0.7.0-9.md)与[历史测试与验收报告](docs/测试与验收报告-v0.7.0-9.md)。
- 历史正式发布增强修订 **8**（`llm-yak-v0.7.0-8`）：在修订 7 的上下文压缩、用量统计、多 Agent、权限与审计基础上，增加压缩实际缩减收益门槛（无收益不应用、手动提示“当前上下文无需压缩”、摘要用量仍记账且不重复循环），并完成真实 DeepSeek 抽样验收与 Windows 原生控制台组合专项。详见[版本更新说明](docs/版本更新说明-v0.7.0-8.md)、[最终测试与验收报告](docs/测试与验收报告-v0.7.0-8.md)及历史 [v0.7.0-7 稳定性收尾报告](docs/发布前稳定性收尾-v0.7.0-7.md)。
- v0.7.0-10 验证：`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`（**793 单元 + 13 集成通过 / 0 失败 / 9 ignored**）、`cargo build --release --locked`、`check_exe_icon.py`（7 个尺寸载荷与 ICO 一致）、`maintained_sync.py check-features`（24 组标记）全部通过；9 个 Windows 原生隐藏 conhost 套件（含长会话 170 请求/14 次实际压缩、图片压力、快捷键与附件生命周期）与 `maintained_regression` + 8 个 Python 插件/E2E 套件全部通过；真实 DeepSeek 验收 7 请求/输入 28,153/输出 1,089 Token 通过；`maintained-checks` run `51821438162` 对 `9ce494e` 通过，`fork-release` run `51821641645` 的 verify/test/windows-build/release 全部成功。
- 历史 v0.7.0-9 验证：`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`（781 通过 / 0 失败 / 9 ignored，集成测试 13 项）、8 个 Windows 原生隐藏 conhost 套件、`maintained_regression` 与 8 个 Python 插件/E2E 套件全部通过；长会话 105+ 轮/170 请求/14 次实际压缩、1,000,000 字符粘贴附件与 `read` 分页读取、GDI/PNG 流/CF_HDROP 图片载荷校验、压缩后图片、运行中追加与纯文本模型警告均已覆盖；`maintained-checks`（`bf0b7f9`）与 `fork-release` run `51811255611` 全绿。
- 历史 v0.7.0-8 验证：Rust 单元及集成测试、完整项目 E2E、RPC 追加指令、Windows 原生控制台和 ConPTY 交互、思考强度选择测试通过（v0.7.0-8 正式发布工作流 `verify/test/windows-build/release` 全部通过；Linux CI 943 通过 / 0 失败 / 9 ignored，本地 Windows 789 通过 / 0 失败 / 9 ignored；9 个 Python/原生控制台套件全部通过，新增自动压缩期间草稿保留、多次压缩、多 Agent 并发+resize、七态切换与取消恢复控制台组合专项；另以隔离目录完成 DeepSeek 真实抽样，详见[v0.7.0-8 测试与验收报告](docs/测试与验收报告-v0.7.0-8.md)）。
- 回归覆盖自然连续布局（空白会话、短对话、流式逐行推进、到达底部后的滚动、多行输入、窗口缩放、执行期间缩放与手动上滚）、七种状态及配色、无快捷提示的极简底部、重复打开思考强度选择器、旧选择器未关闭时重新补全，以及任务结束后在连续多轮对话中再次补全并生效。
- 对话级思考强度持久化覆盖：运行中调整、空闲调整、退出后恢复会话沿用原强度，以及全局默认变化时新对话仍使用全局默认。
- Windows x64 Release 可执行文件已编译。

从源码编译：

```powershell
git clone --branch llm-yak https://github.com/gukey/llm.git
cd llm
cargo build --release --locked
```

Windows 编译产物位于 `target\release\yak.exe`。

## 上游 Yak 项目说明

[![release](https://img.shields.io/github/v/release/imjiaoyuan/yak)](https://github.com/imjiaoyuan/yak/releases/latest)
[![tests](https://img.shields.io/github/actions/workflow/status/imjiaoyuan/yak/ci.yml?label=tests)](https://github.com/imjiaoyuan/yak/actions/workflows/ci.yml)
[![license](https://img.shields.io/github/license/imjiaoyuan/yak)](LICENSE)
[![platform](https://img.shields.io/badge/platform-linux%20%7C%20macOS%20%7C%20Windows-0078d7)](#platform-notes)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/icon-dark.svg">
  <img align="right" src="docs/assets/icon.svg" width="120" alt="yak">
</picture>

A plugin-based harness for LLMs in Rust that lives in your terminal: `yak "fix the failing test"` runs one task with tools (reading, editing, searching, running commands) and bare `yak` opens an interactive session. Sessions are stored as thread files and can be resumed anytime.

The core is only the agent loop, request path, threads, tools and extension protocol. Everything else is an independent plugin; uninstalled means absent, not broken.

One binary, four direct dependencies (`ureq`, `serde`, `serde_json`, `unicode-width`), no async runtime, every other piece handwritten in-tree. Linux, macOS and Windows.

## Install

On Arch Linux, install one of the AUR packages with an AUR helper:

```bash
paru -S rust-yak-bin  # prebuilt binary
# or: paru -S rust-yak  # build from source
```

Both packages install the `yak` command. Update them through your AUR helper (`paru -Syu`); do not use the standalone installer to overwrite a package-managed binary. Installation prints the known breaking version ranges, and upgrades crossing those ranges print a plugin-audit prompt. Neither hook modifies your plugins or user data.

On other Linux distributions and macOS, download the prebuilt binary, verify its sha256 and install it with:

```bash
curl -fsSL https://jiaoyuan.org/yak/install.sh | sh
```

It lands in `~/.local/bin`, no root needed, and adds that directory to your `PATH` when missing. Windows does the same from PowerShell:

```powershell
irm https://jiaoyuan.org/yak/install.ps1 | iex
```

It lands in `%USERPROFILE%\.local\bin`, no admin needed, and appends that directory to the user `Path`. Re-running either line is the updater: it checks the latest GitHub release, prints `updating 0.2.1 -> 0.2.2` when it moves and leaves an unchanged version alone. `YAK_FORCE=1` reinstalls anyway; `YAK_VERSION` pins a release tag, `YAK_REPO` installs from a fork and `YAK_INSTALL_DIR` picks a different directory. `YAK_GH_PROXY=1` routes every download through `https://gh-proxy.com/` for hosts where GitHub is slow or unreachable: any prefix-style proxy URL works as the value too, and behind a proxy the latest-version lookup switches from the releases redirect to the GitHub API, which such proxies pass through. On Linux the static musl build is used, so the same binary runs on any distribution; prebuilt targets today are x86_64 and aarch64 Linux, x86_64 and aarch64 macOS, and x86_64 Windows.

> [!WARNING]
> **`0.5.x → 0.6.x` and `0.6.x → 0.7.x` contain major breaking changes.** Updating the binary alone does not preserve every old feature or update installed plugins.

- **`0.5.x → 0.6.x`:** approval policies and commands such as `/compact` moved to plugins, and plugin-owned data layouts changed. Without the relevant gate plugins, the old built-in approval policy no longer restricts tool execution.
- **`0.6.x → 0.7.x`:** provider login and export moved to plugins; installed provider plugins and RPC clients need compatibility checks. The combined `providers` plugin replaces the former provider plugins; do not enable both old and new owners of the same provider kind.

The standalone installers and AUR upgrade hooks print a check-only audit prompt for these known paths, including a direct `0.5.x → 0.7.x` upgrade. They do not label every patch update or releases after `0.7.x` as breaking; review the relevant release notes for other changes.

Before migrating, back up your state directory (`YAK_USER_PATH` or `~/.yak`). Restart yak with the new binary, paste the audit prompt, and review the proposed updates, migrations and cleanup before approving each plugin or file operation. Missing optional plugins are not installation failures. Neither the installer nor the AUR hooks install plugins or migrate their data.

Building from source works the same everywhere:

```bash
git clone https://github.com/imjiaoyuan/yak
cd yak
cargo build --release
```

You need a Rust toolchain (install one with [rustup](https://rustup.rs)). The binary lands in `target/release/yak` (`target\release\yak.exe` on Windows): put it on your `PATH`. State lives under `~/.yak` (`%USERPROFILE%\.yak` on Windows); set `YAK_USER_PATH` to relocate it. Requests to OpenCode's Go/Zen gateway carry a per-conversation `x-opencode-session` id; set `YAK_SESSION_ID` to pin one id across several `yak` invocations of the same conversation.

### Platform notes

Linux, macOS and Windows all use the native platform implementation for the same terminal experience: raw-mode line editing, arrow-key pickers, and esc/ctrl-c interrupt while an agent task runs. Shell commands use `sh` on Linux/macOS and PowerShell on Windows by default; set `YAK_SHELL` to override the program (for example `cmd`, `powershell`, `pwsh`, `bash`, `zsh`, or any other shell on `PATH`). The interactive features need a real terminal; with piped stdin the CLI reads plain input.

## Usage

The shortest version:

```bash
yak                            # open the interactive session
yak "fix the failing test"      # run one task, then exit
cat error.log | yak "what broke?"   # the prompt can come from stdin
```

Piped output is plain text (no colours, no control codes) so it drops straight into a file or another command.

The first run needs a model. Add a provider block to `~/.yak/config.json` by hand: the key is either the value itself or `${ENV_VAR}`, read from the environment at request time:

```json
{
  "providers": {
    "deepseek": {
      "kind": "openai-compat",
      "base_url": "https://api.deepseek.com",
      "api_key": "${DEEPSEEK_API_KEY}",
      "models": ["deepseek-chat", "deepseek-reasoner"]
    }
  }
}
```

Then `/model` picks the model, fetches the provider's current model list, switches the session and saves the global default. Type `/th`, Tab, Enter to open the active model’s thinking selector, choose with the arrow keys and confirm with Enter. While a task runs, the status bar and input row follow the end of the conversation inline (blank space stays below the composer until content fills the window, then normal scrolling takes over); Enter submits a supplement to the current task, and `/next <task>` explicitly queues a separate task. Each conversation keeps its own thinking effort and restores it when resumed; new conversations use the configured global default. The [provider table](docs/usage.md#providers-and-models) lists shipped providers' `kind`, `base_url` and environment variable. Provider plugins add other kinds. Install the repository's `providers` plugin and run `/reload`; it owns the `codex` and `gemini` kinds and adds `/login` and `/logout`, including an interactive provider chooser for the table above and ChatGPT sign-in:

```bash
mkdir -p ~/.yak/extensions && curl -fsSL https://github.com/imjiaoyuan/yak/archive/refs/heads/main.tar.gz | tar -xz -C ~/.yak/extensions --strip-components=2 "yak-main/extensions/providers"
```

Use a project's `.yak/extensions` for a project-local install (`wget -qO- <url>` works in place of `curl -fsSL <url>`). Use `kind: "responses"` for the API-key Responses API; `kind: "openai-compat"` keeps Chat Completions.

Attachments ride along natively (images, PDFs, audio, text) and in a session ctrl+v pastes clipboard text or an image straight into the prompt (idle or during a running task); pasted text over 4000 Unicode characters or 50 lines (configurable via `agent.paste_attach_chars` / `agent.paste_attach_lines`) is saved byte-for-byte to a per-session `tmp/attachments/` `.txt` file referenced for the model's `read` tool, shown as an atomic token with whole-token deletion; copied image files and registered PNG/GDI clipboard formats are supported too, and a text-only model gets an explicit warning plus omission note instead of a silent image drop. Install the `memory` example plugin (see [Plugins](docs/usage.md#plugins)) and ask "remember this preference: ...": the `memory` tool files it in `~/.yak/YAK.md`, injected into every future session.

```bash
yak -a shot.png "what is wrong here?"
yak -a https://example.com/page "summarise this"
```

### Going deeper

The front page ends here. Everything else lives in [`docs/usage.md`](docs/usage.md):

- [The interactive session](docs/usage.md#the-interactive-session): slash commands, tab completion, `!cmd`, interrupting a running task; [inspect context occupancy](docs/usage.md#inspect-context-occupancy) with `/context` (the optional `status` example still supplies `/status`)
- [Approvals and the blacklist](docs/usage.md#approvals-and-the-blacklist): the two gate plugins, their modes and rule files
- [Tools](docs/usage.md#tools): the surviving built-ins and the example-extension tools migrated off the registry
- [Attachments](docs/usage.md#attachments): files, URLs, stdin, clipboard pastes
- [Sessions](docs/usage.md#sessions): resume, fork, export (plugin), `--no-session`
- [Session tree](docs/usage.md#session-tree): `/tree` jumps that branch instead of truncating
- [Skills](docs/usage.md#skills), [automatic learning](docs/usage.md#automatic-learning) and [prompt templates](docs/usage.md#prompt-templates)
- [Providers and models](docs/usage.md#providers-and-models): provider config, provider plugins, aliases
- [Tuning the agent](docs/usage.md#tuning-the-agent): tool policies, request caps, cache TTL, compaction
- [The --json interface](docs/usage.md#the---json-interface): drive `yak` from an editor, CI lane or another agent
- [The --rpc control mode](docs/usage.md#the---rpc-control-mode): a long-lived session steered over JSONL: prompts, steers and approvals from another process
- [Plugins](docs/usage.md#plugins): script tools (Python, Node, R, shell, Rust: `.rs` sources compile on first call by default), explicit runtime selection, resident extensions, subagents, MCP

The plugin wire protocol has its own full reference: [`docs/extensions.md`](docs/extensions.md).

## Extension examples

Plugins and their bundled content live together under `extensions/`; copy only what you need, and nothing mounts unless you install it. Pure-tool plugins with an on-demand manifest stay unstarted and keep their individual tool schemas out of model requests until needed; see [plugin loading](docs/extensions.md#on-demand-pure-tool-plugins).

- [`extensions/`](https://github.com/imjiaoyuan/yak/tree/main/extensions): the six migrated agent surfaces (`ls`, `plan` (the former `update_plan`), `search` (grep+glob), `memory` (the former `remember`), `webfetch`, and `skills` itself (SKILL.md discovery, the `<available_skills>` block and every `/skill:<name>` command)), plus templates, an MCP bridge, a [native bioinformatics plugin](extensions/bioinformatics/README.md), subagents and more
- [`extensions/workflow/graphs/`](https://github.com/imjiaoyuan/yak/tree/main/extensions/workflow/graphs): JSON graphs for the `workflow/main.py` orchestration extension: see [its README](extensions/workflow/README.md)
- [`extensions/skills/`](https://github.com/imjiaoyuan/yak/tree/main/extensions/skills): the plain SKILL.md folders `release-checklist` and `commit-hygiene` that the skills extension mounts
- [`extensions/subagent/agents/`](https://github.com/imjiaoyuan/yak/tree/main/extensions/subagent/agents): subagent definitions
- [`extensions/commands/templates/`](https://github.com/imjiaoyuan/yak/tree/main/extensions/commands/templates): `init`, a prompt template that refreshes a repository's `AGENTS.md` from its current tree

Copy only trusted extensions: they run with your user permissions. See [plugin installation and migration](docs/extensions.md).

## Help

```
A plugin-based harness for LLMs in Rust

Usage:
  yak [flags] [PROMPT]

Bare `yak` opens an interactive session; `yak "task"` runs one
agentic task with tools.

Available commands:
  threads     List recent conversations (--all, --json, -n N)
  -l, --list  That same list without the subcommand

Notable flags:
  --rpc          Long-lived JSONL control mode (commands in, events out)
  --json         One task as a JSON event stream
  -r, --resume   Browse past sessions and continue one
  -S, --session  Continue the session with the given ID

Flags:
  -h, --help      Show this message and exit
  -v, --version   Show the version number
```

```
List recent conversations

Usage: yak threads [OPTIONS] 

Options:
  -h, --help            Show this message and exit
  -a, --all             Every directory, not only this one
      --json            One JSON array of thread objects on stdout
  -n, --limit N         How many rows (default 20)
```

## Development

```bash
cargo build            # debug build
cargo build --release
cargo test             # inline #[cfg(test)] modules across the tree
YAK_USER_PATH=/tmp/x cargo run -- "smoke test prompt"
```

The source is organized by role: `src/commands/` holds one file per subcommand (flags, help, wiring), `src/core/` the shared kernel (config, the thread store, http, rendering), `src/providers/` one adapter per protocol plus the shared message model and the provider catalog, and the domains live top-level as `agent/` and `term/` (line editing, pickers, the spinner, terminal size). Tests are inline per module; run one with `cargo test <name>`.

Contributor rules and the module/storage maps live in [`AGENTS.md`](AGENTS.md). Read [`docs/development.md`](docs/development.md) for hermetic tests, CI and release procedures, or [`docs/architecture.md`](docs/architecture.md) for request-path, agent-loop, storage and rendering internals.
