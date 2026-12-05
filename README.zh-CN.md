<div align="center">

[English](README.md) · [Русский](README.ru.md) · 简体中文

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/media/writepilot-lockup-white.svg">
  <img src="docs/media/writepilot-lockup-dark.svg" alt="WritePilot" width="340">
</picture>

**适用于任何 Windows 应用的后台写作助手。**<br>
在光标处提示句子的后半部分，并就地改写选中的文字。<br>
模型在你的电脑上运行。无需账号，云端不保存任何内容。

<a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0-blue" alt="License: GPL-3.0"></a>
<img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078D4" alt="Windows 10 | 11">
<a href="https://github.com/fixyourplatform/writepilot/releases/latest"><img src="https://img.shields.io/github/v/release/fixyourplatform/writepilot" alt="Latest release"></a>
<a href="https://github.com/fixyourplatform/writepilot/releases"><img src="https://img.shields.io/github/downloads/fixyourplatform/writepilot/total" alt="Downloads"></a>
<a href="https://github.com/fixyourplatform/writepilot/stargazers"><img src="https://img.shields.io/github/stars/fixyourplatform/writepilot" alt="Stars"></a>

<a href="https://github.com/fixyourplatform/writepilot/releases/latest"><img src="https://img.shields.io/badge/%E4%B8%8B%E8%BD%BD%20Windows%20%E7%89%88-%E6%9C%80%E6%96%B0%E7%89%88%E6%9C%AC-2ea44f?style=for-the-badge&logo=windows11&logoColor=white" alt="下载 Windows 版"></a>

