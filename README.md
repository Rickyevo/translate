<div align="center">

**English** · [简体中文](README.zh-CN.md) · [日本語](README.ja.md) · [한국어](README.ko.md)

<img src="assets/icons/app/app-256.png" alt="Translate app icon" width="96" height="96">

# Translate

**Pure-Rust Windows translation companion — zero WebView2, ~28 MiB resident RAM.**<br>
Real-time IME candidate translation for WeChat Input Method & Microsoft Pinyin, plus a multi-engine popup, academic literature reader with follow-up Q&A, English writing check, offline 770k dictionary, vocabulary manager, and Windows OCR.

[![Latest release](https://img.shields.io/github/v/release/Rickyevo/translate?label=release&color=00896d)](https://github.com/Rickyevo/translate/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/Rickyevo/translate/total?color=00896d)](https://github.com/Rickyevo/translate/releases)
[![Pure Rust](https://img.shields.io/badge/built%20with-Pure%20Rust%20%2B%20Slint%20%2B%20Direct2D-00896d)](#architecture)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%20%7C%2011%20x64-0078d4)](#requirements)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

[**Download v0.3.2**](https://github.com/Rickyevo/translate/releases/latest) ·
[Quick start](#quick-start) ·
[Features](#features) ·
[Shortcuts](#keyboard-shortcuts) ·
[Architecture](#architecture) ·
[Privacy](#privacy)

<br>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="screenshots/readme/hero-en-dark.png">
  <img alt="The Translate panel listing WeChat Input Method candidates with their English translations" src="screenshots/readme/hero-en-light.png">
</picture>

</div>

<br>

Starting in **v0.3.0**, Translate has been rewritten in **pure Rust** as a single portable executable (`Translate.exe`, zero Python/Node/WebView2 runtime). The candidate panel renders natively with **Direct2D + DirectWrite**; Settings, Translation Popup, Vocabulary & Stars, and OCR run as on-demand **Slint** subprocesses that exit immediately when closed (**0 extra idle RAM**).

## Features

| Area | Highlights |
|---|---|
| **Live IME Translation** | Shows translations under **WeChat Input Method** and **Microsoft Pinyin** candidates while you type. Insert with `Alt+1…9` or copy with `Alt+Shift+1…9` without losing focus. |
| **Multi-engine Popup** | Selection (`Alt+Q`) and input (`Alt+W`) translation across **Bing Dict, Google, Bing, Tencent TransMart, Yandex** (keyless, system-proxy aware, with automatic Google backup-source retry & a **Default to backup Google source** toggle) and **on-demand AI** (off by default to save API cost). Every single-word result renders as a structured dictionary entry card (phonetics, POS badge, bold primary meaning, secondary glosses, word forms, numbered examples). Customizable order, 9-language dropdown, and one-click line-break merging. |
| **Literature & Follow-up Q&A** | One rigorous academic translation with term cards and one-click vocab saving, paired with a same-level **Follow-up** tab using native multi-turn `messages` (automatically anchored with the passage and translation, last 12 messages / 6 rounds) and rich Markdown rendering (bold, lists, inline code, selectable copy). |
| **English Writing Check** | Compares your draft against your intended Chinese meaning with **Corrected / Natural / Formal / Concise** rewrites, word-level diff chips, and brief notes. |
| **Offline Dictionary & Vocab** | Losslessly compressed **ECDICT (770,611 entries)** + **CC-CEDICT** via Windows `Cabinet.dll` LZMS with a hot prefix index and 6-block LRU cache (~34.7 MiB total package). Built-in SQLite library (`winsqlite3.dll`, zero external apps) keeps mastery status and ★ stars independent, auto-enriches manually saved words, caches online-fetched unseen terms in a separate local `dict_cache` table (never polluting your vocab list), and exports CSV / Markdown. |
| **Windows OCR** | Offline keyless capture via `Windows.Media.Ocr` (`Alt+S` text / `Alt+D` translate) with dual-language auto-selection (`en-US` / `zh-Hans-CN`), grayscale & dark-background inversion, text-fitted window sizing, live line-break merging, and PDF end-of-line hyphen joining. |
| **Customizable & Clean** | 9 grouped Settings pages, fully customizable shortcuts, light/dark themes following Windows, strict single-language UI (`English` / `简体中文` / `日本語` / `한국어`), and 10 AI presets (**DeepSeek, MiniMax, GLM, SiliconFlow, Qwen, Kimi, OpenRouter, OpenCode Go, Ollama, Custom**). |

<div align="center">
<table>
  <tr>
    <td align="center" width="50%">
      <img src="screenshots/readme/v03-vocab-light.png" alt="Offline dictionary and vocabulary manager" width="100%">
      <sub><b>Offline 770k Dictionary &amp; Vocabulary</b> (Light)</sub>
    </td>
    <td align="center" width="50%">
      <img src="screenshots/readme/v03-popup-followup-light.png" alt="Literature follow-up Q&A with Markdown rendering" width="100%">
      <sub><b>Literature Follow-up Q&amp;A</b> (Markdown + Multi-turn)</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="screenshots/readme/v03-settings-en-dark.png" alt="Settings overview in dark mode" width="100%">
      <sub><b>Settings Overview</b> (Dark)</sub>
    </td>
    <td align="center" width="50%">
      <img src="screenshots/readme/v03-popup-en-dark.png" alt="Multi-engine translation popup in dark mode" width="100%">
      <sub><b>Multi-engine Popup</b> (Dark)</sub>
    </td>
  </tr>
</table>
</div>

## Quick start

1. Download `Translate-0.3.0-win-x64.zip` from [Releases](https://github.com/Rickyevo/translate/releases/latest).
2. Unzip it anywhere (for example `%LOCALAPPDATA%\Programs\Translate`).
3. Run `Translate.exe`. No installer, admin rights, Python, Node.js, or WebView2 required.

> [!TIP]
> Without an API key, IME single-word translation, all keyless popup web engines, the 770k offline dictionary, Vocabulary & Stars, and Windows OCR all work out of the box. Add an AI key in **Settings › AI Service** for sentence-level IME translation, AI popup translation, Literature Translation, Follow-up Q&A, and English Writing Check.

## Keyboard shortcuts

All shortcuts can be customized in **Settings › Shortcuts** (with conflict detection).

| Default keys | Action |
|---|---|
| <kbd>Alt</kbd>+<kbd>1</kbd> … <kbd>9</kbd> | Insert IME candidate translation |
| <kbd>Alt</kbd>+<kbd>Shift</kbd>+<kbd>1</kbd> … <kbd>9</kbd> | Copy IME candidate translation |
| <kbd>Alt</kbd>+<kbd>&#96;</kbd> | Show or hide full preview |
| <kbd>Alt</kbd>+<kbd>↑</kbd> / <kbd>↓</kbd> | Preview previous / next candidate |
| <kbd>Alt</kbd>+<kbd>PgUp</kbd> / <kbd>PgDn</kbd> | Scroll full preview |
| <kbd>Alt</kbd>+<kbd>0</kbd> | Show or hide candidate panel |
| <kbd>Alt</kbd>+<kbd>Q</kbd> | Selection translate popup |
| <kbd>Alt</kbd>+<kbd>W</kbd> | Input translate popup |
| <kbd>Alt</kbd>+<kbd>S</kbd> | Screenshot OCR (editable text) |
| <kbd>Alt</kbd>+<kbd>D</kbd> | Screenshot OCR → Translate popup |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>P</kbd> | Pause or resume |
| <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>O</kbd> | Open Settings |

## Architecture

```mermaid
flowchart LR
  IME["WeChat IME / Microsoft Pinyin"] --> HOST["Translate.exe (Pure Rust Host)"]
  HOST --> ENG["In-process Engine<br/>(Cache + Dict + Free + AI)"]
  HOST --> D2D["Direct2D + DirectWrite<br/>Candidate Panel &amp; Preview"]
  HOST -. on demand .-> UI["Slint Tool Windows<br/>(Settings · Popup · Vocab · OCR)"]
  UI --> DB["vocab.db (winsqlite3.dll)"]
  ENG --> LZMS["ecdict.lzms + cedict.lzms<br/>(Windows Cabinet.dll)"]
```

- **Zero WebView2:** All windows use native Win32/Direct2D or Slint software rendering (`systemfonts` + Parley).
- **Zero extra runtime DLLs:** Uses Windows built-ins `Cabinet.dll` (LZMS), `winsqlite3.dll` (SQLite), `Windows.Media.Ocr`, and Credential Manager.
- **Portable size:** ~34.7 MiB unpacked (down from 156 MiB in v0.2.4 Python/Tauri), ~28 MiB resident working set / ~7–8 MiB private memory.

## Privacy

- API keys are stored only in **Windows Credential Manager** (`Translate:service:<provider>`), never in config files or logs.
- Network requests follow your **Windows system proxy** automatically — Translate never modifies your proxy settings.
- Candidate text is sent only to the provider you configure (or nothing in **Local only** mode). No accounts, telemetry, or tracking.
- Full details: [docs/privacy.md](docs/privacy.md).

## Requirements

- **OS:** Windows 10 or 11, x64
- **Input method:** WeChat Input Method and/or Microsoft Pinyin (optional if you only use Popup / Vocab / OCR)
- **Previous baseline:** The legacy Python/Tauri `v0.2.4` release and tag remain available for rollback.

## Build from source

Requires Windows 10/11 x64 and Rust (MSVC toolchain):

```powershell
cargo build --offline --release --manifest-path rust/Cargo.toml --bin Translate
```

To run the real-dictionary unit tests:

```powershell
$env:TRANSLATE_DICT_DIR = "path\to\data"
cargo test --manifest-path rust/Cargo.toml -p translate-shared
```

## License

[MIT](LICENSE) © 2026 Rickyevo

Offline dictionaries bundled in release packages:
- [ECDICT](https://github.com/skywind3000/ECDICT) — MIT License (`data/ecdict.LICENSE`)
- [CC-CEDICT](https://www.mdbg.net/chinese/dictionary?page=cedict) — CC BY-SA 4.0 (`data/cedict.LICENSE`)

<div align="center"><sub>Translate is an independent project and is not affiliated with Tencent, WeChat, or Microsoft.</sub></div>
