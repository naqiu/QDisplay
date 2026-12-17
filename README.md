# QDisplay

Turn an Android tablet into a low-latency second screen for Windows — a true
**extended display** (not a mirror), with touch/mouse forwarding over USB or
Wi-Fi.

```
PC: Rust host + FFmpeg/QSV zero-copy            Android: Java + MediaCodec
  ddagrab (DXGI Desktop Duplication, D3D11)       async MediaCodec -> SurfaceView
  hwmap -> QSV scale/VPP -> h264_qsv              touch / mouse over control socket
  Virtual Display Driver monitor (MIT)             auto-reconnect with backoff
```

## Ready-to-use package

`QDisplay-Release\` is the portable distribution (~42 MB):

| File | Purpose |
| --- | --- |
| `QDisplay.exe` | Single executable: tray icon, settings window, one-click driver installer button and streaming server |
| `bin\` | `adb.exe` + `AdbWinApi.dll`/`AdbWinUsbApi.dll` (USB mode) and `ffmpeg.exe` (capture/encode) |
| `Android\QDisplay.apk` | Tablet/phone app |
| `Driver\` | Virtual Display Driver (MIT) signed driver files, `nefconw.exe`, `install-driver.ps1`, `vdd_settings.xml`, license |

### First run

1. On the PC double-click **`QDisplay.exe`**. If the driver is missing, the window shows an **"Install virtual display driver (one click)"** button: click it, approve the UAC prompt once, and the setup finishes (driver, modes, firewall, server) automatically. **"Start with Windows"** is opt-in and unchecked by default.
2. On the tablet enable USB debugging, connect USB, and install
   `Android\QDisplay.apk`. Open it; in USB mode it connects automatically.
   On Wi-Fi (tablet and PC on the same network) the app broadcasts a UDP
   discovery request on port 52382 and connects to the PC that answers — no
   IP typing. "Connect over Wi-Fi" repeats discovery; if the network blocks
   broadcasts, enter `PC-IP:52380` manually. The installer adds the needed
   Windows Firewall rules (TCP 52380-52389, UDP 52382) and refuses nothing on
   the local subnet.
3. That's it. The virtual monitor is persistent and is resized to the tablet's
   orientation (portrait `1200x1920` or landscape `1920x1200`). On Windows
   logon the tray starts with the server automatically and the tablet app
   reconnects on its own.

Settings in the tray window: screen mode (virtual / mirror), FPS, quality
(scale), bitrate, port, USB mode, Start with Windows (off by default), PIN.
Close hides to the tray.

On the tablet, open the QDisplay settings panel while streaming with **Back /
edge-swipe**; there is no floating menu button covering the remote desktop.
Back while the panel is open (or tapping outside the card) closes it back to
the display. Multi-finger gestures such as pinch-to-zoom pass straight through
to the PC.

## Virtual display driver (open source)

QDisplay uses
[VirtualDrivers/Virtual-Display-Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)
(MIT license).

- The bundled `MttVDD.dll` / `MttVDD.cat` are the unmodified signed 26.12.3
  release (SignPath Foundation). `Driver\LICENSE.txt` is the project license.
- `install-driver.ps1` imports the publisher certificate, installs the package
  with `nefconw`, creates `Root\MttVDD`, binds it to the device, writes
  `C:\VirtualDisplayDriver\vdd_settings.xml` (one monitor, portrait and
  landscape modes for common tablets, D3D11 swap chain) and adds the Windows
  Firewall rules. **Start with Windows** stays off by default and is opt-in from
  the QDisplay window.
- The monitor is **persistent**: it is not destroyed when the host exits, needs
  no keep-alive ping, and reconnect does not reshuffle the desktop, so the
  display stays stable across reconnects.

## Performance notes

- Capture and scaling stay on the Intel GPU:
  `ddagrab -> hwmap=derive_device=qsv -> scale_qsv -> h264_qsv` with
  `async_depth=1`, no B-frames, no look-ahead, small VBV buffer. There is no
  `hwdownload` and no CPU scaling.
- `dup_frames=0` sends a frame only when the desktop changes.
- Host, FFmpeg, `adb.exe` and the stream/reader threads run at high CPU
  priority (`PC\src\priority.rs`), and QoS power throttling is disabled for the
  host so Windows does not park capture when the machine is busy.
- Measured on the test PC (Intel HD 520, USB/adb reverse, SM-X205 tablet):
  - 60 fps, 900x1440 stream: **~24-32 ms** decode/transport latency, ~59 fps.
  - Under 8 CPU-burning processes: fps stays near 59, latency rises to
    roughly 80 ms; 60 fps / 8 Mb/s. Lower settings (30 fps / 6 Mb/s) reduce it
    further. (Absolute "zero latency" is not physically possible; this is the
    end-to-end pipeline delay reported by the tablet.)
- Host log: `%APPDATA%\QDisplay\host.log`
- Installer log: `%LOCALAPPDATA%\QDisplay\install-driver.log`

## Third-party components

- **Virtual Display Driver** (MIT): linked as a Git submodule under
  `third_party\Virtual-Display-Driver` and mirrored as the signed release
  binaries in `PC\assets\driver\` / `QDisplay-Release\Driver\`.
  Clone with submodules if you want the driver source too:
  ```powershell
  git clone --recurse-submodules https://github.com/naqiu/QDisplay.git
  ```
- **FFmpeg** (GPL build from gyan.dev) — capture/encode pipeline.
- **Android platform-tools / adb** (Apache-2.0) — USB reverse tunnel.
- **nefcon** by nefarius (MIT) — driver installation helper.

## Building from source

Requirements: Rust (GNU toolchain `stable-x86_64-pc-windows-gnu`, pinned in
`PC\rust-toolchain.toml`), Node is not needed. Only the small GNU binutils in
`PC\tools\mingw64` (~24 MB: `as.exe`, `dlltool.exe`, `ar.exe`, `windres.exe`,
`lib\libgcc.a`, `lib\libgcc_eh.a`) and `PC\tools\ffmpeg\bin\ffmpeg.exe` are
kept in the tree; the rest of MinGW was removed to save space.

```powershell
PC\build.ps1            # builds QDisplay.exe (single exe: tray/UI + server, icon embedded)
Android\build-apk.ps1   # builds Android\QDisplay-debug.apk (needs Android SDK + JDK)
```

`PC\build.ps1` puts rustc's bundled linker driver/ld/dlltool first on PATH,
provides `as.exe` beside rustc's dlltool, and adds `tools\mingw64\lib` for
libgcc's unwinding symbols. `PC\build.rs` embeds `assets\qdisplay.ico` by
generating the PE `.rsrc` COFF object directly in Rust — no `windres`
preprocessor, C compiler or Windows SDK is required for the icon.

Rebuild the release folder by copying `PC\QDisplay.exe` into the `QDisplay-Release\` root, `PC\tools\ffmpeg\bin\ffmpeg.exe` and `adb.exe` + `AdbWinApi.dll` / `AdbWinUsbApi.dll` into `QDisplay-Release\bin`, `Android\QDisplay-debug.apk` to `QDisplay-Release\Android\QDisplay.apk`, and `PC\scripts\install-driver.ps1` plus `PC\assets\driver\*` into `QDisplay-Release\Driver`.

## Source map

| Path | Role |
| --- | --- |
| `PC\src\cli.rs` | Headless server mode (`QDisplay.exe --host ...`): encoder probing, CLI flags, USB tunnel, Wi-Fi address banner |
| `PC\src\server.rs` | TCP server, per-client virtual display setup, H.264 packet framing with 8-byte PC timestamps, control socket, UDP 52382 discovery responder |
| `PC\src\ffmpeg.rs` | Encoder probing/selection, QSV GPU pipeline, ddagrab capture, H.264 AU parser |
| `PC\src\vdd.rs` | Virtual Display Driver pipe (`\\.\pipe\MTTVirtualDisplayPipe`), persistent monitor creation, desktop extend, mode setup |
| `PC\src\display.rs` | DXGI output enumeration, driver detection, mode picking, `ChangeDisplaySettingsExW` |
| `PC\src\priority.rs` | Process/thread priority boosts, EcoQoS opt-out, adb.exe boost |
| `PC\src\main.rs` | Single QDisplay.exe entry: tray UI, config, one-click driver install, server watchdog, Windows startup sync, window rescue |
| `PC\scripts\install-driver.ps1` | Elevated driver installer (cert, nefcon, settings XML, startup) |
| `PC\build.rs` | Pure-Rust icon/resource embedding |
| `Android\...\MainActivity.java` | Panel, orientation (Auto/Portrait/Landscape), stats toggle, ☰ auto-hide, reconnect backoff, Wi-Fi auto-discovery |
| `Android\...\Discovery.java` | UDP broadcast search for the PC on the local network |
| `Android\...\StreamClient.java` | Protocol v1, control channel, clock skew mapping |
| `Android\...\VideoDecoder.java` | Async MediaCodec with 3-frame queue limit, latency stats |
| `third_party\Virtual-Display-Driver\` | Git submodule pointing to the upstream MIT driver repository (optional source reference) |