[便携版](https://github.com/fixyourplatform/writepilot/releases/latest) · [项目介绍](https://goldenllama.lol/experiments/writepilot/)

<img src="docs/media/caret.gif" alt="输入时光标处出现建议，按 Tab 接受" width="830">

</div>

## 就在你平时写字的地方

邮件、聊天软件、浏览器、编辑器。WritePilot 驻留在系统托盘，直接在你正在输入的文本框里工作，不必把文字复制到 AI
聊天窗口，也不必发送到云端。

| | |
| --- | --- |
| **光标处** | 直接在光标处提示句子的后半部分。按 `Tab` 接受。 |
| **Rewrite，`Ctrl+D`** | 就地改写选中的文字：换一种语气，缩短或扩写。 |
| **错别字与表情符号** | 修正拼写错误；输入 `:名称` 时找到对应的表情符号。 |
| **文本框周围的内容** | 会参考文本框周围可见的文字。识别在本机完成，不会发送到任何地方。 |
| **你的风格（可选）** | 可以根据本地加密数据库适应你的写作方式。密码和密钥永远不会被保存。 |
| **规则与统计** | 为特定应用和网站设置自己的规则，并统计它补全和改写的字数。 |
| **显卡或处理器** | 模型通过 CUDA 或 Vulkan 在显卡上运行，也可以在处理器上运行。 |

## 动态演示

**Rewrite。** 选中文字，按 `Ctrl+D`，选择要做的操作。

<img src="docs/media/rewrite.gif" alt="在 Rewrite 窗口中就地改写选中的文字" width="830">

**错别字与表情符号。**

<img src="docs/media/typos.gif" alt="修正拼写错误，并按名称找到表情符号" width="830">

**你的风格。**

<img src="docs/media/style.gif" alt="建议会贴近你的写作方式" width="830">

**设置。**

<img src="docs/media/tabs.gif" alt="设置窗口一览" width="830">

## 安装

1. 下载[安装程序](https://goldenllama.lol/writepilot/WritePilot-setup-x64.exe)或
   [便携版](https://goldenllama.lol/writepilot/WritePilot-portable-x64.zip)。需要 64 位 Windows 10 或 11。
2. 首次运行时，向导会根据你的硬件选择模型（Gemma 或 Qwen，GGUF 格式）并下载。
3. 在任何地方输入。`Tab` 接受建议，`Ctrl+D` 打开 Rewrite。

界面支持英语、俄语和简体中文。

## 隐私

- 一切都在本地模型上运行。只有在你自行配置之后，才会使用云端模型。
- 你输入的内容不会发送到任何地方，也不会写入磁盘，除非你开启个性化。开启后，文字保存在本机的加密数据库中；
  密码框永远不会被记录。
- 应用会在 `goldenllama.lol` 检查新版本。更新带有签名（minisign，Ed25519），安装前会校验。
- “Send technical diagnostics” 会发送版本、错误和组件状态，保留 14 天。不包含文字、剪贴板内容和屏幕截图。

## 工作原理

- **Rust 核心**（`crates/`）：键盘钩子、通过 UI Automation 读取当前文本框、文字替换、建议逻辑。
- **模型**通过 [llama.cpp](https://github.com/ggml-org/llama.cpp) 在独立的工作进程中运行：先 CUDA，再 Vulkan，
  最后处理器。
- **建议浮层**使用 DirectComposition、Direct2D 和 DirectWrite 绘制，字体与文本框一致。
- **设置和向导**使用 C# 和 WinUI 3（`ui/`）。
- **存储**使用带 SQLCipher 的 SQLite；密钥由 DPAPI 保护。

## 从源码构建

在 Windows 上，需要 Rust 和 .NET 10 SDK：

```
cargo build --workspace --locked
cargo build --manifest-path app/Cargo.toml --locked
dotnet restore ui/WritePilot.UI.sln --locked-mode -p:Platform=x64
dotnet build ui/WritePilot.UI.sln --no-restore -p:Platform=x64
cargo test -p writepilot-core --locked
```

第一条命令构建库，第二条构建 `writepilot.exe`（它是独立的工作区）。引擎测试（`cargo test --workspace`）需要 llama.cpp
库、若干模型文件和 NVIDIA 显卡；失败的测试会指出缺少的变量（`WRITEPILOT_LLAMA_DIR`、`WRITEPILOT_TEST_MODEL`、
`WRITEPILOT_GEMMA_MODEL`、`WRITEPILOT_GEMMA3_MODEL`）。本仓库暂不包含安装包的打包流程。

## 作者

产品与决策：GoldenLlama；实现：Claude 和 Codex 智能体。

## 许可证

WritePilot 采用 [GNU 通用公共许可证第 3 版或更高版本](LICENSE)授权。
WritePilot 名称和标志不在该许可证范围内。

## 第三方许可证

| 组件 | 许可证 |
| --- | --- |
| [llama.cpp](https://github.com/ggml-org/llama.cpp) | MIT |
| Rust crate（见 `Cargo.lock`） | MIT、Apache-2.0、BSD-3-Clause、ISC、Zlib、Unicode-3.0；`spellbook` — MPL-2.0；`webpki-roots` — CDLA-Permissive-2.0 |
| Windows App SDK、Windows Community Toolkit | MIT |
| [Fluent UI System Icons](https://github.com/microsoft/fluentui-system-icons) | MIT |
| Inter、Lato、Roboto、Open Sans、Nunito、Nunito Sans、Source Sans 3、JetBrains Mono、Source Code Pro | SIL Open Font License 1.1 |
| Hunspell 词典 `en_US`（SCOWL，Kevin Atkinson）和 `ru_RU`（Alexander Lebedev） | SCOWL 和 BSD 风格许可证，全文见 `crates/core/dict/` |
| [FrequencyWords](https://github.com/hermitdave/FrequencyWords) 词频表（Hermit Dave） | CC BY-SA 4.0 |
| 来自 Unicode CLDR 的表情符号名称和关键词 | Unicode License v3 |
| 来自 [gitleaks](https://github.com/gitleaks/gitleaks) 的密钥检测规则 | MIT |
| NSIS 安装程序 | zlib/libpng |
| 模型（Gemma、Qwen） | 由应用下载，不随安装包分发；各自适用其许可条款 |
