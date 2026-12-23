# P0 稳定性排查：Windows 原生 CMD / conhost 崩溃

日期：2026-12-23。基线：维护版 `llm-yak-v0.7.0-6`（`2ea5dfe`，本机安装版
`C:\windows\yak.exe` 报告 `yak, version 0.7.0-6`）。当前工作树里已有的未提交
WIP 改动原样保留，本报告记录的修复只针对终端控制台稳定性。

## 1. 事件日志证据

本机 OS 为 Windows 10 19045（conhost 文件版本 10.0.19041.1）。Windows Application
日志里没有 `conhost.exe` / `yak.exe` 的 Event 1000/1001 记录；原因是本机
`HKLM\SOFTWARE\Microsoft\Windows\Windows Error Reporting` 下 `Disabled=1`，且
`DontShowUI=1`。`C:\ProgramData\Microsoft\Windows\WER`、用户 WER 目录以及
`CrashDumps` 中都没有对应的 `Report.wer` / `.dmp`，Reliability 记录在时间窗内也为空。
因此**无法从日志取得 faulting module、fault offset 或 WER 桶号**。

实际记录到的是 System 日志：

| 字段 | 值 |
|---|---|
| 通道 | `System` |
| 提供程序 / ID | `Application Popup` / `26` |
| RecordId | `252199` |
| 时间 | 2026-12-23 09:04:06（本地） |
| 原文 | `弹出应用程序: 管理员: C:\windows\system32\cmd.exe - yak: conhost.exe - 系统错误: 系统在此应用程序中检测到基于堆栈的缓冲区溢出。溢出可能允许恶意用户获得此应用程序的控制。` |

该对话框文本对应 `STATUS_STACK_BUFFER_OVERRUN`（`0xC0000409`）；日志把故障应用名
指到 `conhost.exe`，但**没有记录异常代码字段、故障模块名或偏移**。09:04:00–09:04:12
的 System 日志只有这一条事件。这个代码并不只意味着字面上的栈溢出：Windows 的
`__fastfail` / CRT 未处理异常终止也用 `0xC0000409` 呈现（参见 Microsoft Terminal
的同类 conhost 崩溃报告）。

### 崩溃前的实际会话

同一分钟内的 Yak 线程 `01mag6t6zxce90pf6np24a2t3y.jsonl`（`ts` 是每轮持久化时刻，
`duration_ms` 是该轮总耗时）显示：

- 09:03:54.169–09:04:03.846 之间出现 4 段用户输入（20、1607、2137、1748 字符），
  都是同一份长中文需求文档的连续片段；这是大段多行粘贴被 conhost 按行拆分、
  再被 `LiveInput` 逐行接收的形态。
- 随后连续多轮 `bash`（PowerShell 语法）工具调用，输出包含 `$env:Path` 的超长单行和
  目录枚举的中文文本。
- 09:04:06 的崩溃落在第 7 个记录轮（09:04:03.846–09:04:18.918）进行中；该轮之前刚
  结束多行/长路径工具输出，界面处于任务状态栏 + 输入框的活动期。

这条现场与用户描述的“长任务 / 大量中文 / 连续工具调用”一致，也解释了为什么不
能把事件简单归因于 Yak 进程本身：Yak 没有任何机会直接写坏另一个进程的内存，问题
在 Yak 发送给 conhost 的 VT/控制台 API 序列触发了 conhost 自身的失败路径。

## 2. 代码审计结论

核查了 `platform/windows.rs` 的全部 Win32 FFI、`term/live.rs`、`term/lineedit.rs`、
`theme.rs`、`agent/tools/mod.rs` 及并发写控制台的路径：

- `ConsoleInputRecord`（20 字节，`INPUT_RECORD` 的 4 字节对齐 union）、
  `ConsoleScreenBufferInfo`（24 字节）与 `SmallRect` 的布局正确；
  `ReadConsoleW` 缓冲区长度、`PeekConsoleInputW`/`ReadConsoleInputW` 长度参数匹配。
- UTF-16→UTF-8 在 `RawTerm` 里逐码元读取并配对代理对，未发现缓冲区越界；
  字符串传入 Rust `std` 时始终是合法 UTF-8。
- 宽度追踪 `live::track` 在真实 conhost（120 列）上与实测一致：119 ASCII + 汉字会
  先换行（光标 2,1），118 ASCII + 汉字填满后处于待换行状态（119,0），下次可打印字符
  才换行。`InputLine::render` 在列宽内提前一格换行，没有发现越界列。
