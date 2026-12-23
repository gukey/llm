# AGENTS.md

## 本地维护、上传与发布规则（用户指定，最高优先级）

适用范围：本地目录 `D:\yak` 的维护分支，上传到 `https://github.com/gukey/llm.git`。后续所有开发、提交、推送、打标签和发布都必须遵守本节；若与下方通用贡献规则冲突，以本节为准。

### 1. 分支与远端职责

- `main` 是**官方上游同步分支**，只与官方上游保持一致。不得把本地开发提交推送到 `main`，不得把 `maintain` 合并进 `main`（除非用户明确下达上游同步任务）。每次推送前后核对远端 `main` 没有变化。
- `maintain` 是本地开发分支，远端承载分支是 **`llm-yak`**；本地 `maintain` 跟踪 `origin/llm-yak`。最新代码、文档和测试统一上传到 `llm-yak`，不创建 `maintain` 远端分支。
- `origin` 必须是 `https://github.com/gukey/llm.git`。标准上传命令：

  ```powershell
  git push origin maintain:llm-yak
  ```

- 不向 `main` 推送、不强制改写已发布分支历史。若另有 `llm` 远端指向本地镜像目录，它只是镜像/同步来源，不是上传目标。
- 当前基线（规则建立时）：`main` = `c16e00722b18157c3da08f02b86752fab15faeee`（官方 `v0.7.0`）；`llm-yak` = `a1c3e2d`；`llm-yak-v0.7.0-7` 发布标签 = `adb86ba`。

### 2. 提交规则

- 提交说明统一使用**清晰的中文**，一个功能模块／一个独立问题一次提交，不把无关改动塞进同一提交。
- 提交信息格式：`动词 + 修改对象 + 目的/结果`，例如 `增加权限模式、目标校验与操作审计模块`、`修复 Unix 测试对新接口的编译适配`。必须让人只看标题就知道改了什么、为什么；禁止 `update`、`fix`、`修改`、`WIP`、`临时提交`、`debug` 这类空泛标题；不写英文前缀或 emoji。较复杂的改动在提交正文补充验证结果、兼容性影响和已知限制。
- 提交前先得到用户明确的“提交/上传”指示；用户只要求“开发/修改/先停一下”时，可以保留工作区改动，但不得擅自 `git commit`、推送或发布。用户要求“各功能模块独立提交”时，必须按模块拆分提交，不能全部堆在一个大提交里。
- 只提交源码、测试、文档和必要配置。禁止提交构建产物与临时文件：`target/`、根目录 `yak.exe`、`yak.exe.sha256`、`._cache_Right_1.2.exe`、`tmp_*`、日志等。
- 不使用 `git add -A` / `git add .`；逐文件或逐模块暂存，提交前查看 `git status --short --untracked-files=all` 和 `git diff --cached --stat`。保留工作区中与本任务无关的未跟踪文件，不清理用户文件。
- 不提交密钥、令牌、Cookie、个人凭据或真实用户会话数据；提交前检查 diff 中是否有凭据和隐私内容。
- 不改写已推送历史（不 `rebase --force`、不 `reset --hard` 后强推）；需要纠正时追加清晰的新提交。
- 文档修改也走同样的分支与提交流程；不得只在本地留下未提交规则或说明。

### 3. 上传前验证

- 每次上传前至少运行：

  ```powershell
  cargo fmt --check
  cargo clippy --all-targets -- -D warnings
  cargo test
  ```

- 代码或安装包有变化时重新 `cargo build --release --locked`，并重跑受影响的回归套件（Windows 原生控制台、`ci_e2e`、压缩/权限/多 Agent 等）；文档改动至少保证帮助块测试（`cargo test --test readme_help`）不受影响。
- 不隐藏失败：TypeScript/Python/Unix 平台相关测试问题不得只在 Windows 本地通过就宣称全部通过；关注 GitHub Actions `maintained-checks` 的结果，失败则修复并追加提交。
- 测试必须使用隔离的临时用户目录/工作目录，不写入真实用户会话、配置或技能；测试产生的孤儿统计文件要清理。
- 真实模型 Provider API 未在自动验收中调用时必须明确写明“未验证”，不把本地 mock、估算 Token 或模拟缓存命中说成真实账单。
- 提交/上传前工作区必须可解释：`git status --short --untracked-files=all` 中除已说明的本地产物外不应有未提交源码；`git diff --check` 不应有空白错误；文档中的版本、大小、哈希、测试数字必须与本次实际验证一致。

