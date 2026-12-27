<h1 align="center">DuoScreen</h1>

<p align="center"><img alt="DuoScreen icon" src="assets/icon.svg" width="96"></p>

<p align="center"><strong>Use a second Windows PC as an extra screen for the first one, over your local network.</strong></p>

<p align="center"><b>English</b> | <a href="README.tr.md">Türkçe</a></p>

<p align="center">
  <img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue">
  <img alt="Platform: Windows 10 and 11" src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078D4">
  <img alt="Tauri 2" src="https://img.shields.io/badge/Tauri-2-24C8DB">
  <img alt="Backend: Rust" src="https://img.shields.io/badge/backend-Rust-DEA584">
  <img alt="Svelte 5" src="https://img.shields.io/badge/Svelte-5-FF3E00">
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/duoscreen-dark.webp">
    <img alt="DuoScreen sharing an extended screen with a laptop, sample data" src="docs/images/duoscreen-light.webp" width="720">
  </picture>
</p>

DuoScreen turns a laptop (or any second Windows PC) into an extended display of your main computer. The main PC (the **sender**) captures a screen, compresses it with the graphics card's hardware encoder and sends it encrypted over the local network; the second PC (the **receiver**) shows it full screen. One exe does both: you choose the role on the first start, pair the two PCs once with a 6-digit code shown on both screens, and from then on they connect by themselves.

The picture never goes through the web view or any server: it is a native Direct3D 11 pipeline (Desktop Duplication, Media Foundation hardware encoders and decoders, a flip-model swap chain). The settings window is a small Tauri 2 app with a Svelte 5 interface.

## Highlights

