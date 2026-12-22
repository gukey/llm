# Yak 自维护增强版

基于原作者 [imjiaoyuan/yak v0.7.0](https://github.com/imjiaoyuan/yak) 开发。本分支是 `gukey/llm` 的独立维护分支，加入了思考强度快捷选择、任务运行期间实时追加指令，以及二进制内置并默认启用的 `providers` 与 `export` 插件。

- [main 分支](https://github.com/gukey/llm/tree/main)：同步原作者代码。
- [llm-yak 分支](https://github.com/gukey/llm/tree/llm-yak)：自维护增强版完整源码。
- [上游 PR #4](https://github.com/imjiaoyuan/yak/pull/4)：向原作者提交的两项交互改进。

## Windows 下载

**[直接下载 yak.exe（v0.7.0 增强版修订 6）](https://github.com/gukey/llm/releases/download/llm-yak-v0.7.0-6/yak.exe)**

[版本发布说明和 SHA-256 校验文件](https://github.com/gukey/llm/releases/tag/llm-yak-v0.7.0-6)。

下载后，在 CMD 或 PowerShell 中运行 `yak.exe` 即可进入交互模式；`yak --version` 会显示增强版版本号（如 `0.7.0-6`，即上游基线 `0.7.0` + 增强修订号 `6`）。已有配置、会话及插件可以继续使用，插件仍需遵循上游版本的迁移说明。

增强版更新请使用 `install-llm-yak.ps1`（默认只从本仓库的 `llm-yak-v*` 发行获取，不会用原作者官方版本覆盖增强版）：

```powershell
powershell -ExecutionPolicy Bypass -File install-llm-yak.ps1
```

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

1. 输入 `/th`，按 Tab 自动补全为 `/thinking`。
2. 按 Enter 打开当前模型的思考强度选择器。
3. 使用方向键选择所需强度，再按 Enter 确认。

运行过程中同样支持上述选择方式，可在同一任务中多次打开选择器。若旧选择器尚未确认，直接输入新的 `/th` 或其他文字会关闭旧选择器并回到输入编辑，Tab 始终将 `/th` 补全为 `/thinking`。当前请求正常完成，新强度从下一次模型请求开始生效；最后一轮才提交的设置会保存到后续任务。待生效强度会显示在状态行中，重复提交同一个强度不会进入任务队列。

每个对话会单独记住自己的思考强度（保存在会话线程与 `threads/thread-prefs.json`）：退出后重新恢复同一对话会自动沿用该对话的等级，不需要每次重新设置，也不会被其他对话或全局默认值覆盖；新建对话仍使用 `config.json` 中的全局默认值。

保留原有的 `/thinking <level>` 参数形式，并与 `/model` 共用模型能力选择逻辑。不同厂商和模型使用对应的思考强度选项，优先通过官方模型元数据获取能力信息，其余使用对应的预设配置。例如 DeepSeek 支持 low、high、max 等选项及显式关闭思考，GPT-5.5 则支持 none、low、medium、high、xhigh。

![思考强度选择器](docs/assets/maintained-thinking.png)

*实际 Windows 原生控制台运行截图。工具执行期间可在底部选择模型支持的思考强度。*

## 源码与测试

- 基于上游 v0.7.0 源码，保留原有同步 Agent Loop、插件机制和依赖。
- Rust 单元及集成测试、完整项目 E2E、RPC 追加指令、Windows 原生控制台和 ConPTY 交互、思考强度选择测试通过。短窗口内连续输出 35 行模型内容及 40 行工具日志后，状态行、输入栏和未提交草稿保持正常。
- 回归覆盖自然连续布局（空白会话、短对话、流式逐行推进、到达底部后的滚动、多行输入、窗口缩放、执行期间缩放与手动上滚）、六种状态及配色、无快捷提示的极简底部、重复打开思考强度选择器、旧选择器未关闭时重新补全，以及任务结束后在连续多轮对话中再次补全并生效。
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

Attachments ride along natively (images, PDFs, audio, text) and in a session ctrl+v pastes the clipboard image straight into the prompt. Install the `memory` example plugin (see [Plugins](docs/usage.md#plugins)) and ask "remember this preference: ...": the `memory` tool files it in `~/.yak/YAK.md`, injected into every future session.

```bash
yak -a shot.png "what is wrong here?"
yak -a https://example.com/page "summarise this"
```

### Going deeper

The front page ends here. Everything else lives in [`docs/usage.md`](docs/usage.md):

- [The interactive session](docs/usage.md#the-interactive-session): slash commands, tab completion, `!cmd`, interrupting a running task; [inspect context occupancy](docs/usage.md#inspect-context-occupancy) with `/status`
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