### 4. 发布与 EXE 规则

- **只有用户明确要求“创建/发布/打标签”时**才创建标签或 GitHub Release。用户说“开发先停一下”时立即停止写入、提交、推送和发布。
- 发布前先提升版本修订号（`src/version.rs`、`.github/upstream-baseline.json` 及对应文档/README 链接），并确认 `yak --version` 与标签一致。
- 标签格式为 `llm-yak-v<上游版本>-<修订号>`（如 `llm-yak-v0.7.0-7`），指向 `llm-yak` 已通过验证的提交；不把发布标签打在 `main` 上。
- 标准发布流程：推送/更新发布标签 → 由 `.github/workflows/fork-release.yml` 自动执行 verify/test/windows-build/release → 工作流构建 Windows x64 `yak.exe`、生成 `yak.exe.sha256` 并发布资产。不要在标签触发的工作流之前手工创建同名 Release（工作流会再覆盖资产与说明，造成冲突）；用户要求手工兜底时，先停用/等待工作流并记录原因。
- Release 名称使用 `llm-yak Yak v<上游版本> 自维护增强版 <修订号>`。Release 正文必须是中文手写/整理的详细更新说明，不能只保留自动生成的提交列表；工作流成功后可把正文恢复为详细说明。
- 发布资产必须与说明一致：
  - 从 Release 资产核对 `yak.exe` 大小与 SHA-256，`yak.exe.sha256` 必须是 `<sha256>  yak.exe\n`（74 字节，带结尾换行）。
  - GitHub Actions 构建体积与本地构建可能不同（工具链/环境差异）；必须如实区分“本机构建”和“CI 发布资产”的大小、哈希与测量结论，不能把本地性能数字外推到发布资产。
  - 发布后核对标签 SHA、工作流结论、资产数量/大小/digest 与 Release 正文。
- 发布完成后再次确认：`main` 仍等于官方上游、最新代码在 `llm-yak`、Release 资产可下载且校验一致。
- 发布后不要移动发布标签或重新上传资产，除非用户明确要求并说明会触发新的 `fork-release` 工作流。

### 5. 上传后核对与异常处理

- 推送后核对本地 `HEAD`、远端 `llm-yak` SHA 与工作区状态；`main` 在推送前后必须保持不变。本地未跟踪的 `yak.exe`、`yak.exe.sha256`、`._cache_Right_1.2.exe` 属预期产物，不加入提交。
- GitHub 网络不稳定时先重试并检查 `origin`；必要时用 GitHub API 查询分支/工作流/Release 状态。访问令牌只从已配置的 Git credential manager 读取，绝不在命令输出、提交或日志中打印令牌。
- GitHub Actions 结果以实际 `conclusion` 为准；`maintained-checks` 失败必须查看失败日志并区分编译、平台测试与真实回归问题，不得只看本地通过。
- 最终向用户报告：分支与提交号、是否推送 `llm-yak`、`main` 是否保持官方同步、测试/CI 结果、Release 链接与资产校验值、未验证项和仍未完成的需求。用户问题只要求检查提交时，不擅自继续开发或发布。

### 6. 提交与上传检查清单（每次执行）

**提交前**

- [ ] 已收到用户明确的提交/上传/发布指示，范围与授权一致。
- [ ] 改动按模块拆分，源码、测试、文档和必要配置完整且相互一致；未夹带无关修改。
- [ ] 已补充或更新对应测试；已知限制、未验证项写清楚。
- [ ] `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test` 通过；代码变更已重新构建并跑相关回归。
- [ ] 已检查 `git diff`、`git status --short --untracked-files=all`，无密钥/凭据/构建产物/临时日志进入暂存区。