- **Extend or mirror.** With a virtual display driver installed (see [Requirements](#requirements)) the receiver becomes a real extra monitor that Windows can arrange next to the others ("Extend"); without one, a monitor is mirrored. DuoScreen turns the virtual screen on when a session starts, sizes it to the receiver, and turns it off again when the session ends. The tray menu switches between the two in one click ("Mirror the Main Screen" / "Extend the Screen").
- **Screen Size per receiver.** Each receiver can ask for a smaller extended screen than its own monitor (a 2880×1620 laptop at 1920×1080, say): text and windows look larger without touching Windows' scaling, and every receiver keeps its own choice.
- **Low latency.** Hardware H.264, or HEVC 4:4:4 ("Sharp Text") when both graphics cards can, Reed-Solomon error correction, retransmission of lost packets, paced sending, and bitrate and frame-rate adaptation from the receiver's reports every 250 ms.
- **Pairing and encryption.** Every install has its own Ed25519 identity. Each connection uses a fresh X25519 key exchange, a four-message signed handshake and AES-256-GCM with replay protection; the 6-digit pairing code comes from both sides' key digest, so a machine in the middle cannot produce the same code on both screens.
- **Connect with a code.** When the two PCs cannot see each other (campus Wi-Fi with client isolation, two different networks), a 9-digit code finds the other side and the PCs connect directly (UDP hole punching). Only sealed address lists pass through a public relay (ntfy.sh); the picture never does.
- **Control from the other PC (optional).** The receiver's mouse, keyboard, touch screen and pen can work on the shared screen.
- **Sound on the other PC**, **shared clipboard** (plain text) and **file transfer** (drag files onto the window; they land in `Downloads\DuoScreen` and are never opened).
- **Connection test** with a plain-language verdict and a recommended quality preset, an **F2 overlay** on the receiver (codec, fps, latency, bitrate, loss), **session history**, **Wake-on-LAN** for a sleeping receiver and a **diagnostics zip**.
- **Battery saver:** on battery the picture is held at 30 fps with a lower bitrate; **wired mode** is shown when both sides are on gigabit Ethernet.
- **Presentation mode** (DuoScreen's own notices wait while a session runs), a **setup wizard**, the **Ctrl+Alt+D** shortcut, a themed tray menu, light / dark / system theme, Neumorphic or Glass design in ten colours, English and Turkish.
- **Self-updating:** a check shortly after start-up and every 4 hours, SHA-256 verification, and an install that never interrupts a running session; a new version that keeps failing at start-up is rolled back.

## Requirements

- Two PCs with **Windows 10 (1903 or later) or Windows 11**, x64, on the same network (or reachable with a code).
- **WebView2** (part of Windows 10 and 11) and **Media Foundation**. The "N" editions of Windows need the Media Feature Pack.
- **Sender:** an NVIDIA, AMD or Intel graphics card with a hardware video encoder (the one of the graphics card that holds the picture is used). Without one, or with "Encode in Software" on, Windows' own H.264 encoder runs on the processor (up to 1080p and 60 fps). **Receiver:** a hardware decoder is used when there is one, otherwise software decoding.
- **For "Extend":** a virtual display driver, for example [VirtualDrivers/Virtual-Display-Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) (MIT license, a separate project). DuoScreen does not ship, install or modify any driver: its "Install Driver" button only opens that project's official releases page, and you install it yourself. Without a driver DuoScreen mirrors a monitor (an HDMI dummy plug also works as an extra screen).
- Wi-Fi works; 5 GHz or a cable on at least one side is recommended.

**Android:** an Android receiver (a phone or tablet as the extra screen) is in development. It is not part of this repository yet.

## Install

### Official build

Download from **https://macik.com.tr**. DuoScreen is a single portable exe and keeps its settings in `%APPDATA%\DuoScreen`; the C runtime is linked in, so no Visual C++ package is needed.

Each [GitHub release](https://github.com/Aseloth99/duoscreen/releases/latest) also carries an exe built from this repository's source at that version's tag. It takes its updates from the same channel as the official build.

**Unattended install:** the same exe saved as `DuoScreen-Katılımsız.exe` (any file name containing "Katılımsız" or "Katilimsiz" works) installs DuoScreen for the current user when opened, without questions or administrator rights: it goes to `%LOCALAPPDATA%\Programs\DuoScreen`, gets Start menu and desktop shortcuts and an entry in Settings > Apps, where it can be removed (or `DuoScreen.exe --kaldir`, with `--sessiz` for a silent removal). Under any other name the exe runs as a portable app.

### From source

See [Build](#build).

## Usage

1. Start DuoScreen on both PCs. The setup wizard asks for the role: **This Computer Shares Its Screen** (sender) or **This Computer Becomes an Extra Display** (receiver).
2. On the sender, pick the receiver from the list and check that both screens show the same 6-digit code. Pairing is needed only once.
3. Press **Start Sharing** (or **Ctrl+Alt+D**). On the receiver, **Esc** closes the full-screen picture (**Shift+Esc** while control from the other PC is on), **F2** shows the overlay, and **Ctrl+Alt+D** opens the picture again.

When Windows asks about the firewall, allow DuoScreen on **private networks**. If the network is marked "Public", DuoScreen says so and opens the network settings for you; it never changes firewall rules or the network category itself.

## Network

| Port (default) | What | Listening side |
|---|---|---|
| 39500/UDP | discovery (broadcast query and answer) | receiver |
| 39501/TCP | control channel (encrypted) | receiver |
| 39502/UDP | picture, cursor, measurements, feedback (encrypted) | receiver |

The base port can be changed in Settings > Network (it must be the same on both PCs). The sender starts the connection, so the firewall permission matters on the receiver.

What leaves your network:

- **Update check:** every 4 hours (and shortly after start-up) DuoScreen asks `https://macik.com.tr/api/updates/check` with the app name and the installed version. The check only asks; it downloads nothing. It can be switched off in Settings > Updates.
- **Connect with a code** (only when you use it): sealed address lists on ntfy.sh under a topic derived from the code (PBKDF2), and STUN requests to Cloudflare and Google to learn the public address.

## Build

Requirements: Rust (stable, MSVC toolchain), Node.js 20 or later.

```powershell
npm ci
npm run build                                                   # the UI into build\
cargo build --release -p duoscreen --features custom-protocol   # DuoScreen.exe with the UI embedded
cargo build --release -p duo-cli                                # duoscreen-cli.exe (diagnostics)
```

The outputs are `target\release\duoscreen.exe` and `target\release\duoscreen-cli.exe`. The `custom-protocol` feature embeds the built UI into the exe; without it the exe expects the vite dev server (`npm run dev`, 127.0.0.1:39508). `npm run dev` alone shows the UI in a browser with a mock backend.

`duoscreen-cli` is a diagnostics tool: `list` (monitors and GPUs), `caps` (encoders and decoders), `loopback` (sender and receiver in one process over 127.0.0.1, with injected loss), `display plan` (what "Extend" would do, read-only).

## Tests

```powershell
npm test                            # node --test: UI rules, strings, the backend contract, the mock
npm run check                       # svelte-check
cargo test --release --workspace    # Rust unit and end-to-end tests (loopback sessions, file transfer, code flow)
```

Three Rust tests are marked `#[ignore]`: a long codec churn run and a test that goes on the real internet (run them on purpose with `cargo test --release -- --ignored`), and a clipboard child process that its own test starts. The update tests never go to the real network: they start a small HTTP server on 127.0.0.1.

## Project layout

| Folder | What |
|---|---|
| `crates/duo-core` | platform-independent logic: protocol and packet format, FEC, framing and NACK, pacing, rate control, link quality, handshake and encryption, pairing, settings, codec negotiation |
| `crates/duo-media` | the Windows media layer: Desktop Duplication capture, cursor shapes, Media Foundation encoders and decoders, D3D11 video processing, the full-screen presenter, audio, input injection, virtual display detection |
| `crates/duo-engine` | the engine: sockets, discovery, encrypted control channel, pairing, sender and receiver sessions, code connect, file transfer, the app service behind the UI |
| `crates/duo-cli` | `duoscreen-cli.exe` diagnostics |
| `src-tauri` | the Tauri 2 app: window, tray, commands, start at login, self-update, unattended install |
| `src` | the settings UI (SvelteKit + TypeScript); the contract with Rust is `src/lib/api.ts` |
| `tests` | UI tests (node) |

## License

[MIT](LICENSE) © 2026 Mustafa Açık. The official site is https://macik.com.tr.