- 但发现并复现了以下**真实缺陷**：

### 2.1 工具行绕过 live footer 写入器，直接覆盖状态栏

`print_action_line` 与 `print_diff_block` 使用裸 `eprintln!`。live footer 把这个块
画在内容光标之后，所以工具 `$ ...` 行会直接写在同一行并吞掉状态行。修复前在
`tool_probe` 的真实 conhost 屏幕里，工具执行的 1 秒内只看到：

```
$ run Start-Sleep -Seconds 3; ...
> ▏
```

`● Running │ Thinking: ...` 状态行消失；修复后同样时刻的屏幕为：

```
$ run Start-Sleep -Seconds 3; ...
● Running │ Thinking: ... 
> ▏
```

这不是显示小问题：它证明存在两套写入路径，一套更新 footer 缓存，一套不更新；
后续 erase/repaint 带着过期光标列去擦除已经移动的行，在状态切换、工具输出和窗口
缩放交错时把屏幕状态推向未定义区域。同类裸写还包括重试提示和压缩提示。

用户提供的 2026-12-23 崩溃截图进一步印证了这条路径：长 `$ run Get-ChildItem ...`
动作行在第一行被自动折行后，第二行尾部直接粘着 live composer 草稿的残留
`…控制及复杂任务协同能力。▏`，`● Running` 状态行与 `>` 输入框整行消失。原因是
`eprintln!` 写动作行时覆盖了已存在的 footer 行，只覆盖其前若干列，旧 composer
的后半段和光标块仍留在同一行。新增回归在 v6 基线复现出完全相同的
`…Write-Output 'tool output 中文'控制及复杂任务协同能力。▏` 行；修复后动作行占两行，
随后是独立的状态行与输入框行，草稿完整且不覆盖任何动作行。

### 2.2 粘贴/快速刷新时每个按键都完整擦除并重绘整个输入区

空闲 `InputLine` 每收到一个字符就重绘整个硬换行输入区（一次 `ESC[nA`、
`ESC[2K`、`ESC[J`、逐行文本）。测试 80 行、约 2959 个中文字符的草稿：

- 修复前：`typed in 0.02s`，但 conhost 处理这 2959 次重绘时输入队列积压，Ctrl+C 后
  15 秒内仍清不完，`/exit` 无法在 10 秒内完成。
- 修复后：同样输入后，交互在 3 秒内完成退出。

活动任务里 `KeyWatcher` 也同样“每读一个键就 `footer.draw()`”，一次 6000 字符的
粘贴会产生约 6000 次 `ESC[J` + 逐行 `ESC[2K` 序列。这就是经典 conhost（10.0.19041）
在 resize / 高频 VT 擦除下快速失败的直接风险面（见文末外部佐证）。

### 2.3 窗口尺寸变化时没有稳定窗口，重绘与 conhost 重排并发

旧 `live::refresh` 与 `InputLine::resize_if_needed` 在检测到 cols/rows 变化后立刻用
旧 `rows/col` 发 `ESC[nA`、`ESC[2K`、`ESC[J` 重绘，`live::draw_locked` 随后还调用
`SetConsoleWindowInfo` 调整视口。用户拖动窗口时 conhost 正在自己的窗口线程重排缓冲，
Yak 同时发相对光标擦除序列和视口调整——这正是 19041 conhost 的已知 fast-fail 触发
形态。旧代码还按屏幕“滚动”状态把实时输出存进 `deferred`，但视口回到底部后新的输出
可能先于旧的 deferred 发出（顺序反转）。

## 3. 修复

保持原 UI 风格、inline footer 自然跟随布局、实时流式追加与原生控制台能力不变；没有
关闭 VT、没有隐藏异常、没有强制切换终端。

