<div align="center">
  <img src="ui/logo.png" alt="LarpManager Logo" width="88" height="88" />
  <h1>LarpManager</h1>
  <p><strong>A modern, ultra-lightweight Windows Task Manager built in Rust &amp; Tauri v2 with an Apple Liquid Glass UI.</strong></p>

  <p>
    <a href="https://github.com/y4eq/LarpManager/releases/latest">
      <img src="https://img.shields.io/github/v/release/y4eq/LarpManager?style=for-the-badge&color=F74C00&label=Release" alt="Release" />
    </a>
    <img src="https://img.shields.io/badge/Rust-2024%20Edition-000000?style=for-the-badge&logo=rust&logoColor=F74C00" alt="Rust" />
    <img src="https://img.shields.io/badge/Tauri-v2-24C8DB?style=for-the-badge&logo=tauri&logoColor=white" alt="Tauri v2" />
    <img src="https://img.shields.io/badge/Windows-10%20%2F%2011-0078D6?style=for-the-badge&logo=windows&logoColor=white" alt="Windows" />
    <a href="LICENSE">
      <img src="https://img.shields.io/badge/License-MIT-25cf55?style=for-the-badge" alt="MIT License" />
    </a>
  </p>

  <p>
    <a href="#-installation">Download</a> •
    <a href="#-features">Features</a> •
    <a href="#-preview">Preview</a> •
    <a href="#-build-from-source">Build from Source</a>
  </p>
</div>

---

## ✨ Why LarpManager?

Windows' built-in Task Manager works, but it hasn't evolved much in responsiveness or visual craft. **LarpManager** pairs a **native Rust Win32 telemetry engine** (`NtQuerySystemInformation`, `DXGI`, `PDH`) with a **Liquid Glass** interface featuring real-time optical glass controls, floating mini-monitors, and instant System Tray wake.

### ⚡ Highlights

- **Single-Syscall Process Enumeration:** Uses `NtQuerySystemInformation` to snapshot all running processes in ~2 ms with minimal CPU overhead.
- **Standalone Single-File `.exe`:** Ships as a single executable (`WebView2Loader.dll` is embedded and auto-loaded at startup — zero extra DLLs required).
- **Floating Liquid Glass Mini-Monitors:** Click any KPI card (**CPU**, **Memory**, **Disk**, **Network**) to pop out an always-on-top translucent live monitor widget.
- **Instant System Tray Mode:** Optional resident tray mode sleeps at **0% CPU** when hidden and wakes in **~30 ms** on tray click, `.exe` relaunch, or `Ctrl + Shift + Esc`.
- **Built-in Startup Speed Benchmark:** Real-time side-by-side comparison logging LarpManager's launch time against `Taskmgr.exe`.
- **Native Win32 Power Tools:**
  - End Task & End Process Tree
  - Process Priority & CPU Core Affinity modal
  - Crisp 32×32 PNG `.exe` icon extraction (`SHGetFileInfoW`)
  - Services (`Start` / `Stop` / `Restart`), Startup (`StartupApproved` registry), Users, Details, and Run New Task (with optional UAC elevation)

---

## 📸 Preview

<div align="center">
  <img src="docs/preview-processes.png" alt="LarpManager Processes & Floating CPU Widget" width="880" />
  <br />
  <sub><b>Processes view</b> with real-time sparklines, native executable icons, and a floating CPU mini-monitor widget.</sub>
  <br /><br />
  <img src="docs/preview-settings.png" alt="LarpManager Settings & Startup Benchmark" width="880" />
  <br />
  <sub><b>Settings view</b> with optical Liquid Glass switches, System Tray toggle, and real-time startup benchmark.</sub>
</div>

---

## 📦 Installation

1. Go to the [**Latest Release**](https://github.com/y4eq/LarpManager/releases/latest).
2. Download **`LarpManager.exe`**.
3. Run it directly — no installer or extra DLLs needed.

> **Requirement:** Windows 10 or Windows 11 (WebView2 Runtime is pre-installed on modern Windows).

---

## 🛠️ Build from Source

```powershell
git clone https://github.com/y4eq/LarpManager.git
cd LarpManager
cargo build --release
```

The compiled standalone binary will be available at:
`target/release/LarpManager.exe`

---

## 🤝 Contributing

Contributions, issues, and feature requests are welcome!
If you like **LarpManager**, consider giving the repository a **⭐ Star** to help others discover it.

## 📄 License

Distributed under the **MIT License**. See [`LICENSE`](LICENSE) for more information.
