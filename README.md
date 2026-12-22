<img src="assets/riffle.png" width="96" alt="">

# Riffle

Play the games of your gaming PC on any other computer in the house. Riffle sends the screen and sound over your local network and brings mouse, keyboard and controllers back, fast enough to play. Like Moonlight and Sunshine, but one small program for both sides, written in Rust.

[![CI](https://github.com/rexsystems/riffle/actions/workflows/ci.yml/badge.svg)](https://github.com/rexsystems/riffle/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/rexsystems/riffle)](https://github.com/rexsystems/riffle/releases/latest)
![License](https://img.shields.io/badge/license-AGPL--3.0-blue)

![Extreme Tux Racer, streamed with Riffle](docs/screenshots/game.jpg)

| Your computers | The gaming PC |
| --- | --- |
| ![Computers on the network, ready, asleep and new](docs/screenshots/play.png) | ![Pairing code and paired computers](docs/screenshots/this-computer.png) |

A riffle is the stretch of a stream where the water runs shallow and fast.

> [!NOTE]
> Riffle is new. Streaming, pairing, input and sound are tested on every change, on Linux and Windows, but on machines without a graphics card. The NVIDIA, AMD and Intel encoders still need miles on real hardware: if one misbehaves, [open an issue](https://github.com/rexsystems/riffle/issues) with the output of `RUST_LOG=debug riffle host`.

## Get started

Download Riffle from the [releases page](https://github.com/rexsystems/riffle/releases/latest) and install it on both computers.

| System | File |
| --- | --- |
| Windows 10 and 11 | `Riffle-…-setup.exe`, or the portable `.zip` |
| Fedora 40 or newer | `riffle-….rpm` |
| Ubuntu 24.04, Debian 13 or newer | `riffle_….deb` |
| Other Linux with glibc 2.39 | `riffle-….tar.gz` |

1. On the gaming PC, open Riffle, go to **This computer** and turn on **Let my other computers play here**. That also makes it start with the computer.
2. On the other computer, open Riffle. The gaming PC is already there. Press **Pair** and type the code it shows.
3. Press **Play**.

## What it does

- **Hardware encoding** with NVIDIA NVENC, AMD AMF, Intel Quick Sync and VA-API, in H.264, HEVC or AV1. On Windows the picture stays on the graphics card from capture to encoder. Without a usable card, x264 takes over.
- **Hardware decoding** with Direct3D 11, VA-API and NVDEC.
- **Survives bad Wi-Fi.** Every frame carries spare packets, more of them when packets get lost. With 2% of all packets lost, our test still shows 239 of 240 frames.
- **Starts with the PC**, in the background, without a window or admin rights.
- **Wakes the PC.** Pressing Play on a sleeping computer sends Wake-on-LAN, waits until it is up and connects. You can put it back to sleep from the couch, too.
- **Controllers** with rumble, up to four, as Xbox 360 controllers on the gaming PC.
- **Alt+Tab and the Windows key** work on the gaming PC while you play.
- **Wayland and X11.** On Wayland your desktop asks once which screen to share, and Riffle remembers the answer.
- **Reconnects by itself** when the network or the gaming PC goes away for a moment.
- **Private.** Everything is encrypted, only paired computers get in, there is no account and no server.

## While playing

Press each together with <kbd>Ctrl</kbd> <kbd>Alt</kbd> <kbd>Shift</kbd>. They are the same as in Moonlight.

| Key | |
| --- | --- |
| <kbd>Q</kbd> | Stop playing |
| <kbd>Z</kbd> | Free the mouse and keyboard, or lock them again |
| <kbd>X</kbd> | Whole screen or window |
| <kbd>S</kbd> | Show or hide frame rate, delay and data rate |
| <kbd>M</kbd> | Game or desktop mouse |

## Good to know

- **Controllers on Windows** need the [ViGEmBus](https://github.com/nefarius/ViGEmBus/releases/latest) driver on the gaming PC.
- **Input on Linux** goes through `/dev/uinput`. The `.deb` and `.rpm` packages allow it; otherwise press **Allow input** on the **This computer** page or run `riffle setup-input`.
- **Starting with the PC** means when you sign in. To wake a PC and play without walking over, let it sign in automatically, or put it to sleep instead of shutting it down.
- **Wake-on-LAN** has to be on in the gaming PC's BIOS and usually needs a network cable.
- **Windows shows no input in programs run as administrator** unless Riffle runs as administrator as well, and the lock screen and UAC prompts can't be streamed.
- **Ctrl+Alt+Del** always stays with the computer in front of you. Other shortcuts do so after <kbd>Ctrl</kbd> <kbd>Alt</kbd> <kbd>Shift</kbd> <kbd>Z</kbd>, or if you turn off **Send Alt+Tab and the Windows key** in the settings. A few Wayland desktops keep some for themselves.
- **Firewall:** the host uses port 48710, TCP and UDP. The Windows installer opens it for private networks. On Fedora: `sudo firewall-cmd --add-port=48710/tcp --add-port=48710/udp --permanent && sudo firewall-cmd --reload`.
- **Outside your home** Riffle works through a VPN such as Tailscale or WireGuard: use **Add by address**.

## Command line

Everything also works without the window, for example on a headless box.

```
riffle host                 Let paired computers play on this one
riffle status               Pairing code and state of the running host
riffle autostart on         Start the host when you sign in
riffle list                 Computers on this network
riffle pair ADDRESS CODE    Pair with one of them
riffle play NAME            Open the app and connect right away
```

To offer more than the desktop and Steam Big Picture, add your own entries to `host.json`, in `%APPDATA%\riffle` or `~/.config/riffle`:

```json
{
  "apps": [{ "name": "RetroArch", "command": "retroarch --fullscreen" }]
}
```

They show up in the `•••` menu of the gaming PC.

## Build it

You need Rust 1.92 and FFmpeg 6.1 or newer.

```bash
# Ubuntu 24.04
sudo apt install $(cat scripts/apt-build.txt)
cargo run --release -p riffle
```

On Windows, `scripts/build-ffmpeg-windows.ps1` builds FFmpeg with vcpkg. Then:

```powershell
$env:VCPKGRS_TRIPLET = "x64-windows-static-md-release"
cargo run --release -p riffle --features static
```

[How it works](docs/how-it-works.md) explains the design, the network protocol and where the delay goes.

## License

[AGPL-3.0](LICENSE). The bundled font, Alegreya Sans, is under the [SIL Open Font License](crates/riffle/fonts/OFL.txt). Releases include FFmpeg, x264, Opus and dav1d.