| 文件 | 修复 |
|---|---|
| `src/term/live.rs` | 80ms 几何稳定窗口：尺寸仍在变化时 footer 不重绘、输出先进入 `deferred`，尺寸稳定后一次按顺序刷出；若已有 deferred，新输出拼到其后同一次写出，修复顺序反转；`geometry` 与 `is_active()`。 |
| `src/term/lineedit.rs` | `InputLine` 增加 `defer_draw/dirty/resize_seen`：队列里还有字符时只更新缓冲，不每键重绘；队列排空/超时后画一次。空闲输入区也等尺寸稳定再重绘并只调一次 `ensure_cursor_footer_visible`。`KeyWatcher` 一次排空已入队的粘贴/连发键，只调用一次 `footer.draw()`。 |
| `src/platform/windows.rs` | 新增非阻塞 `RawTerm::has_pending_key`：`PeekConsoleInputW` 看最多 8 条记录，按与实际读取一致的 `is_character_key` 判定（忽略 key-up 与纯修饰键，避免每次正常按键都延迟 100ms）；仅用于合并重绘，不改变输入内容。 |
| `src/platform/unix.rs` | 提供同签名空实现（该 coalescing 只针对 Windows conhost）；Unix 行为不变。 |
| `src/agent/tools/mod.rs` | `print_action_line` 把 `$` 行和 diff 组成一个字符串经 `term::live::write_stderr` 写出；移除直接被绕过的裸 diff 写入。 |
| `src/core/http.rs` | 重试提示在 footer 活动期间同样经 `live::write_stderr`；非活动路径保留原 spinner 行清理。 |
| `src/agent/session/mod.rs`、`src/agent/audit.rs` | 压缩提示、审计警告在 footer 活动期间改走 live writer，避免第二次出现状态栏被覆盖。 |
| `docs/architecture.md` | 在 REPL/terminal 合同里记录尺寸稳定窗口、输入重绘合并与 chrome 单写路径。 |
| `.github/ci_windows_conhost_stability.py`、两个 Windows workflow | 新增并接入原生 conhost 回归：工具行期间状态栏/输入框完整、流式+快速 resize 不崩不丢、长中文草稿能迅速恢复交互。 |

另有小的 clippy 修正（`has_pending_key` 的冗余闭包、`windows.rs` 里同文件的
`needless_borrow`），不改变行为。

## 4. 对照与回归结果

环境：OS 10.0.19045；conhost 10.0.19041.1；Windows Terminal 便携版 1.25.3551.0
（从官方 release 解压，非替换系统 conhost）。

| 对象 | 场景 | 结果 |
|---|---|---|
| 上游官方 v0.7.0 发布二进制（GitHub `imjiaoyuan/yak` `v0.7.0`，`yak-x86_64-pc-windows-msvc.zip`，SHA-256 `FD47B86E…A23684`） | 原生 conhost，5000 行中文流式 | 通过，0.5s，无新崩溃事件 |
| 上游官方 v0.7.0 发布二进制 | 原生 conhost，10 轮工具输出 | 运行至 `stress tool done`，但固定底栏的提示行在该测试视口读取中未出现；120s 超时仅为测试 predicate 未匹配，期间无新 popup / 进程未崩溃 |
| 维护 v6 基线（`C:\windows\yak.exe`） | 原生 conhost，20000 行流式 + 53 次窗口 resize | 未崩溃；但旧 footer/输入重绘缺陷可复现 |
| 维护 v6 基线 | 80 行中文草稿粘贴后 Ctrl+C/退出 | 失败：>13s 仍清不完输入队列（回归测试能稳定复现） |
| 维护 v6 基线 | 新增 `ci_windows_conhost_stability.py`（预置草稿 + 长折行动作行） | 失败：状态栏/输入框缺失，折行第二行出现 `…tool output 中文'控制及复杂任务协同能力。▏`，与用户截图一致 |
| 修复版 release | 同上 | 通过：动作行两行、状态行、完整草稿输入框各占一行 |
| 修复版（`target/debug/yak.exe`，含当前 6 版工作树 WIP） | 原生 conhost，20000 行 + 约 123 次容错 resize | 通过，5.7s，无新 popup |
| 修复版 | 粘贴 6000 中文字符（按行拆分）、15 次模型/工具轮、并发 resize | 通过，无新 popup |
| 修复版 | cmd.exe 宿主，流式 2000 行 + 工具 5 轮 | 通过，exit 0 |
| 修复版 | Windows PowerShell 宿主，同上 | 通过，exit 0 |
| 修复版 | 80 行中文草稿粘贴 | 通过，3s 内退出 |
| 修复版 | Windows Terminal 1.25 便携版：流式 + 86 次 console resize + 工具轮 | 通过，exit 0 |
| 维护 v6 基线 | Windows Terminal：流式 + 39 次 resize + 工具轮 | 通过（说明该版本 WT 下旧 bug 未以崩溃形式出现） |
| 发布构建修复版（`target/release/yak.exe`，`yak, version 0.7.0-6`） | 原生 conhost，新稳定性脚本 / 布局 / terminal+late-setting | 全部通过（分别 8s / 10s / 9s） |
| 发布构建修复版 | 原生 conhost，20000 行 + 69 次 resize | 通过，5.5s，无新 popup |
| 发布构建修复版 | Windows Terminal 1.25：流式 + 384 次 resize + 工具轮 | 通过，exit 0 |
| 发布构建修复版 | 长时运行：100000 行中文/emoji/组合字符 + 302 次 resize（62.6s） | 通过，无新 popup |

