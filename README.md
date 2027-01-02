# LocalCast — Zero-Internet Local Network Screen Mirroring (Linux → Android TV / Tablet / Phone)

**LocalCast** is an open-source, LocalSend-inspired screen mirroring tool for streaming your **Linux (CachyOS / Arch — Wayland/PipeWire)** desktop and system audio to an **Android TV, Android tablet, or phone** over your local Wi-Fi or Ethernet network — **without internet, accounts, or cloud servers**.

## Screenshots

| Cast & Video Settings | Audio Settings |
| :---: | :---: |
| ![Cast & Video Settings](docs/screenshots/linux-cast-video.png) | ![Audio Settings](docs/screenshots/linux-cast-audio.png) |

| Input & System | TV App Installer (ADB) |
| :---: | :---: |
| ![Input & System](docs/screenshots/linux-cast-system.png) | ![TV App Installer (ADB)](docs/screenshots/linux-adb-installer.png) |

## Features

- **100% Local & Offline**: Works over Wi-Fi or Ethernet LAN with zero internet dependency.
- **LocalSend-Style Auto-Discovery + Version Detection**: Open LocalCast on your Android TV / tablet / phone and it appears automatically in the Linux app for one-click mirroring, custom device naming, and one-click ADB updates when the TV app version differs from the sender version (pushes your selected local APK).
- **Modern Wayland + PipeWire + Virtual Display Support**: Uses `xdg-desktop-portal` (`ashpd`) with 1-click **Remember Screen** (`restore_token`) and optional **Virtual Display** (`SourceType::Virtual` on KDE Plasma / GNOME and `hyprctl` headless output on Hyprland).
- **Hardware-Accelerated Video (AV1 / H.265 10-bit / HDR10 / H.264)**:
  - **Linux Sender**: GPU zero-copy preprocessing (`GLMemory` / `VAMemory`) with automatic hardware encoder selection: **NVIDIA NVENC (`nvav1enc` / `nvh265enc` / `nvh264enc`) → AMD/Intel VA-API (`vaav1enc` / `vah265enc` / `vah264enc`) → CPU (`x264enc`)**, plus **Native** monitor resolution, 10-bit color, **HDR10 (BT.2020 PQ)** passthrough, and **Adaptive Bitrate (ABR)**.
  - **Android Receiver**: Decodes AV1/HEVC/H.264 directly on hardware `MediaCodec` (`KEY_LOW_LATENCY`) straight to a fullscreen `SurfaceView` with adaptive jitter buffering, **Fit / Fill / Stretch** scaling, and an in-stream quick menu (`MENU` key on TV remote or tap on touch screens).
- **Low-Latency Transport (UDP+FEC & TCP) + Optional LAN Encryption**:
  - Choose between **UDP + burst-resistant interleaved XOR FEC** (recovers up to 4+ consecutive Wi-Fi drops with zero RTT delay) or **TCP**.
  - Optional **PIN Pairing** (zero-plaintext-PIN challenge-response with **X25519** key exchange) and **ChaCha20-Poly1305 AEAD** authenticated encryption for shared Wi-Fi networks.
- **Smart System Audio (Opus / PCM) + A/V Sync**:
  - Streams 48 kHz stereo **Opus** (10 ms low-latency frames) or uncompressed **PCM** with automatic A/V lip-sync and live `±150 ms` delay fine-tuning on the TV.
  - Supports **Auto-Mute PC Speakers** while casting, **Per-App Audio Isolation** (with live `pactl subscribe` tracking for newly launched streams), and automatic crash recovery for orphaned virtual sinks.
- **4-Player Couch Co-Op Gamepads (+ Rumble) & Remote Mouse/Keyboard**:
  - Forwards up to **4 simultaneous Bluetooth gamepads** from Android TV to Linux `/dev/uinput` virtual Xbox 360 controllers — including **Force Feedback rumble** back to the controllers.
  - Forwards connected USB/Bluetooth **mouse & keyboard** input to Linux `/dev/uinput`.
- **LAN Speed & Jitter Benchmark + Quick Presets**:
  - Built-in 2-second **LAN Test** measures real RTT, jitter, and throughput to recommend ideal bitrate and transport.
  - One-click presets: **Game 1080p60**, **Cinema 4K 10-bit**, and **Low Wi-Fi**.
