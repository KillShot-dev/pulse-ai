# Pulse AI for Windows 11 — Microsoft Store Submission Guide

## 1. Architecture Parity (Mac + Windows from One Codebase)

Pulse AI for Windows shares the exact same Rust core, Observatory Dark/Light UI, SQLite tiered history engine, Ed25519 licensing engine, and local AI engine client as the macOS flagship, backed by native Win32/NT/NVML APIs:

| Capability | Windows 11 Native Implementation |
|---|---|
| **CPU Utilisation** | `GetSystemTimes` (kernel/user/idle FILETIME deltas) |
| **Memory Breakdown** | `GlobalMemoryStatusEx` + `K32GetPerformanceInfo` (Active, Kernel Wired, System Cache, Pagefile/Swap) |
| **GPU & Thermals** | Dynamic `nvml.dll` (`nvmlDeviceGetUtilizationRates`, `nvmlDeviceGetPowerUsage`, `nvmlDeviceGetTemperature`); honest `null` on non-NVIDIA GPUs |
| **Network I/O** | `GetIfTable2` (`iphlpapi.dll`) operational Ethernet & Wi-Fi byte-rate deltas |
| **Storage & Disk Health** | `GetLogicalDriveStringsW` / `GetDiskFreeSpaceExW` / `GetVolumeInformationW` + hourly Windows Storage `Get-PhysicalDisk` health checks |
| **Processes & Trust Verdicts** | `CreateToolhelp32Snapshot`, `GetProcessTimes`, `K32GetProcessMemoryInfo`, `LookupAccountSidW`, native **Authenticode** `WinVerifyTrust` + `CryptQueryObject` certificate chain |
| **Startup Items** | Read-only `HKCU`/`HKLM\...\Run` Registry keys + Startup folder |
| **Local AI Cockpit & Models** | Loopback `127.0.0.1` Ollama (live tok/s benchmark + one-click unload), LM Studio, llama.cpp, MLX; scans `~/.ollama`, LM Studio (`%LOCALAPPDATA%` & `~/.lmstudio`), Hugging Face |
| **LAN Fleet Discovery** | Read-only UDP multicast (`239.255.77.88:53540`), zero peer connections |
| **Licensing** | Automatic **Microsoft Store entitlement** when packaged as MSIX (`GetCurrentPackageFullName`), plus Ed25519 serials in **Windows Credential Manager** for direct builds |

---

## 2. Building the Microsoft Store `.msix` Package

On Windows 11 (with Rust MSVC toolchain + Windows 10/11 SDK + WebView2 Runtime, preinstalled on Windows 11):

```powershell
.\packaging\windows\build-msix.ps1 `
  -IdentityName "YOUR-PARTNER-CENTER-IDENTITY-NAME" `
  -Publisher "CN=YOUR-PARTNER-CENTER-PUBLISHER-ID"
```

Output: `target\msix\PulseAI-1.2.0.0-x64.msix` (or run `.github/workflows/build-windows-store.yml` on GitHub Actions `windows-latest` to build the `.msix` automatically!).

---

## 3. Microsoft Partner Center Certification Checklist

1. **Package Identity**: Reserve the app name **Pulse AI** in Partner Center -> Product Management -> Product Identity, then pass the exact `Package/Identity/Name` and `Package/Identity/Publisher` to `build-msix.ps1`.
2. **Restricted Capability Justification (`runFullTrust`)**:
   Paste into Partner Center's **Notes for certification**:
   > Pulse AI is a desktop system and local AI monitor for Windows 11. It requires `runFullTrust` to read native Win32 system telemetry (`GetSystemTimes`, `GlobalMemoryStatusEx`, `GetIfTable2`, optional NVIDIA `nvml.dll`), enumerate running processes and verify their Authenticode signatures (`CreateToolhelp32Snapshot`, `WinVerifyTrust`), inspect read-only startup Registry keys, and query user-owned local AI servers running on loopback `127.0.0.1` (Ollama, LM Studio, llama.cpp). Pulse AI collects zero analytics, zero telemetry, and makes no outbound internet requests.
3. **Run Windows App Certification Kit (WACK)** locally before upload:
   - Sign a local test `.msix` with a self-signed cert (`build-msix.ps1 -SignCertPfx ...`), install it, and run **Windows App Cert Kit** -> **Validate Store App** -> confirm **PASSED**.
4. **Upload the unsigned `.msix`** to Partner Center — Microsoft Store signs the package automatically during publishing.
