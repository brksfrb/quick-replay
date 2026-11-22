# Headless GPU encode A/B

Download the `quickreplay-windows` CI artifact from each branch and extract into
separate directories:

- `test/selftest-encode-v016`: v0.1.6 (`cf0844c`) plus the harness and CI upload.
- `fix/recording-sharpness`: the sharpness changes plus the same harness.

Use the same PNG, GPU, dimensions, frame rate, and quality for both. No visible
window or Desktop Duplication is involved. The PNG is decoded by Windows WIC,
uploaded as BGRA, converted by the production D3D11 Converter, submitted every
frame to the production H.264 Encoder, and saved by the existing MP4 writer.
The static converted texture is submitted repeatedly; capture dirty-frame
throttling does not run. Busy submits are retried. Missing output frames fail
the test instead of reporting success.

Example in PowerShell (absolute paths recommended):

```powershell
$env:QUICKREPLAY_DATA_DIR = "$PWD\selftest-data"
$arguments = '--selftest-encode "C:\AB\reference.png" "C:\AB\baseline.mp4" --seconds 5 --fps 144 --width 1920 --height 1080 --quality high'
$p = Start-Process .\baseline\QuickReplay.exe -ArgumentList $arguments -Wait -PassThru -RedirectStandardOutput baseline.json -RedirectStandardError baseline.err
$p.ExitCode
Get-Content baseline.json

$arguments = '--selftest-encode "C:\AB\reference.png" "C:\AB\sharpness.mp4" --seconds 5 --fps 144 --width 1920 --height 1080 --quality high'
$p = Start-Process .\sharpness\QuickReplay.exe -ArgumentList $arguments -Wait -PassThru -RedirectStandardOutput sharpness.json -RedirectStandardError sharpness.err
$p.ExitCode
Get-Content sharpness.json
```

The release executable uses the Windows GUI subsystem, so use `Start-Process
-Wait` and explicit stdout/stderr redirection to reliably wait and collect JSON.
Success exits 0 and prints one JSON line with the actual encoder name, frame
count, bitrate, preset, and dimensions. Failure exits 1 with stderr details.
The normal encoder's software fallback remains available: compare the reported
encoder names before attributing a difference to GPU encoding.

Defaults: 5 seconds, 144 fps, 1920x1080, high quality. Supported qualities:
low, medium, high. Seconds must be 1–60, fps 10–240, and dimensions even,
2–16384 (actual GPU/encoder limits may be smaller). Output files and their
`.mp4.part` staging files must not already exist. The clip is buffered in memory.
Dimensions specify the output; the production converter preserves source aspect
ratio and letterboxes when needed. Use a native-resolution PNG first, then a
larger PNG to compare downscaling. Compare extracted frames at 100% zoom using
the same player/decoder, especially text, thin lines, and high-contrast edges.

The baseline keeps OPTIMAL_SPEED conversion, low latency, peak VBR, no new MF
color tags, and fast_preset for quality != High. The sharpness branch uses its
own production quality rules (fast_preset only for Low). Bitrate comes from each
branch's `config::Video::bitrate_kbps` helper.

The CLI returns before logging, installation, IPC, supervisor, GUI, autostart,
or service initialization. It does not read/write app configuration or data;
QUICKREPLAY_DATA_DIR, portable and isolated setups are untouched. Only the
explicit output path and its writer staging file are written. No install,
tag, merge, or release is needed.

## GPU capture restart soak

On an unlocked Windows desktop, quit the tray QuickReplay and run the test
build in an interactive PowerShell window. Keep visible motion on the configured
monitor, such as a looping video in a window. Use your normal video settings.
For the RTX 3080 Ti repro, confirm the test log reports the NVIDIA hardware
encoder with HEVC, 1920×1080 at 144 fps. The test disables audio in memory.

```powershell
$p = Start-Process .\QuickReplay.exe -ArgumentList '--selftest-restarts 50' -NoNewWindow -Wait -PassThru
$p.ExitCode
Get-Content "$env:LOCALAPPDATA\QuickReplay\selftest-restarts.log" -Tail 20
```

Omit `50` to use the default or supply another positive restart count. For a
portable copy, read `data\selftest-restarts.log` beside the executable. If
`QUICKREPLAY_DATA_DIR` is set, the test reads its settings and writes its log there.

Each iteration refreshes WGC while capture is running, then goes through the
service's wake restart, including creation of a new converter and encoder
park/reuse. It waits for fresh video and usable encoder output. The log shows
a warmed-up baseline, samples every ten full restarts, and final usage after
the eight-second graveyard delay. PASS exits 0 and requires growth strictly
below 30 MiB, hardware encoder reuse, and successful encoder cleanup.
FAIL exits 1 and records the cause. The soak invokes the service's capture
restart code directly. Use a real Win+L lock/unlock to also check notification
timing and capture recovery on the affected PC.