- **System Tray, Single Instance, Autostart & CLI Automation**:
  - GPU-accelerated `gpui-kit` desktop UI (**EN / TR / DE**), background system tray with live controls, optional **Start Minimized on Login**, single-instance IPC, and CLI flags (`--minimized`, `--cast <IP_OR_NAME>`, `--stop`, `--quit`).
- **Built-In Network APK Installer (ADB)**: Scans your LAN for Android TVs on ADB port 5555 and installs + launches LocalCast TV directly from the Linux GUI.

---

## Repository Layout

- `linux-sender/` — Rust + `gpui-kit` + `ashpd` (Wayland Portal) + `GStreamer` desktop sender app (includes `--test-receiver` simulator, LAN benchmark, virtual display, `/dev/uinput` multi-gamepad/rumble/mouse/keyboard, ChaCha20-Poly1305 AEAD, and ADB installer).
- `android-tv/` — Native Kotlin + `MediaCodec` + `AudioTrack` receiver app for Android TV, tablets, and phones.
- `packaging/arch/` — Arch Linux / CachyOS `PKGBUILD` and `.desktop` launcher.
- `PROTOCOL.md` — Wire protocol specification (UDP `53318` discovery, TCP `53320` framed stream, UDP `53321` interleaved FEC, AEAD encryption, feedback/gamepad/input/rumble/benchmark frames).

---

## 1. Linux (CachyOS / Arch) Installation & Build

### Option A: Install from AUR (Recommended)
```bash
yay -S localcast-bin
# or
paru -S localcast-bin
```

*(Optional: install `android-tools` for one-click ADB APK installation, and add your user to the `input` group for `/dev/uinput` gamepad/remote input: `sudo usermod -aG input $USER`.)*

### Option B: Build from Source

```bash
sudo pacman -S base-devel pkgconf rust gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugins-ugly gst-plugin-pipewire gst-plugin-va xdg-desktop-portal libpulse libxcb libxkbcommon libxkbcommon-x11 wayland vulkan-icd-loader fontconfig freetype2 android-tools
cd linux-sender
cargo build --release
./target/release/localcast
```

### CLI Options
```bash
localcast --minimized              # Start hidden in the system tray
localcast --cast "Living Room TV"  # Auto-cast by TV name or IP (works via running instance too)
localcast --stop                   # Stop active cast on running instance
localcast --quit                   # Quit a running LocalCast instance cleanly
localcast --discover [--json] [--timeout <SEC>] # Scan the LAN for receivers
localcast --adb-scan [--json]      # Scan the LAN for Android TVs on ADB TCP port 5555
localcast --encoders [--json]      # List detected GStreamer hardware/software encoders
localcast --doctor [--json]        # Check runtime environment readiness (Wayland, GStreamer, uinput, audio, ADB)
localcast --network-test <IP> [--pin <PIN>] [--json] # Run LAN speed/latency test and print recommended settings
localcast --test-receiver          # Run local PC receiver simulator (add --no-play for counters only)
localcast -v, --version            # Print version
localcast -h, --help               # Print help message
```

### Firewall Ports (LAN Only)
- **UDP `53318`** — Device discovery (broadcast/multicast/probe)
- **TCP `53320`** — Handshake, control/input, audio, and TCP video
- **UDP `53321`** — Optional hybrid UDP+FEC video stream

---

## 2. Installing the Android Receiver Over the Local Network (ADB)

1. Build the APK (`cd android-tv && ./gradlew assembleRelease` or `./gradlew assembleDebug` — requires **Android 7.0+ / minSdk 24**, **JDK 17**, and **Android SDK 36**; Gradle wrapper 8.11.1 is included) or download it from [GitHub Releases](https://github.com/oguzkaganeren/linux-local-cast/releases/latest) (a direct version-matched download link is also shown inside the app's **TV App (ADB)** tab).
   - For release builds, create `android-tv/keystore.properties` (gitignored) with `storeFile`, `storePassword`, `keyAlias`, and `keyPassword`.
2. On Android TV, enable **Developer Options → USB / Network Debugging**.
3. Open **LocalCast** on Linux, click **Scan ADB TVs** (or enter your TV IP), select the APK, and click **Install & Launch on TV**.
4. *(On Android tablets/phones, simply install the APK directly and use touch gestures: tap for quick controls, double-tap to cycle scaling.)*

---

## License

Licensed under the [MIT License](LICENSE).
