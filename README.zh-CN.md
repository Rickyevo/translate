<div align="center">

[English](README.md) · **简体中文** · [日本語](README.ja.md) · [한국어](README.ko.md)

<img src="assets/icons/app/app-256.png" alt="Translate 应用图标" width="96" height="96">

# Translate

**纯 Rust 打造的 Windows 轻量翻译助手 — 零 WebView2，常驻约 28 MiB 内存。**<br>
微信输入法 / 微软拼音候选词实时翻译 + 多引擎划词弹窗 + 文献翻译与多轮追问 + 英语批改 + 770k 离线词典生词本 + 系统 OCR。

[![最新版本](https://img.shields.io/github/v/release/Rickyevo/translate?label=release&color=00896d)](https://github.com/Rickyevo/translate/releases/latest)
[![下载量](https://img.shields.io/github/downloads/Rickyevo/translate/total?color=00896d)](https://github.com/Rickyevo/translate/releases)
[![纯 Rust](https://img.shields.io/badge/built%20with-Pure%20Rust%20%2B%20Slint%20%2B%20Direct2D-00896d)](#架构)
[![平台](https://img.shields.io/badge/platform-Windows%2010%20%7C%2011%20x64-0078d4)](#运行要求)
[![许可证：MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

[**下载 v0.3.2**](https://github.com/Rickyevo/translate/releases/latest) ·
[快速开始](#快速开始) ·
[核心功能](#核心功能) ·
[快捷键](#快捷键) ·
[架构](#架构) ·
[隐私](#隐私)

<br>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="screenshots/readme/hero-en-dark.png">
  <img alt="微信输入法候选的英文译文和第一候选完整预览" src="screenshots/readme/hero-en-light.png">
</picture>

</div>

<br>

自 **v0.3.0** 起，Translate 已完成**纯 Rust 重构**（单可执行文件 `Translate.exe`，彻底告别 Python / Node.js / WebView2）：候选翻译浮窗采用 **Direct2D + DirectWrite** 原生绘制；设置、翻译弹窗、生词本与 OCR 全部为按需拉起的 **Slint** 子进程，**关闭即销毁（后台 0 额外内存）**。

## 核心功能

| 模块 | 亮点 |
|---|---|
| **输入法候选实时翻译** | 打字时在 **微信输入法** / **微软拼音** 候选条下方实时显示译文；`Alt+1…9` 直接上屏，`Alt+Shift+1…9` 复制，不抢焦点。 |
| **多引擎对照弹窗** | 划词（`Alt+Q`）与输入（`Alt+W`）支持 **Bing 词典、Google、Bing、腾讯 TransMart、Yandex**（免 Key，自动跟随系统代理；Google 支持多源自动回退重试及「默认使用备用方案」开关）以及按需 **AI 翻译**（默认关闭自动调用，节省费用）。单词翻译统一渲染为词条卡片（音标、词性标签、加粗主释义与次要释义、词形与编号例句）。支持自定义引擎顺序、9 语言下拉选择与一键合并换行。 |
| **文献翻译 & 多轮追问** | 主栏聚焦单份严谨学术译文与术语卡（一键存词）；同级 **追问栏** 基于原生多轮 `messages` 上下文（自动锚定原文与严谨译文，保留最近 12 条 / 6 轮，容易命中厂商前缀缓存），支持 Markdown 加粗、列表、行内代码渲染与划选复制。 |
| **英语批改** | 对照中文原意生成 **修正版 / 更自然 / 更书面 / 更简短** 四个版本，附逐词红删绿增对照与简短修改说明，可一键收藏表达。 |
| **770k 离线词典 & 独立生词本** | 基于 Windows 自带 `Cabinet.dll` LZMS 无损分块压缩全量 **ECDICT（770,611 词条）** + **CC-CEDICT**，配高频前缀索引与 6 块 LRU 缓存（整包仅约 **34.7 MiB**）。内置独立 SQLite（`winsqlite3.dll`，零外部软件依赖）：掌握度与星标收藏互不冲突，手动存词自动补全音标与释义，离线未命中的新词联网查回后自动缓存至独立 `dict_cache` 表（不污染生词本），支持导出 CSV / Markdown。 |
| **截图 OCR** | 调用系统内置 `Windows.Media.Ocr`（`Alt+S` 识字 / `Alt+D` 截图翻译），双语自动择优防纯英文误出中文，支持暗底反色与灰度预处理、按文本宽度自适应窗口、实时合并换行及 PDF 行尾断词连接。 |
| **整洁设置与模型预设** | 重组为 9 个分组页面，全部快捷键支持自定义录制；浅深主题跟随系统，中/英/日/韩界面严格统一。内置 **DeepSeek、MiniMax、智谱 GLM、硅基流动、通义千问、Kimi、OpenRouter、OpenCode Go、Ollama、自定义**。 |

<div align="center">
<table>
  <tr>
    <td align="center" width="50%">
      <img src="screenshots/readme/v03-vocab-light.png" alt="离线词典与独立生词本界面" width="100%">
      <sub><b>770k 离线词典 &amp; 生词本</b>（浅色）</sub>
    </td>
    <td align="center" width="50%">
      <img src="screenshots/readme/v03-popup-followup-light.png" alt="文献追问栏 Markdown 渲染效果" width="100%">
      <sub><b>文献追问栏</b>（Markdown + 多轮对话）</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="screenshots/readme/v03-settings-zh-light.png" alt="设置概览页" width="100%">
      <sub><b>设置概览</b>（浅色）</sub>
    </td>
    <td align="center" width="50%">
      <img src="screenshots/readme/v03-popup-en-dark.png" alt="多引擎翻译弹窗深色模式" width="100%">
      <sub><b>多引擎弹窗</b>（深色）</sub>
    </td>
  </tr>
</table>
</div>

## 快速开始

1. 从 [Releases](https://github.com/Rickyevo/translate/releases/latest) 下载 `Translate-0.3.0-win-x64.zip`。
2. 解压到任意目录（例如 `%LOCALAPPDATA%\Programs\Translate`）。
3. 运行 `Translate.exe`。无需安装器、管理员权限、Python、Node.js 或 WebView2。

> [!TIP]
> 不配 API Key 也能直接使用：输入法单词离线英译、免 Key 多引擎弹窗、770k 离线词典、生词本收藏与截图 OCR。填写 Key 后（设置 → AI 服务）即可解锁句子级输入法翻译、AI 弹窗翻译、文献翻译、追问栏与英语批改。

## 快捷键

所有快捷键均可在 **设置 → 快捷键** 中自定义录制并自动检测冲突。

| 默认按键 | 操作 |
|---|---|
| <kbd>Alt</kbd>+<kbd>1</kbd> … <kbd>9</kbd> | 上屏对应候选译文 |
| <kbd>Alt</kbd>+<kbd>Shift</kbd>+<kbd>1</kbd> … <kbd>9</kbd> | 复制对应候选译文 |
| <kbd>Alt</kbd>+<kbd>&#96;</kbd> | 显示或隐藏完整预览 |
| <kbd>Alt</kbd>+<kbd>↑</kbd> / <kbd>↓</kbd> | 切换预览候选词 |
| <kbd>Alt</kbd>+<kbd>PgUp</kbd> / <kbd>PgDn</kbd> | 滚动完整预览 |
| <kbd>Alt</kbd>+<kbd>0</kbd> | 显示或隐藏浮窗 |
| <kbd>Alt</kbd>+<kbd>Q</kbd> | 划词翻译弹窗 |
| <kbd>Alt</kbd>+<kbd>W</kbd> | 输入翻译弹窗 |
| <kbd>Alt</kbd>+<kbd>S</kbd> | 截图识字（可编辑 OCR） |
| <kbd>Alt</kbd>+<kbd>D</kbd> | 截图翻译（OCR → 弹窗） |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>P</kbd> | 暂停或恢复翻译 |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>O</kbd> | 打开设置 |

## 架构

```mermaid
flowchart LR
  IME["微信输入法 / 微软拼音"] --> HOST["Translate.exe（纯 Rust 主进程）"]
  HOST --> ENG["内置翻译引擎<br/>（缓存 + 词典 + 免 Key + AI）"]
  HOST --> D2D["Direct2D + DirectWrite<br/>候选浮窗与预览"]
  HOST -. 按需启动 .-> UI["Slint 工具窗口<br/>（设置 · 弹窗 · 生词本 · OCR）"]
  UI --> DB["vocab.db（winsqlite3.dll）"]
  ENG --> LZMS["ecdict.lzms + cedict.lzms<br/>（Windows Cabinet.dll）"]
```

- **零 WebView2：** 浮窗用原生 Direct2D/DirectWrite，工具窗口用 Slint 软件渲染（Parley + 系统字体）。
- **零额外依赖库：** 压缩解压、SQLite、OCR、凭据存储全部直接调用 Windows 系统组件。
- **体积与内存：** 解压后约 **34.7 MiB**（含全量压缩词库；旧版 v0.2.4 为 156 MiB），主进程常驻约 **28 MiB WS / 7–8 MiB 私有内存**。

## 隐私

- **API Key 安全：** 仅保存在 **Windows 凭据管理器**（`Translate:service:<provider>`），不写入配置文件、日志或仓库。
- **代理零入侵：** 网络请求自动跟随系统代理，软件不会修改任何系统网络设置。
- **无账号与遥测：** 候选文本只发往你选择的服务；开启「仅本地模式」时不发起任何外部翻译请求。详见 [隐私说明（英文）](docs/privacy.md)。

## 运行要求

- **系统：** Windows 10 或 11，x64
- **输入法：** 微信输入法 和/或 微软拼音（仅使用弹窗 / 生词本 / OCR 时可选）
- **旧版回滚：** 旧版 Python / Tauri `v0.2.4` Release 与 tag 完整保留。

## 从源码构建

需要 Windows 10/11 x64 与 Rust（MSVC 工具链）：

```powershell
cargo build --offline --release --manifest-path rust/Cargo.toml --bin Translate
```

运行真实词库单元测试：

```powershell
$env:TRANSLATE_DICT_DIR = "path\to\data"
cargo test --manifest-path rust/Cargo.toml -p translate-shared
```

## 许可证与致谢

[MIT](LICENSE) © 2026 Rickyevo

发行包随附的离线词库许可证：
- [ECDICT](https://github.com/skywind3000/ECDICT) — MIT License（`data/ecdict.LICENSE`）
- [CC-CEDICT](https://www.mdbg.net/chinese/dictionary?page=cedict) — CC BY-SA 4.0（`data/cedict.LICENSE`）

<div align="center"><sub>Translate 是独立开源项目，与腾讯、微信或微软无隶属或背书关系。</sub></div>