**提交时**

- [ ] 每个提交只做一个聚焦改动，提交说明为清晰中文，符合“动词 + 对象 + 目的/结果”。
- [ ] 审阅 `git diff --cached --stat` 与最终 `git status`；提交后 `git log -1 --stat` 核对内容。

**上传时**

- [ ] `origin` 指向 `https://github.com/gukey/llm.git`；仅执行 `git push origin maintain:llm-yak`。
- [ ] 推送前后核对远端 `main` 未变化（官方基线 `c16e00722b18157c3da08f02b86752fab15faeee`），最新提交只在 `llm-yak`。
- [ ] 推送成功并核对远端 `llm-yak` SHA 等于本地 `HEAD`；网络失败时检查实际远端状态后再重试，不盲目重复操作。
- [ ] 关注并记录 GitHub Actions 的 `maintained-checks` 结果；失败继续修复并追加提交。

**发布时（仅用户明确要求）**

- [ ] 版本号、标签、Release 名称、说明文档一致；发布标签指向已通过的 `llm-yak` 提交。
- [ ] 等待 `fork-release` 工作流完成并核对结论；核对 Release 资产大小、SHA-256 与说明一致，`yak.exe.sha256` 带结尾换行且内容匹配。
- [ ] 如手工恢复 Release 正文或兜底上传，已记录原因并核对资产/正文/校验值未被工作流改回不一致状态。

**完成后汇报**

- [ ] 给出提交号、分支、`main` 与 `llm-yak` 当前 SHA、CI/测试结果、Release 链接、EXE 大小与 SHA-256。
- [ ] 单独列出“未验证项 / 已知限制 / 尚未完成的需求”，不把未做的工作说成已完成。

Contributor rules and navigation for `yak`, a single-binary, plugin-based LLM harness in Rust: one synchronous agent loop, four built-in file/shell tools plus the in-process `subagents` coordinator, an interactive REPL, append-only thread files and out-of-process extensions. Optional surfaces ship in `extensions/`; the core knows their protocol, not their implementation.

## Read on demand

Read the relevant home before changing a subsystem. Keep implementation detail there, not in this always-injected guide; state each fact once.

