# LocalCast — Zero-Internet Local Network Screen Mirroring (Linux → Android TV)

**LocalCast** is an open-source, LocalSend-inspired screen mirroring tool for mirroring your **Linux (CachyOS / Arch — Wayland/PipeWire)** desktop and system audio to an **Android TV** over your local Wi-Fi or Ethernet network — **without internet, accounts, or cloud servers**.

## Features

- **100% Local & Offline**: Works over Wi-Fi or Ethernet LAN with zero internet dependency.
- **LocalSend-Style Auto-Discovery**: Open LocalCast TV on your Android TV and it automatically appears in the Linux app for one-click mirroring (with manual IP fallback).
- **Modern Wayland + PipeWire Support**: Uses `xdg-desktop-portal` (`ashpd`) for native monitor/window selection on KDE Plasma, GNOME, Hyprland, and other Wayland compositors.
- **Hardware-Accelerated Video**:
  - **Linux Sender**: Automatically selects the best available GStreamer H.264 encoder: **NVIDIA NVENC (`nvh264enc`) → Intel/AMD VA-API (`vah264enc`) → CPU (`x264enc`)**.
  - **Android TV Receiver**: Decodes H.264 directly on hardware `MediaCodec` (`KEY_LOW_LATENCY`) straight to a fullscreen `SurfaceView`.
- **Video + System Audio**: Streams 48 kHz stereo PCM audio (`AudioTrack` low-latency mode) alongside video with zero audio codec latency.
- **Built-In Network APK Installer (ADB)**: Automatically scans your local network for Android TVs with ADB debugging enabled (with manual IP fallback) and installs + launches LocalCast TV directly from the Linux GUI — no USB stick required.
- **GPU-Accelerated Desktop UI (`GPUI`) & Multi-Language**: Built with Zed's `gpui` framework with instant language switching (**EN / TR / DE**).

---

## Repository Layout

- `linux-sender/` — Rust + `gpui` + `ashpd` (Wayland Portal) + `GStreamer` desktop sender app (includes a built-in `--test-receiver` simulator, LAN ADB TV scanner, and multi-language UI).
- `android-tv/` — Native Kotlin + `MediaCodec` + `AudioTrack` Android TV receiver app.
- `packaging/arch/` — Arch Linux / CachyOS `PKGBUILD` and `.desktop` launcher.
- `PROTOCOL.md` — Wire protocol specification (UDP `53318` discovery + TCP `53320` framed H.264/PCM stream).

---

## 1. Linux (CachyOS / Arch) Installation & Build

### Option A: Install from AUR (Recommended)
LocalCast is available on the AUR as [`localcast-bin`](https://aur.archlinux.org/packages/localcast-bin) (pre-built binary with all required GStreamer/PipeWire dependencies):

```bash
yay -S localcast-bin
# or
paru -S localcast-bin
```

*(Optional: install `android-tools` if you want one-click ADB APK installation to your Android TV: `sudo pacman -S android-tools`.)*

### Option B: Build from Source

#### Dependencies
Most packages are already installed on CachyOS. To install any missing dependencies (including `android-tools` if you want one-click ADB APK installation):
```bash
sudo pacman -S rust gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugins-ugly gst-plugin-pipewire xdg-desktop-portal android-tools
```

#### Build & Run
```bash
cd linux-sender
cargo build --release
./target/release/localcast
```

#### Optional: Install Locally via `PKGBUILD`
```bash
cd packaging/arch
makepkg -si
```

---

## 2. Testing Locally Without an Android TV

The Linux binary includes a built-in receiver simulator (`--test-receiver`) that mimics the Android TV app on your PC:

1. Start the local test receiver in Terminal 1:
   ```bash
   ./linux-sender/target/release/localcast --test-receiver
   ```
2. Launch the Linux sender GUI in Terminal 2:
   ```bash
   ./linux-sender/target/release/localcast
   ```
3. **LocalCast Test TV (PC)** will appear automatically. Click **Cast** and choose a monitor or window in your Wayland portal dialog.

---

## 3. Installing the Android TV Receiver Over the Local Network (No USB Needed)

You can sideload the LocalCast TV APK directly from your Linux PC over Wi-Fi/Ethernet using Android TV's built-in ADB debugging.

### Step A: Build the APK
Open `android-tv/` in **Android Studio** and run **Build → Build Bundle(s) / APK(s) → Build APK(s)**, or build from the command line (requires JDK 17 + Android SDK):
```bash
cd android-tv
gradle assembleDebug
```
The generated APK will be at:
`android-tv/app/build/outputs/apk/debug/app-debug.apk`

### Step B: Enable Developer Options & Debugging on Android TV
1. On your Android TV, go to **Settings → Device Preferences → About** (or **System → About**).
2. Scroll down to **Android TV OS build** and press **OK/Select 7 times** until you see *"You are now a developer!"*.
3. Go back to **Settings → Device Preferences → Developer options** (or **System → Developer options**).
4. Turn on **USB debugging** (and **Network debugging** / **Wireless debugging** if shown on your TV model).
5. Note your TV's local IP address under **Settings → Network & Internet → (your Wi-Fi/Ethernet connection)** (e.g. `192.168.1.50`).

### Step C: Install Over the Network (Option 1 — Directly Inside LocalCast GUI)
1. Make sure `android-tools` (`adb`) is installed on your Linux PC (`sudo pacman -S android-tools`).
2. Open **LocalCast** on Linux and expand **"Install TV App over Network (ADB)"**.
3. Enter your TV's IP address and the path to the APK, then click **Install to TV (ADB)**.
4. On your TV screen, accept the **"Allow USB debugging?"** prompt when it pops up.
5. LocalCast will install the APK and automatically launch **LocalCast TV** on your television — it will appear in the device list within seconds!

### Step C: Install Over the Network (Option 2 — Command Line)
```bash
adb connect <TV_IP>:5555
# Accept the authorization prompt on your TV screen
adb install -r android-tv/app/build/outputs/apk/debug/app-debug.apk
adb shell am start -n com.localcast.tv/.MainActivity
```

*(Alternatively, you can also transfer the APK to your TV using **LocalSend** or a USB drive and install it with any Android TV file manager.)*

---

## 4. Daily Usage

1. Open **LocalCast TV** on your Android TV (it displays its name and IP and broadcasts its presence on the LAN).
2. Open **LocalCast** on your Linux PC — your TV appears automatically.
3. Choose resolution, FPS, bitrate, encoder, and system audio toggle, then click **Cast**.
4. To stop mirroring, click **Stop** on Linux or press the **BACK** button on your Android TV remote.
