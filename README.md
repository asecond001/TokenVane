# TokenVane

[简体中文](#简体中文) · [English](#english)

---

## 简体中文

TokenVane 是一款面向开发者的桌面端与原生 iOS/iPadOS AI Token 用量监测软件，在一个简洁、高信息密度的工作台内统一追踪多款 AI 编程工具的 Token 消耗、折算费用、模型效率与订阅配额窗口。

### 核心特性

- **高密度桌面工作台（Windows / macOS）**
  - 提供概览、趋势分析、统计（含 365 天热力图与账单小票分享）、模型对比（API 标价 / API 实付 / 订阅摊销三口径单价与生成速率拆解）以及用量与订阅配额视图。
  - 常驻系统托盘（macOS 为菜单栏），并提供可自定义展示模块与透明度的置顶桌面实时悬浮窗，随时掌握今日花费、活跃会话与订阅窗口余量。
  - 支持跟随系统深浅色主题、自定义背景图片、半透明窗口（Windows 11 22H2 及以上与 macOS）、`USD` / `CNY` 实时换算、多设备汇总与单机筛选，以及应用内版本更新提示。

- **主流 AI 编程工具开箱即用**
  - 内置支持 **Claude Code**、**Codex**、**Antigravity**、**Kimi Code**、**Workbuddy**、**DeepSeek Harness (`dsh`)**、**QCode** 与 **MiniMax Code**。
  - 支持在应用内配置自定义本地日志接入规则（兼容 OpenAI / Anthropic 格式或 JSON 指针），并提供单行样本实时验证。

- **安全合规与隐私优先**
  - **只读本地日志**：通过共享读锁增量读取各工具落盘日志，全程保持只读访问。近期对话的名称取自各应用中显示的标题（包括 Cindy 与 Antigravity 的本机数据库，只读取会话 ID 与标题）。
  - **本地 OTLP 遥测**：可选监听本机 `127.0.0.1` 回环端口，接收按官方规范导出的 OpenTelemetry 数据。
  - **官方公开接口与 CLI**：官方 API Key 由系统凭据库安全保管，用于轮询公开余额与配额接口；同时支持通过官方公开 CLI 只读探测配额窗口。
  - **脱敏同步与端到端加密**：云端同步仅包含脱敏后的聚合指标与订阅余量，可开启 `AES-256-GCM` 端到端加密（E2EE），使云端仅保存密文。

- **多端协同与原生 iOS 客户端**
  - 应用内支持一键部署自托管 Cloudflare Worker 云端同步服务，多台电脑与 iOS / iPadOS 设备扫码即可完成配对。
  - 原生 iOS / iPadOS 客户端提供主屏与锁屏小组件、灵动岛实时配额倒计时以及配额重置本地提醒。

### 获取与使用

1. 前往 [GitHub Releases](https://github.com/asecond001/TokenVane/releases) 下载安装包，安装并启动后，TokenVane 会自动识别本机已安装的受支持 AI 编程工具并开始统计。
   - **Windows**：`.msi` 或 `.exe`。
   - **macOS 13.3 及以上（Apple 芯片与 Intel 通用）**：打开 `.dmg`，将 TokenVane 拖入「应用程序」。应用已经过 Apple 公证。从 0.5.19 或更早版本更新后，系统会最后一次询问钥匙串中 TokenVane 凭据的访问权限，请选择「始终允许」。
2. 如需在多台电脑与手机间同步用量，可在桌面端打开 **偏好设置 -> 云端同步**，按引导一键部署个人 Cloudflare Worker。其他设备只需连接一次：iOS 端扫码，或在任意 Windows、macOS、iOS 设备上复制「配对链接」后点击 **粘贴配对链接**。链接内含访问令牌与加密口令，请勿公开分享。

---

## English

TokenVane is a desktop and native iOS/iPadOS AI token usage monitor for developers, bringing token consumption, cost estimates, model efficiency, and subscription quota windows across AI coding tools into a clean, high-density workspace.

### Key Features

- **High-Density Desktop Workspace (Windows / macOS)**
  - Includes Overview, Trends, Statistics (with a 365-day heatmap and shareable usage receipts), Model Comparison (API list price / effective API cost / amortized subscription unit cost and generation speed breakdown), and Quota & Usage views.
  - Lives in the system tray (menu bar on macOS) alongside an always-on-top translucent floating monitor with customizable modules and opacity for instant visibility into daily spend, active sessions, and quota windows.
  - Supports system light/dark theme sync, a custom background image, real-time `USD` / `CNY` conversion, multi-device aggregation and per-device filtering, plus in-app update notifications.

- **Built-in Support for Popular AI Coding Tools**
  - Out-of-the-box support for **Claude Code**, **Codex**, **Antigravity**, **Kimi Code**, **Workbuddy**, **DeepSeek Harness (`dsh`)**, **QCode**, and **MiniMax Code**.
  - Supports configuring custom local log rules directly in the UI (compatible with OpenAI / Anthropic schemas or JSON Pointers) with live single-line sample validation.

- **Compliant Collection & Privacy First**
  - **Read-Only Local Logs**: Incrementally tails local tool logs via shared read locks with strictly read-only access.
  - **Local OTLP Telemetry**: Optionally listens on `127.0.0.1` loopback to receive standard OpenTelemetry exports.
  - **Official Public APIs & CLI**: Stores official API keys securely in the OS credential manager to poll public balance and quota endpoints, and probes quota windows via official public CLIs in read-only mode.
  - **Anonymized Sync & End-to-End Encryption**: Transmits anonymized aggregate metrics and subscription snapshots exclusively, with optional `AES-256-GCM` E2EE so the sync service stores ciphertext only.

- **Multi-Device Sync & Native iOS App**
  - Features guided one-click setup for a self-hosted Cloudflare Worker sync service inside the desktop app, pairing multiple desktops and iOS / iPadOS devices via QR code.
  - The native iOS / iPadOS app delivers Home and Lock Screen widgets, Dynamic Island Live Activities for quota countdowns, and local quota-reset notifications.

### Download & Get Started

1. Download the installer from [GitHub Releases](https://github.com/asecond001/TokenVane/releases). Launch TokenVane to automatically detect supported local AI coding tools and start tracking.
   - **Windows**: `.msi` or `.exe`.
   - **macOS 13.3 or later (universal: Apple Silicon and Intel)**: open the `.dmg` and drag TokenVane into Applications. The app is notarized by Apple. After updating from 0.5.19 or earlier, macOS asks one last time for access to TokenVane's Keychain items; choose **Always Allow**.
2. To sync usage across your desktops and phone, open **Preferences -> Cloud Sync** in the desktop app to set up your own Cloudflare Worker, then connect every other device once: scan the QR code on iOS, or copy the pairing link and choose **粘贴配对链接 (Paste Pairing Link)** on Windows, macOS, or iOS. The link contains your access token and passphrase, so keep it private.
