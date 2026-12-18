# Pulse AI — Build of Record

**As of December 6, 2026, by owner decision, the Rust/Tauri build in this
workspace (`~/pulse-core`) is the Pulse AI product of record.**

- The canonical staged app is the promoted Rust/Tauri **Neon 038** build:
  `~/Desktop/Test Apps/PulseAI.app`
  (bundle ID `com.metaphasicgroup.pulseai`, Team 4D5U6DX329, notarized —
  submission 3fdad254-fe2c-451b-9796-c47b6c0ea8a4, Accepted).
  It implements the ten owner-approved Neon 038 change sets on top of
  the trim build. Report:
  `~/workspace/goals/pulse-mac-system-ai-monitor/hidden_files/neon-038-implementation-2026-12-06.md`
- Rollback: the previous canonical (trim) build is preserved at
  `~/Desktop/Test Apps/PulseAI-Rust-2026-12-06-trim.app`
  (notarization 7b2bc70d-4199-4e10-9d80-17ef3f410d63).
- The Swift source and Swift builds are **reference and rollback only**
  (staged Swift rollback: `~/Desktop/Test Apps/PulseAI-Swift-2026-12-05.app`;
  earlier Swift and Rust bundles in Test Apps are historical rollbacks).
- Cutover executed Dec 6, 2026. Report:
  `~/workspace/goals/pulse-mac-system-ai-monitor/hidden_files/pulse-cutover-2026-12-06.md`

## Update — Dec 6, 2026 (finish pass): CHIP icon build

- The canonical staged app is now the Neon 038 build with the full
  owner-picked CHIP icon set (all sizes 16-1024 incl. @2x, generated
  from files/pulse-chip-icon.png, 1600x1600 owner still) replacing the
  carried-over red Glass Wave AppIcon.icns. Same binaries (fresh
  release build of this tree), same entitlements; source icon updated
  at crates/pulse-app/icons/icon.png (1024 px chip).
- Notarization: Accepted — submission 597ef9b0-c6bd-4d38-ac43-752522e6dcfc,
  stapled; codesign --verify --strict and spctl (Notarized Developer ID)
  pass on the staged bundle; staged icon extracted and visually verified
  as the CHIP artwork.
- Rollback: the previous canonical (Neon 038, red icon) is preserved at
  ~/Desktop/Test Apps/PulseAI-Rust-2026-12-06-neon038.app
  (notarization 3fdad254-fe2c-451b-9796-c47b6c0ea8a4).
- Report: ~/workspace/goals/pulse-mac-system-ai-monitor/hidden_files/finish-pass-2026-12-06.md

## Update — Dec 15, 2026: Convergence build promoted

- The canonical staged app is now the Dec 9 convergence build (Gauge icon,
  resume-on-connect/show fix): `~/Desktop/Test Apps/PulseAI.app`
  (bundle ID `com.metaphasicgroup.pulseai`, version 1.1 (2), Team 4D5U6DX329).
- Notarization: Accepted — submission 16d0d26d-cfcb-4d70-93a4-701cac0512b5,
  stapled; stapler validate, codesign --verify --deep --strict and spctl
  (Notarized Developer ID) all pass on the promoted bundle.
- Rollback: the previous canonical (Neon 038 + CHIP) is preserved at
  `~/Desktop/Test Apps/PulseAI-Rust-2026-12-06-neon038-chip.app`
  (notarization 597ef9b0-c6bd-4d38-ac43-752522e6dcfc). A byte-exact
  pre-promotion snapshot also exists at
  `~/Desktop/Test Apps/PulseAI-Canonical-Backup-2026-12-15.app`.
- Report: ~/workspace/goals/pulse-mac-system-ai-monitor/hidden_files/pulse-finish-completion.md

## Update — Dec 17, 2026: v1.2 Flagship Upgrade (Security, Telemetry, UI/UX & AI Cockpit)

- The staged app at `~/Desktop/Test Apps/PulseAI.app` is now **v1.2 (build 3)**,
  signed with Developer ID Application (Team 4D5U6DX329), hardened runtime,
  matching entitlements (`codesign --verify --deep --strict` passing; notarization
  pending next `notarytool submit` before external distribution).
- Source backup preserved at `~/pulse-core/backups-20261217-pre-upgrade`.
- Previous shipping app rollback preserved at
  `~/Desktop/Test Apps/PulseAI-Backup-2026-12-17.app`.
- Key upgrades: strict WKWebView CSP, `0700`/`0600` runtime & Unix socket
  permissions + `getpeereid` same-UID enforcement, HTTP CRLF hardening,
  fixed `temp_max` history persistence bug + CF/CGLayer leaks + Dock race,
  native overlay titlebar Observatory UI, 1H–30D interactive SQLite History &
  Trends charts, interactive AI Cockpit (live Ollama tok/s benchmark + one-click
  model unload + unified AI memory budget), live Network I/O, Storage Volumes +
  S.M.A.R.T. Disk Health, SoC Die Thermal Matrix, upgraded Processes & Model
  Library, and Diagnostics JSON export.

## Update — Dec 17, 2026: Windows / Microsoft Store canonical registration

- Pulse AI (Windows) canonical source = this tree (`~/pulse-core`); canonical
  MSIX packaging kit = `~/pulse-core/packaging/windows/`
  (AppxManifest.xml, Assets/ — 13 Store PNGs incl. scale-200 variants,
  build-msix.ps1, MICROSOFT-STORE-GUIDE.md), with
  `crates/pulse-app/icons/icon.ico`,
  `crates/pulse-app/tauri.windows.conf.json`, and
  `.github/workflows/build-windows-store.yml`.
