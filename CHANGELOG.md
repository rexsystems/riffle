# Changelog

## 0.2.0

- Alt+Tab, the Windows key, Alt+F4 and other shortcuts now reach the gaming PC while you play, on Windows, X11 and Wayland. Ctrl+Alt+Shift+Z gives them back to the computer in front of you, and a switch in the settings turns this off
- Controllers rumble
- The D-pad of Xbox controllers works when you play from Linux
- `riffle play ADDRESS` finds a gaming PC again after it was reinstalled and paired anew

Works with 0.1.0 on the other computer. Rumble needs 0.2.0 on both.

## 0.1.0

First release.

- Stream the screen of a Windows or Linux PC to another Windows or Linux computer, with sound, mouse, keyboard and up to four controllers
- Hardware encoding with NVIDIA NVENC, AMD AMF, Intel Quick Sync and VA-API; H.264, HEVC and AV1
- Pairing with a six-digit code, everything encrypted
- Finds computers on the network by itself, wakes them with Wake-on-LAN and puts them to sleep
- Starts in the background when you sign in
- Repairs lost packets, adapts to the network and reconnects by itself

The graphics card encoders haven't been tried on real hardware by us yet. Please tell us how it goes.
