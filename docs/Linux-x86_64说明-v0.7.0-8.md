# Yak v0.7.0-8 Linux x86_64（Debian 13）说明

发布日期：2026-12-23  
程序版本：`yak, version 0.7.0-8`  
发布页面：[llm-yak-v0.7.0-8](https://github.com/gukey/llm/releases/tag/llm-yak-v0.7.0-8)（Linux 资产为同一 Release 下的附加下载；Windows 正式资产与标签未变）

## 下载

- [完整包 yak-v0.7.0-8-linux-x86_64-debian13.tar.gz](https://github.com/gukey/llm/releases/download/llm-yak-v0.7.0-8/yak-v0.7.0-8-linux-x86_64-debian13.tar.gz)（推荐；包内 `yak` 保留 `0755` 权限，并含 `yak.sha256`、`README.txt`）
- [完整包 SHA-256 校验文件](https://github.com/gukey/llm/releases/download/llm-yak-v0.7.0-8/yak-v0.7.0-8-linux-x86_64-debian13.tar.gz.sha256)
- [单独的 Linux 可执行文件 yak-linux-x86_64-v0.7.0-8](https://github.com/gukey/llm/releases/download/llm-yak-v0.7.0-8/yak-linux-x86_64-v0.7.0-8)
- [单独二进制的 SHA-256 文件](https://github.com/gukey/llm/releases/download/llm-yak-v0.7.0-8/yak-linux-x86_64-v0.7.0-8.sha256)
- [Linux 构建与安装说明 README](https://github.com/gukey/llm/releases/download/llm-yak-v0.7.0-8/README-linux-x86_64-debian13.txt)

| 资产 | 大小 | SHA-256 |
| --- | ---: | --- |
| `yak-v0.7.0-8-linux-x86_64-debian13.tar.gz` | 2,511,765 字节 | `405953717c2d9649ff0f4efbdceec570abf9661151cc3f1de82a5b34add2eb8c`（压缩包本身） |
| `yak-v0.7.0-8-linux-x86_64-debian13.tar.gz.sha256` | 108 字节 | 校验压缩包 |
| `yak-linux-x86_64-v0.7.0-8` | 5,411,736 字节（5.16 MiB） | `9e74f45e4c409c68b9199ae7f64eca8b6d8c6ba10e6a26d7d39c1a59a246bd00` |
| `yak-linux-x86_64-v0.7.0-8.sha256` | 92 字节 | 内容 `<sha256>  yak-linux-x86_64-v0.7.0-8\n`（无 BOM） |
| `README-linux-x86_64-debian13.txt` | 2,440 字节 | 构建与安装说明 |

## 构建与兼容性

- 源码：Yak v0.7.0-8 已发布生产源码（与 `llm-yak-v0.7.0-8` 标签对应的生产代码一致；Linux 构建记录在发布后的分支文档提交中）。
- 交叉构建：Rust `1.100.1`（target `x86_64-unknown-linux-gnu`）+ `cargo-zigbuild 0.25.0` + Zig `0.15.2`。
- ELF：ELF64 little-endian、x86_64、PIE（ET_DYN）、x86-64 baseline、Release 优化且 strip。
- glibc 链接基线：**2.17**；所需最高 glibc 符号版本 `GLIBC_2.17`。
- 动态依赖：`libpthread.so.0`、`libc.so.6`、`libdl.so.2`；解释器 `/lib64/ld-linux-x86-64.so.2`。
- 面向 Debian 13（trixie，glibc 2.41）交付；glibc 2.17 的链接基线也兼容使用 glibc 的较旧 x86_64 Debian。

## 验证记录

在 GitHub Actions 的 `debian:trixie` 容器（Debian 13.8，x86_64，glibc `2.41-12+deb13u6`）中，对 SHA-256 为 `9e74f45e…` 的精确二进制实际运行（临时验证 run `51372297364`）：

- `ldd` 全部动态依赖解析成功；
- `./yak --version` → `yak, version 0.7.0-8`；
- `./yak --help` 正常输出；
- `./yak --rpc --approval allow` 使用隔离的 mock `config.json` 启动，输出 `session` 事件并由 `exit` 返回 0。

Release 上传后已重新下载 tar.gz、单独二进制及各自 `.sha256`，实际 SHA-256 与校验文件、Release 元数据一致。

**未在 Linux 端重新验证的范围**：真实模型 API、完整终端交互/原生控制台、Linux 原生 Cargo 测试套件；这些能力与 Windows 版共用已通过 v0.7.0-8 验收的生产源码。安装后请自行配置 Provider / `~/.yak/config.json`，资产不包含 API Key 或用户配置。

## 安装

```bash
curl -LO https://github.com/gukey/llm/releases/download/llm-yak-v0.7.0-8/yak-v0.7.0-8-linux-x86_64-debian13.tar.gz
curl -LO https://github.com/gukey/llm/releases/download/llm-yak-v0.7.0-8/yak-v0.7.0-8-linux-x86_64-debian13.tar.gz.sha256
sha256sum -c yak-v0.7.0-8-linux-x86_64-debian13.tar.gz.sha256
tar -xzf yak-v0.7.0-8-linux-x86_64-debian13.tar.gz
sha256sum -c yak.sha256
chmod +x yak
./yak --version
# yak, version 0.7.0-8

# 可选安装到用户目录
install -m 0755 yak ~/.local/bin/yak
export PATH="$HOME/.local/bin:$PATH"
```