对照测试全部结束后复查日志：System `Application Popup` 中没有 RecordId > 252199 的新 `conhost/yak`
记录，Application 中也没有新的 conhost/yak Event 1000/1001；测试各自创建的隐藏 conhost
都正常退出。09:04:06 的 `252199` 仍是本机唯一一条 Yak 相关的 conhost 崩溃弹窗记录。

原生回归脚本（修复版）：

- `python .github/ci_windows_conhost_stability.py target/debug/yak.exe` → passed
- `python .github/ci_windows_live_layout.py target/debug/yak.exe` → passed
- `python .github/ci_windows_live_terminal.py target/debug/yak.exe` → passed
- 追加 `--late-setting` → passed
- `cargo test live::tests` → 4 passed；`cargo test lineedit::tests` → 22 passed
- `cargo test` 全量：**718 passed / 2 failed / 9 ignored**。两个失败都在工作树原有的
  未提交 WIP 区域，与本次终端修复无关：
  - `agent::ext::tests::argv_mode_picks_the_declared_argument_by_name`
    （测试调用的外部程序在本机 PATH 中找不到）
  - `agent::permission::tests::write_target_sanity_refuses_roots_directories_and_system_dirs`
    （WIP `permission.rs` 对 `C:\Windows\...\hosts` 的校验未拒绝）
- `cargo clippy --all-targets -- -D warnings` 仍受原有 WIP 的 30+ 条 lint 影响；
  本次新增/触碰代码产生的告警已清零（剩余告警位于 WIP 的 `multi.rs`、`ext/tests.rs`、
  `audit.rs` 等）。全量 `cargo fmt --check` 同样受原有 WIP 未格式化影响；本次新增
  文件已遵循 rustfmt。

### 未能闭环的部分（如实记录）

- 本机 conhost 已经包含若干旧版修复（例如在本机单独验证 Microsoft Terminal #14759 的
  `SetConsoleScreenBufferSize` 滚动回删复现未再崩溃），本次 **没有在修复前稳定复现
  出同一条 09:04:06 的 popup**。因此
  无法以单一触发用例断言“就是这个 API/序列”导致那天的一次崩溃；事件日志也确实
  没有可用的异常码/模块/offset。修复覆盖了已证实可复现的状态栏覆盖、粘贴重绘风暴
  与 resize 并发竞态，并移除了 resize 中段的所有 footer 擦除/视口调整。
- `C:\Windows\System32\conhost.exe` 是系统组件；若后续在新系统上仍出现同类 popup，
  建议保留 WER dump（开启 LocalDumps）并以 Windows Terminal 的 OpenConsole 做
  同机 A/B。这不影响本次 Yak 侧修复，也不作为规避手段。

## 5. 外部佐证

- Microsoft Terminal #14759：`conhost.exe` 在滚动回删后 `0xc0000409`（`__fastfail`），
  提供可复现 C 代码与 Event 1000/1001 样例。
  <https://github.com/microsoft/terminal/issues/14759>
- Microsoft Terminal #9461：`SetConsoleWindowInfo`/缓冲区尺寸导致 conhost 未处理异常。
  <https://github.com/microsoft/terminal/issues/9461>
- VS Code #243630：原生 cmd 中打印输出、输入未提交文本后拖动终端高度触发 conhost
  基于堆栈的缓冲区溢出。
  <https://github.com/microsoft/vscode/issues/243630>
- AtomCode issue #540 / PR #947：经典 conhost 在 resize 期间对逐行 `CUP+EL` 擦除
  脉冲触发 `0xc0000409`；修复强调避免 resize 中段的分散擦除、缩成整屏/逐行紧凑输出。
  <https://atomgit.com/atomgit_atomcode/atomcode/issues/540>
  <https://gitcode.com/atomgit_atomcode/atomcode/pull/947/discuss>
