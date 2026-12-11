# FlowRust — Unofficial Rust Client for Wispr Flow

> **Disclaimer & Subscription Requirement:** This is an **unofficial, independent open-source project** created originally for personal use on low-spec hardware and shared under the [MIT License](LICENSE) so others can use or contribute to it. It is **not affiliated with, endorsed by, or sponsored by Wispr AI, Inc.** Using this client **requires your own valid Wispr Flow account and active Wispr Flow subscription**; nothing here bypasses authentication or provides free service access.

A lightweight, cross-platform native Rust client built to work with Wispr Flow—combining a floating VSync micro-pill overlay, real-time word-by-word streaming dictation, bot-free dual-channel meeting note-taking, and a headless Model Context Protocol (`mcp`) server in a single binary.

- **Project Website (Light & Dark Mode):** [habitual69.github.io/flowrust](https://habitual69.github.io/flowrust/) (source in [`docs/`](docs/index.html))
- **Downloads:** Automated Windows (`flowrust.exe` / `.zip`), Ubuntu (`.deb` / Linux `.tar.gz`), and macOS (`.tar.gz` Universal / Apple Silicon / Intel) builds are produced via [GitHub Actions](https://github.com/habitual69/flowrust/actions) and [GitHub Releases](https://github.com/habitual69/flowrust/releases).

---

## Why I Built This

I have used **Wispr Flow** extensively across systems, especially on Windows. While the cloud transcription response itself is fast, I noticed that on lower-spec machines the official desktop interface tends to lag and fight the rest of the operating system for memory and CPU cycles.

I rebuilt this application from scratch in **Rust** with one clear goal: **keep memory utilization low, keep UI frame pacing crisp, and let the system breathe**—without running an embedded Chromium/Electron runtime in the background.

| Design Choice | Why It Matters on Low-Spec Systems |
| --- | --- |
| **Native Rust + `egui` (`eframe` Glow)** | No Electron/Chromium multi-process tax; compact transparent overlay pinned via OS window regions. |
| **Zero Idle Polling Waste** | When idle, the overlay rests without spinning animation timers; animations lock to display VSync only while active. |
| **Streaming VAD Audio Pipeline (`cpal`)** | Resamples 16 kHz mono PCM on the fly in tiny 50 ms frames; meeting recordings stream VAD segments directly to Markdown & JSONL rather than buffering full-hour audio in RAM. |
| **Pre-Warmed gRPC (`tonic` HTTP/2)** | Direct `TranscribeStream` gRPC channel reuse + overlapped 350–800 ms preview chunks for near-instant live word display, with automatic HTTP fallback. |
| **Zero-RAM Headless MCP (`flowrust mcp`)** | Exposes meeting notes, bookmarks, transcripts, and calendar context to Claude / Gemini / IDEs only when invoked over stdio. |

---

## Key Features

### 1. Floating Micro-Pill Overlay & Live Streaming Preview
- **True transparent rounded pills** (Win32 `CombineRgn` region clipping + MSAA anti-aliased outlines + high-FPS exponential damping).
- **Smooth word-by-word teleprompter pill** above the waveform while speaking, featuring:
  - Overlapped non-blocking chunk streaming (~350 ms pause / ~800 ms max chunks with boundary-word deduplication).
  - Per-word arrival fade & shimmer tint, rolling teleprompter dim, live timer badge, and one-click `✕` cancel.
  - Animated post-dictation confirmation toast (`Pasted N words` / `Copied N words` / `Cancelled`) with click-to-recopy.
- **15-bar audio-reactive spectrum waveform** (`AudioMeter`) and idle auto-hide dash pill with drag-and-drop position persistence.
- **Native Login Auto-Start**: Registers desktop login startup automatically on first launch (`HKCU\...\Run` on Windows, XDG `~/.config/autostart/flowrust.desktop` or `/etc/xdg/autostart/flowrust.desktop` on Linux, `LaunchAgents` plist on macOS) with tray/CLI opt-out.

### 2. True Push-to-Talk & Global Hotkeys
- **Push-to-Talk Dictation (`Ctrl + Shift + Space`, configurable)**: Hold to listen, release to finalize formatting and auto-paste into your focused app without stealing focus.
- **Voice Rewrite Selection (`Ctrl + Shift + E`, configurable)**: Highlight text in any app, hold hotkey, speak an edit instruction (*"make this concise and polite"*), and release to replace the selection in place.
- **Active-App Context & Audio Feedback**: Detects foreground window category (Chat / Email / Code) and active calls (Zoom, Teams, Google Meet, Slack Huddles, Discord), with subtle optional start/stop/bookmark audio chimes.

### 3. Bot-Free Dual-Channel Meeting Notes
- Records both **microphone (`[You]`)** and **system loopback audio (`[Them]`)** locally via `cpal` / WASAPI loopback without joining calls as a meeting bot.
- Streams VAD-bounded utterances directly to clean Markdown (with optional **Obsidian YAML frontmatter**) and structured `.jsonl` segments, plus `★` moment bookmarks (`Ctrl + Shift + B`), live transcript drawer, speaker renaming, `.srt`/`.vtt` subtitle export, and `.ics` calendar feed auto-naming.
- Optional on-demand LLM summarization & Q&A (`wispr meeting summarize latest`, `wispr meeting ask "..."`) using your own OpenAI-compatible, Anthropic, or Gemini key.

### 4. Personal Dictionary, Snippets & MCP Server
- Custom vocabulary boosts (`StaticVocabulary`) and local auto-expansions/snippets (`flowrust dict add`, `flowrust dict replace`, `flowrust dict snippet`).
- Capped local dictation history (`history.jsonl`) accessible from the tray menu or `flowrust history`.
- Built-in **stdio MCP server** (`flowrust mcp`) for AI coding assistants and desktop agents.

---

## Project Structure

```text
flowrust/
├── .github/workflows/
│   ├── ci.yml                              # Windows + Ubuntu + macOS CI test & build checks
│   ├── build-ubuntu-deb.yml                # Automated Ubuntu .deb artifact builder
│   └── release.yml                         # Windows, Linux .deb/.tar.gz & macOS multi-arch releases
├── assets/
│   ├── icon_64.rgba                        # Embedded 64x64 overlay window icon
│   ├── wispr.ico                           # Multi-resolution Windows PE executable icon
│   └── wispr-flow.svg                      # Scalable Linux desktop/tray vector icon
├── docs/
│   ├── index.html                          # Project website & interactive pill preview
│   ├── styles.css                          # Responsive studio-graphite stylesheet
│   ├── app.js                              # Live pill simulation, workflow tabs & OS detection
│   └── wispr-flow.svg                      # Website favicon & header emblem
├── packaging/ubuntu/
│   ├── build-deb.sh                        # Builds dist/flowrust_<version>_<arch>.deb
│   ├── flowrust.desktop                    # Desktop application launcher entry
│   └── flowrust-autostart.desktop          # /etc/xdg/autostart login entry
├── src/
│   ├── main.rs                             # CLI entry point, single-instance guard & subcommands
│   ├── overlay.rs                          # egui/eframe floating pill, live word bubble & toasts
│   ├── dictation.rs                        # Streaming gRPC TranscribeStream + live preview pipeline
│   ├── audio.rs                            # cpal capture/loopback, resampler, VAD, meter & chimes
│   ├── auth.rs                             # Persistent session loading, refresh & browser device login
│   ├── config.rs                           # AppConfig, hotkey parser, personal dictionary & snippets
│   ├── history.rs                          # Capped JSONL dictation history store
│   ├── meetings.rs                         # Streaming Markdown/JSONL meeting recorder, search & export
│   ├── calendar.rs                         # Local/HTTPS .ics calendar feed parser & event matcher
│   ├── summarizer.rs                       # On-demand LLM meeting summary, Q&A & voice rewrite
│   ├── mcp.rs                              # Headless stdio JSON-RPC MCP server
│   ├── proto.rs                            # Handcrafted prost definitions for flow_api.v1
│   └── platform/
│       ├── mod.rs                          # Cross-platform IPC, hotkey & window abstraction
│       ├── windows.rs                      # Win32 overlay, CombineRgn, GetAsyncKeyState PTT, tray, pipe
│       └── unix.rs                         # macOS/Linux XDG autostart, Unix socket IPC, clipboard/paste
├── build.rs                                # Embeds Windows icon & version metadata
├── Cargo.toml
└── Cargo.lock
```

---

## Quick Start

### Windows (Build & Run)

Prerequisites: [Rust toolchain](https://rustup.rs/) + Visual Studio C++ Build Tools (`x64`).

```powershell
cargo test --release
cargo build --release
.\target\release\flowrust.exe
```

On first launch:
1. Click **Sign in with Browser** on the compact overlay prompt (completes browser device-code auth and saves tokens under `%APPDATA%\WisprFlowCLI\session.json`).
2. Hold **`Ctrl + Shift + Space`** anywhere, speak naturally, and release—the transcript streams live above the pill and pastes cleanly into your active app.
3. Right-click the floating pill or system tray icon to toggle auto-paste, live streaming preview, chimes, **Launch at Startup**, language, recent history, or **Start Meeting Notes**.

### Ubuntu / Debian Linux (`.deb` Package)

Install build dependencies on Ubuntu 22.04 / 24.04 (`jammy` / `noble`):

```bash
sudo apt update
sudo apt install -y \
  build-essential pkg-config dpkg-dev \
  libasound2-dev libgl1-mesa-dev libegl1-mesa-dev \
  libx11-dev libxkbcommon-dev libwayland-dev \
  libxcursor-dev libxrandr-dev libxinerama-dev libxi-dev libxtst-dev
```

Build and install the `.deb` package:

```bash
chmod +x packaging/ubuntu/build-deb.sh
./packaging/ubuntu/build-deb.sh
sudo apt install -y ./dist/flowrust_0.2.1_amd64.deb
```

- Pass `WISPR_UNIX_HOTKEY=1 ./packaging/ubuntu/build-deb.sh` to enable X11 global keyboard hook support (`unix-global-hotkey` feature).
- On **Wayland** compositors (GNOME, KDE, Sway, Hyprland), bind desktop keyboard shortcuts directly to `flowrust ctl`:
  - `flowrust ctl toggle` (or `push-start` / `push-stop`)
  - `flowrust ctl meeting-toggle`
  - `flowrust ctl bookmark`
- Installing the `.deb` places `/etc/xdg/autostart/flowrust.desktop` so FlowRust launches automatically after desktop login (`flowrust autostart off` disables it cleanly per-user without `sudo`).

---

## CLI Reference

Every workflow runs from the same single binary:

```bash
flowrust                               # Launch floating overlay (default)
flowrust login [--no-browser]          # Sign in via browser device-code flow
flowrust refresh | token               # Refresh or inspect current session status
flowrust autostart [on|off|status]     # Manage desktop login auto-start
flowrust dictate [--raw] [--http]      # Record & transcribe in terminal
flowrust --file audio.wav              # Transcribe an existing 16 kHz mono PCM WAV file

# Meeting Notetaker
flowrust meeting start [--title "Sync"] [--overlay] [--no-loopback]
flowrust meeting stop | status
flowrust meeting list [--limit 20] [--query "roadmap"]
flowrust meeting show <id|latest> [--tail 50]
flowrust meeting search "action items"
flowrust meeting note <id|latest> "Follow up on API quota"
flowrust meeting bookmark <id|latest> [--note "Decision"]
flowrust meeting rename-speaker <id|latest> "Them" "Alex"
flowrust meeting export <id|latest> --format srt|vtt|md
flowrust meeting summarize <id|latest>
flowrust meeting ask <id|latest> "What were the action items?"

# Dictionary, History, Calendar & Config
flowrust dict add "Kubernetes" [--star]
flowrust dict replace "kube ctl" "kubectl"
flowrust dict snippet "booking link" "https://cal.com/example"
flowrust dict list
flowrust config --meetings-dir ~/Notes/Meetings --add-ics <url_or_path>
flowrust config --dictation-hotkey "Ctrl+Shift+Space" --autostart true
flowrust calendar [--hours 24]
flowrust history [--limit 20] [--search "query"]
flowrust audio                         # List mic & loopback devices
flowrust ctl <toggle|push-start|push-stop|meeting-toggle|bookmark|status>
flowrust mcp                           # Start stdio MCP server
```

---

## MCP Integration (Claude Desktop / Claude Code / Gemini CLI)

Register `flowrust mcp` in your agent's MCP configuration:

```json
{
  "mcpServers": {
    "flowrust": {
      "command": "/usr/bin/flowrust",
      "args": ["mcp"]
    }
  }
}
```

On Windows, point `"command"` to your compiled `flowrust.exe` path (for example `"C:\\tools\\flowrust\\flowrust.exe"`). Exposed MCP tools include `list_meetings`, `get_meeting`, `search_meetings`, `get_active_meeting`, `add_meeting_note`, `bookmark_meeting`, `rename_speaker`, `list_history`, `get_calendar_events`, and `get_config`.

---

## Security, Privacy & Legal Notice

- **Non-Affiliation & Trademarks**: This repository is an independent, unofficial open-source client created originally for personal use. It is **not affiliated with, endorsed by, or sponsored by Wispr AI, Inc.** `"Wispr Flow"` and associated trademarks belong to their respective owners and are referenced strictly to identify compatibility.
- **Requires Your Own Wispr Flow Subscription**: Users must sign in with their own valid Wispr Flow account and active subscription. Optional meeting summarization, Q&A, and voice rewrite features also use your own BYOK API key (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, or `GEMINI_API_KEY` from environment variables or local `config.json`).
- **Recording Consent & Terms Compliance**: You are solely responsible for complying with Wispr AI's Terms of Service and applicable one-party / two-party audio recording consent laws when using microphone or system loopback capture.
- **Hardware-Bound `session.json` Encryption**: Credentials saved in `session.json` are automatically encrypted with `ChaCha20-Poly1305` + `HKDF-SHA256` derived from persistent machine hardware IDs—and additionally sealed with Windows **DPAPI** (`CryptProtectData`) on Windows or restricted `0600` file permissions on Linux/macOS—so copying `session.json` to another machine cannot decrypt tokens.
- **Never commit runtime files or credentials**: `.gitignore` excludes `session.json`, `*session*.json`, `config.json`, `state.json`, `dictionary.json`, `history.jsonl`, `meetings/`, `recordings/`, `*.wav`, `.env*`, and compiled binaries (`*.exe`, `*.deb`, `dist/`, `target/`). Credentials stay local (`%APPDATA%\WisprFlowCLI\` on Windows, `~/.config/wispr-cli/` on Linux, `~/Library/Application Support/WisprFlowCLI/` on macOS).
- **License**: Released under the [MIT License](LICENSE) and provided strictly **"AS IS"**, without warranty of any kind.