| Task | Home |
|---|---|
| request path, retries, timeouts, dropped streams | [request path](docs/architecture.md#request-path), [stream failure policy](docs/architecture.md#stream-failure-policy) |
| model resolution chain, directory pins, provider discovery | [model resolution](docs/architecture.md#model-resolution-and-discovery) |
| provider adapters, unified message model, wire attachments, catalog, prompt caching | [provider adapters](docs/architecture.md#provider-adapters) |
| agent loop, built-in tools, result caps | [the agent loop](docs/architecture.md#the-agent-loop), [tools](docs/architecture.md#tools) |
| approval tiers, gate verdicts, ask UI | [approval and the gate](docs/architecture.md#approval-and-the-gate) |
| compaction, context accounting and projection | [architecture](docs/architecture.md#compaction-and-context-projection) |
| system prompt, memory and skills | [architecture](docs/architecture.md#memory-skills-and-the-system-prompt) |
| extension host, discovery, lazy catalog, event hooks, lanes | [the extension host](docs/architecture.md#the-extension-host) |
| deferred plugin startup, static catalogs, schema parity and tool selection | [on-demand pure-tool plugins](docs/extensions.md#on-demand-pure-tool-plugins) |
| plugin readiness, compatibility, launch commands and reload | [required plugins](docs/extensions.md#required-plugins), [sidecar manifests](docs/extensions.md#the-sidecar-manifest-stemyakjson), [protocol compatibility](docs/extensions.md#protocol-compatibility) |
| REPL, slash commands, provider/model lifecycle, line editing, banner | [REPL and session surfaces](docs/architecture.md#repl-and-session-surfaces) |
| thread files, replay, writer locks, session tree | [the threads store](docs/architecture.md#threads-store) |
| terminal output, wrapping, Markdown streaming | [the terminal rendering contract](docs/architecture.md#the-terminal-rendering-contract) |
| shell execution, interrupts, process-tree cleanup | [platform command execution](docs/architecture.md#platform-command-execution) |
| storage formats, permissions, config, history, attachments | [storage internals](docs/architecture.md#storage-ownership) |
| plugin wire protocol, manifests, plugin-owned files | [extensions](docs/extensions.md) |
| request-time extension context and its failure semantics | [request context](docs/extensions.md#request-context) |
| independent-window coordination, file claims and messages | [collab](docs/collab.md) |
| testing, local mocks, CI, release and installer maintenance | [development](docs/development.md) |
| startup, request-size, streaming and local algorithm benchmarks | [development benchmarks](docs/development.md#short-process-latency-benchmark) |
| flags and verbatim help output | [README](README.md) |
| user-facing behavior and environment variables | [usage](docs/usage.md) |

## Commands and test discipline

```bash
cargo build
cargo build --release
cargo test
cargo test <name>
cargo fmt
cargo fmt --check
cargo clippy --all-targets -- -D warnings
python .github/extension_layout_test.py
python .github/lazy_manifest_test.py   # one extension behavior suite; select others from ci.yml
python .github/ci_e2e.py target/debug/yak
# Only with an isolated cwd and local-mock configuration; see below.
YAK_USER_PATH=/tmp/x cargo run -- "task" < /dev/null
```

- One behavior per test, under a descriptive name (`boundaries_clamp_to_char_edges`, not `test_foo`).
- Scratch trees come from `core/testutil`: `scratch_dir` creates an empty directory; `scratch_path` returns an absent path. Never hand-roll `env::temp_dir().join(...)` or key names on `process::id()`; parallel test threads share a PID.
- Smoke tests must isolate both `YAK_USER_PATH` (configured for a local mock) and the working directory before running a task: relocating user state does not disable project-local extensions or isolate their databases. Never let a test touch real user or project state. Run server and client in one script and pass `< /dev/null` when stdin is not the prompt; see [local mocks and CI](docs/development.md#hermetic-smoke-tests).
- Extension changes also need the matching Python behavior and host smoke suites; `cargo test` does not run them. Select scripts from [CI and platform coverage](docs/development.md#ci-and-platform-coverage) and [the CI workflow](.github/workflows/ci.yml), which owns the full matrix and dependency setup.
- `README.md` embeds every command's full `-h` output. Flag/help changes must refresh its matching block byte-for-byte; `tests/readme_help.rs` enforces this.

## Hard constraints

- **Core mechanisms, plugin surfaces.** Keep optional features in `extensions/`, not in the core registry or loop. Core owns shared execution, persistence and protocol mechanisms; installed plugin code/data are not rewritten by a binary update. Follow [plugin installation and migration](docs/extensions.md#plugin-owned-files) and ask before installing each migrated feature or changing installed user plugins.
- **Minimal dependencies.** Use only the existing dependency families: `ureq` (sync HTTP/TLS), `serde`/`serde_json` (`preserve_order` is required for JSON output parity), and `unicode-width` (terminal cell widths). Extend the handwritten helpers below instead of adding crates. A genuinely justified dependency needs its correctness/efficiency rationale recorded here and in the commit; handwritten reference-compatible behavior is intentional, not tech debt.
- **Sync throughout.** No async runtime or `block_on`. Blocking work uses a worker thread polled through `platform::interrupt`, following `core/http.rs`, never a second executor. Take every mutex through `core::sync::lock` so a poisoned guard cannot cascade failures.
- **Escapes belong in `theme.rs`.** Never hand-write color or cursor escape sequences elsewhere, including color-off paths; parser code may inspect existing sequences, but all styling comes from `theme.rs`.
- **Append-only, lossless transcripts.** Append turns; archive anything compaction removes. Never silently drop transcript data or repair corruption by guesswork. The one bounded torn-tail repair is documented in [the threads store](docs/architecture.md#threads-store).
- **Fail loudly.** An unresolvable model, corrupt file or refused action must surface. Avoid default-on-failure and silent fallbacks that hide real problems.
- **`--json` is a contract.** One-shot stdout contains only line-delimited events, with normal usage accounting and persistence. Approvals and diagnostics go to stderr; interactive sessions reject the flag.

## Source map

All paths below are relative to `src/`. `core/` takes only what two or more commands or domains share; single-domain code lives in its own top-level module, and `core/render_md` is the one documented exception (`src/core/mod.rs`).

| Path | Role |
|---|---|
| `main.rs` | console initialization, broken-pipe hook, `dispatch(argv)` |
| `providers/` | generic Anthropic/OpenAI Chat/Responses adapters, data catalog, unified `Msg`/`ToolDef`/`ToolCall` |
| `core/http.rs` | sync HTTP/SSE, retries and error taxonomy |
| `core/` | config, threads, event journals, attachments, text, Markdown, paths, private files, tmp |
| `agent/` | loop, REPL, approval ask UI, compaction (layers, anchors, persistence), context, names, settings, system prompt; `multi.rs` (in-process `subagents` coordinator), `permission.rs` (full/confirm/readonly + target sanity), `audit.rs` (private JSONL trail), `usage.rs` (per-session token/cache/cost accounting) |
| `agent/session/` | shared task execution across terminal/JSON/RPC, round persistence, replay, attachment budgets and session state |
| `agent/ext/` | extension discovery, manifests, script tools, resident lifecycle/protocol, required-plugin readiness, the lazy catalog behind `extension_search`/`extension_call`, event hooks, request context, model requests and provider plugins |
| `agent/tools/` | built-in `read`/`write`/`edit`/`bash`, registry and shared execution helpers |
| `term/` | line editor, picker, TaskView/rendering, ticker |
| `platform/` | terminal, shell, editor, pager, clipboard, cooperative interrupt; one complete implementation per platform and no weakening fallback |
| `read/` | streaming text-file reads |
| `commands/` | agent, threads, RPC; the `/model` cascade picker (model → thinking depth; library code, no CLI) |
| `commands/session.rs` | shared startup: config/model resolution, attachments, resume/fork, approvals, system prompt and tool selection |

Outside `src/`:

| Path | Role |
|---|---|
| `tests/` | integration suites that run the built binary: `readme_help.rs` (the README rule above) and `cli_shortcuts.rs` (the `-l`, `-S`/`--sess` and `-s` shortcuts behave like their long forms) |
| `extensions/` | every plugin example with its bundled content, plus the starter `templates/` that discovery skips; one row each in [the examples](docs/extensions.md#the-examples) |
| `.github/` | `workflows/ci.yml` (the authoritative job list), `workflows/release.yml`, and the CI-local Python `*_test.py` / `*_e2e.py` harnesses, which are never shipped |
| `install.sh`, `install.ps1` | the standalone installers, kept in sync with release asset names and with each other's breaking-range notices ([assets and installers](docs/development.md#assets-and-installers)) |

Reuse these handwritten helpers:

| Path | Purpose |
|---|---|
| `core/args.rs` | argument parsing and reference-shaped help |
| `b64.rs`, `core/sha256.rs` | base64 for wire/attachments; SHA-256 for fingerprints, cache keys and RPC message ids |
| `core/db.rs`, `jsonfmt.rs` | monotonic ULIDs/turn timestamps, reference-style JSON |
| `core/fsx.rs` | atomic same-directory replace and 0600 private writes for state, config and transcripts |
| `core/sync.rs` | the one mutex poisoning policy, `lock`, used across the tree |
| `core/text.rs`, `core/paths.rs` | character boundaries, truncation, ANSI stripping; `ancestors`/`nearest_dir_up` walks shared by discovery |
| `core/render_md/` | streaming/replay Markdown with CJK widths and setext lookahead |
| `term/render.rs`, `term/lineedit.rs` | shared TaskView/chrome wrapping, raw-mode editor and pickers |
| `theme.rs` | ANSI rendering, cursor controls and cached per-stream palettes |

## Storage layout

The state root is `user_dir()` (`~/.yak` on every platform), relocated by `YAK_USER_PATH`. Privacy enforcement, schemas, replay and migration rules live in [storage internals](docs/architecture.md#storage-ownership).

| Relative path | Owner / purpose |
|---|---|
| `threads/<ulid>.jsonl` | conversation transcript |
| `threads/<ulid>.lock` | live writer lock (OS advisory lock + v1 holder JSON: pid/proc_start/thread/session/token; removed on holder drop or startup orphan sweep) |
| `threads/thread-names.json` | session display names |
| `usage/<thread>.json` | core session usage sidecar (requests, input/output/reasoning/cache tokens, latency, compaction count/sizes, last model); resumed with the thread |
| `audit/audit.jsonl` | append-only private audit of `write`/`edit`/`bash` calls (redacted args, outcome, denial/failure reason, duration) |
| `agents/<thread>.json` | latest sub-agent batch board behind `/agents`; pending/running rows become cancelled after a restart |
| `events/<ulid>.jsonl` | RPC event journal for replay |
| `config.json`, `auth.json` | settings and OAuth credentials |
| `history.jsonl` | REPL history |
| `extensions/blacklist/blacklist` | command ask-list data owned by `blacklist.py` (a legacy root `blacklist` is migrated there; a project `.yak/blacklist` is read in place) |
| `YAK.md` | global memory, injected by the memory extension |
| `extensions/` | installed plugins and their owned content |
| `extensions/model_pin/pins.json` | directory pins, written by the extension and read by core |
| `extensions/{mcp_bridge,todo_board,stop_guard,usage_tracker,scheduler,ssh,permissions,bash_bg,hooks,evolve,session_search,vector_search,providers,memory,skills,commands,subagent,workflow}/` | per-plugin state, config and bundled content (MCP config/cache, todo board, goals, usage ledger, schedules/logs, ssh hosts/known_hosts/ctl, permission rules, background job logs, hook config, reflection state and change records, session index, vector store, provider model metadata caches, the global memory lock and backup, installed skills and collection clones, prompt templates, agent definitions, workflow graphs/runs); pre-layout root files migrate there once |
| `teams/` | team task board and member registry shared by `team_board.py` and `subagent` teammates |
| `tmp/` | pasted images, editor buffers, spilled output, Rust script cache |

Project-local configuration, memory, the ask-list and extensions live under `.yak/`; independent-window coordination stores its board at `<project>/.yak/extensions/collab/state.sqlite3` (see [collab](docs/collab.md)). Content layouts and legacy migrations are in [plugin-owned files](docs/extensions.md#plugin-owned-files). The advanced examples' homes are `extensions/subagent/main.py`/`extensions/team_board.py` (children and resident teammates), `workspace_checkpoint.py` (`/tree` restore and `/undo`) and `session_log.py` (bounded transcript recovery).

## Workflow

- Change only the authorized scope; leave unrelated working-tree edits intact. Do not commit, push or rewrite history without explicit permission. Deletion and migration must stay within the exact approved scope, including user files and stored history.
- Commits: 本维护仓库统一使用顶部规则规定的**中文提交说明**（沿用上游时的英文 imperative 规则不适用于本地上传）；一次提交只做一个聚焦改动。
- 本维护仓库的上传/PR 目标是 `llm-yak`，`main` 只保持官方上游同步；详见顶部“本地维护、上传与发布规则”。Before release work, read [the release procedure](docs/development.md#releases); release bodies are handwritten, never generated commit lists.
- Run `cargo fmt` before committing and keep `cargo clippy --all-targets -- -D warnings` clean.
- Flag, help or behavior changes must update the relevant README/help block and `docs/` home. New implementation detail belongs in that home; keep this file to navigation, mandatory constraints, maps and workflow rules.