- Native Windows backends in-tree: pulse-telemetry/src/windows.rs,
  pulse-processes/src/windows.rs, pulse-licensing/src/windows.rs.
- Verified Dec 17, 2026 (KillShot): `cargo test --workspace` — 21 passed,
  0 failed, 0 warnings; `node --check crates/pulse-app/ui/main.js` OK;
  Windows cross-checks pass from a fresh target dir
  (`cargo check --target x86_64-pc-windows-msvc` for pulse-telemetry,
  pulse-telemetryd, pulse-ai, pulse-licensing, pulse-processes, plus
  pulse-app with PULSE_CROSS_CHECK=1, SQLITE3_LIB_DIR=/tmp,
  --no-default-features); macOS app `codesign --verify --deep --strict`
  passes (v1.2 (3), com.metaphasicgroup.pulseai, Team 4D5U6DX329,
  hardened runtime).

## Release actions still open (both platforms)

1. macOS v1.2: Apple notarization (`notarytool submit` + `stapler staple`)
   before public distribution — the v1.2 bundle is Developer ID signed
   but NOT yet notarized.
2. Windows: build the `.msix` via `packaging/windows/build-msix.ps1` (or
   the `build-windows-store.yml` workflow) after replacing the
   AppxManifest Identity Name / Publisher with the exact Microsoft
   Partner Center values; then WACK validation and Partner Center upload.

## Dec 18, 2026 — build-msix.ps1 fixed and proven (owner-directed)
- Both Dec 17 kit defects fixed in packaging/windows/build-msix.ps1 (patched sha256 a9259f729688b4b4f9741c119541655cf49a9f66ea54a9fb718d92355ec7907a; pre-fix backup: packaging/windows/build-msix.ps1.bak-20261218-prefix).
  1. Manifest rewrites are now case-sensitive [regex]::Replace patterns anchored to the <Identity> tag (Version, ProcessorArchitecture, Name, Publisher). The old unscoped -replace also matched version="1.0" in the XML declaration and the Version= inside MinVersion=/MaxVersionTested=.
  2. $ErrorActionPreference is relaxed to Continue around native calls (cargo test/build, MakeAppx, SignTool) with explicit $LASTEXITCODE checks, so PS 5.1 no longer dies on cargo stderr.
- Proof (ryzen9, Windows PowerShell 5.1, kit run as-is with the dev cert): cargo test --workspace 21/21, release build OK, staged manifest verified (declaration intact, Publisher=CN=metaPhasic Dev, MinVersion/MaxVersionTested untouched), MakeAppx pack succeeded, SignTool sign OK. MSIX: target/msix/PulseAI-1.2.0.0-x64.msix (5,478,530 B).
- Install proof: the Dec 17 package was removed first (same-version/different-contents reinstall is blocked, 0x80073CFB), then the kit-built MSIX installed in the owner's interactive session: metaPhasicGroup.PulseAI_1.2.0.0_x64__541wjx8eafxf2, Status Ok, app relaunched.
- Still open: notarize macOS v1.2; Store build with real Partner Center Identity/Publisher + WACK + upload.

## Dec 18, 2026 — New app icon: Friendly Wave (owner pick)
- Owner picked concept 1 of 4 (Friendly Wave): white rounded pulse line with a glowing live dot at the peak on a full-bleed teal-to-violet gradient. Replaces the neon gauge/P collage (which had PULSE AI text baked in).
- Full set built from the 1600px master and deployed to crates/pulse-app/icons/ (icon.png 1024, AppIcon.iconset 10 sizes, AppIcon.icns via iconutil, icon.ico 7 sizes) and packaging/windows/Assets/ (all 13 Store PNGs incl. wide/splash center-crops). Previous icon + assets backed up at ~/pulse-core/icon-backup-2026-12-18/.
- Note: staged app bundles still carry the old icon until the next build.

## Dec 18, 2026 — v1.2 build 4 (owner's macOS + Windows updates), canonical
- Owner's Dec 18 changes in the unified tree: crates/pulse-app/ui/index.html, ui/main.js, src/main.rs, src/shim.m, src/shim.rs (Windows dock_update stub aligned to the 5-arg signature), src/win_icon.rs. Verified: cargo test --workspace 22/22 on the Studio AND on ryzen9 (Windows) via the fixed kit.
- macOS: staged ~/Desktop/Test Apps/PulseAI.app is now 1.2 (build 4), Developer ID signed, codesign --verify --deep --strict OK, Team 4D5U6DX329, hardened runtime; bundle AppIcon.icns hash matches the new Friendly Wave iconset. Build 4 supersedes build 3 as canonical; build 3's app was replaced in place (the Dec 15 canonical backup and pre-upgrade tree backups remain).
- Windows: full crates tree synced to ryzen9 C:\Build\pulse-core (two sync pitfalls fixed en route: a time-window file list clipped shim.rs; macOS tar AppleDouble ._ files broke the Tauri build until cleaned, 71 files). Fixed kit run: tests 22/22, Package creation succeeded, MSIX 4,943,488 B signed with the dev cert; old package removed, new one installed (Status Ok) and the app verified running on ryzen9.
- GitHub: push script staged at ~/pulse-core/push-v12-to-github.sh (adopts repo history, replaces contents with this tree, .gitignore excludes target/, backups, *.app, evidence/, logs). Runs in the owner's Terminal because the gh token lives in his login keychain (SSH cannot read it).
