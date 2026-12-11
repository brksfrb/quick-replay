# QuickReplay fullscreen-capture fix (v0.1.8)

## Root cause

- Capture is **monitor** capture with Windows.Graphics.Capture (WGC):
  `src/capture/screen.rs` → `ScreenCapture::new` → `IGraphicsCaptureItemInterop::CreateForMonitor`.
  No HWND is captured, so the **stale-HWND hypothesis was wrong** as the direct cause. LWJGL2 does
  destroy and recreate its window on `Display.setFullscreen`, but that only matters here because it
  changes which window is in front of the monitor.
- The real problem is a known WGC limitation: while a WGC session covers a monitor on which an
  **OpenGL app runs in old-style exclusive fullscreen** (Minecraft 1.8.9 after F11), the game's own
  mouse cursor disappears **and** the captured picture freezes. WGC's cursor overlay keeps moving, and
  cursor movement keeps producing "new" frames. That matches both symptoms: (a) cursor gone in-game,
  (b) frozen video with a moving cursor in the recording.
- Nothing in `src/capture/video.rs` `run()` noticed. The WGC item is not closed, frames keep arriving
  (cursor-only), and the existing OpenGL-fullscreen refresh (`service::Service::check_opengl`) only
  ran after a toast finished or during a recording, never in plain replay-buffer mode. Even then it
  only refreshed WGC, which hits the same limitation again.
- QuickReplay itself doesn't hide, clip, or hook the cursor. The overlay's `WM_SETCURSOR` only
  affects its own toast window. The cursor loss comes from the active WGC session.
  `SetIsCursorCaptureEnabled` only controls whether the cursor is drawn into captured frames, so
  turning it off would not have fixed this.

## What changed

- `src/capture_policy.rs` (new, platform independent, unit tested): `CaptureWatch` decides the
  backend and when to refresh the session:
  - Once a second, look at the foreground window of the captured monitor: hwnd, whether it covers
    the monitor, and whether it is OpenGL. The OpenGL result is cached per hwnd.
  - Once a change has been stable for 1 s: use **DXGI Desktop Duplication** for fullscreen OpenGL
    apps, otherwise WGC.
  - Refresh the session when a fullscreen window is replaced (LWJGL2 recreating it). Do a second
    refresh 4 s later, for display-mode switches that finish late.
  - Stall check: no pictures for 3 s while a fullscreen app is in front and the user gave input in
    the last 3 s triggers a session refresh. Backoff goes 10 s → 5 min.
- `src/capture/duplication.rs` (new): `DesktopDuplication` captures the monitor through
  `IDXGIOutputDuplication` on the shared D3D11 device. It copies each new present into its own
  texture, ignores cursor-only updates, and detects `DXGI_ERROR_ACCESS_LOST`. It does not touch the
  hardware cursor.
- `src/capture/video.rs`:
  - New `Source` enum (WGC or Duplication) and `reopen()`, which swaps the session while keeping
    the encoder, the converter and **the replay buffer**. Every switch or refresh requests a
    keyframe.
  - A new picture size is scaled by the converter. Before, a refresh with a different size
    returned STALE, which restarted the pipeline and stopped an active recording.
  - A lost duplication is reopened for up to 5 s, then capture falls back to WGC and tries
    duplication again after 60 s.
  - A WGC item closed by Windows is reopened once before the capture is reported as disconnected.
  - Logging: one info/warn line per switch, refresh, loss or recovery, with the reason and the
    front window. Nothing is logged per frame.
- `src/win/monitors.rs`: `foreground_on(monitor) -> (hwnd, fullscreen)` and
  `window_uses_opengl(hwnd) -> Option<bool>`. Existing callers behave as before.
- Known trade-off: while Desktop Duplication is active (OpenGL exclusive fullscreen only), the
  recording has **no cursor drawn in**. Minecraft hides the cursor during gameplay anyway; menus
  are recorded without a pointer. Everything else (desktop, windowed games, D3D fullscreen) stays on
  WGC with the cursor as before. Protected processes whose modules can't be read are treated as
  not OpenGL, so they stay on WGC.

## Branch / commits / tag

- Branch: `fullscreen-capture-fix` (pushed to origin)
- Fix commit: `8aed60e` fix: keep capturing OpenGL games across F11 fullscreen toggles
- Release commit: `32c95c9` chore: release 0.1.8 (main fast-forwarded 2767b6a → 8aed60e → 32c95c9)
- Tag: `v0.1.8` (annotated, on 32c95c9)
- Follow-up on main after the tag: `672b43c` ci: satisfy clippy 1.100 needless_range_loop in
  `src/gui/settings.rs`. This was pre-existing code that the new Rust 1.100 clippy started
  flagging. The CI run for 32c95c9 failed only on that. It is not part of the released binary,
  and behavior is unchanged.
- Note: commits 8aed60e and 32c95c9 lack the Co-Authored-By trailer. They were left as is, since
  adding it would need a history rewrite and force-push.

## Build artifacts

- CI release asset: https://github.com/brksfrb/quick-replay/releases/download/v0.1.8/QuickReplay.exe (+ SHA256SUMS.txt)
- Local cross-build (cargo-xwin, MSVC target, built from fix commit `8aed60e` before the version
  bump, so it reports 0.1.7):
  `target/x86_64-pc-windows-msvc/release/QuickReplay.exe` (not installed anywhere).

## Release

- Version: 0.1.8
- Release: https://github.com/brksfrb/quick-replay/releases/tag/v0.1.8
- Assets: https://github.com/brksfrb/quick-replay/releases/download/v0.1.8/QuickReplay.exe and
  https://github.com/brksfrb/quick-replay/releases/download/v0.1.8/SHA256SUMS.txt

## Verified

- `cargo fmt --all` clean.
- `cargo test --workspace` on Linux: all pass, including 8 new `capture_policy` tests (F11
  windowed↔fullscreen switching, flicker under the settle time ignored, recreated fullscreen
  window refresh, stall refresh with backoff, no refresh when idle or windowed, failed or lost
  duplication falling back to WGC and retrying).
- `cargo xwin clippy --target x86_64-pc-windows-msvc --workspace --all-targets -- -D warnings`:
  clean (full type-check of the Windows code).
- `cargo xwin build --release --target x86_64-pc-windows-msvc`: builds.
- Also ran the same Windows clippy with Rust 1.100.0, the version CI uses. It is clean after 672b43c.
- GitHub Actions:
  - Release v0.1.8 (tests + release build + publish on windows-latest): **success**.
    https://github.com/brksfrb/quick-replay/actions/runs/43779074279
  - CI on 32c95c9: failed at clippy (pre-existing lint, see above).
    https://github.com/brksfrb/quick-replay/actions/runs/43779071953
  - CI on 672b43c (fmt, clippy, test, release build): **success**.
    https://github.com/brksfrb/quick-replay/actions/runs/43780247242

## Still to test on Burak's Windows PC (do not install remotely)

1. Minecraft 1.8.9, QuickReplay running in replay-buffer mode, press F11 into fullscreen:
   - the in-game cursor stays visible in menus (inventory, pause);
   - after about 1–2 s the log shows `screen capture Wgc -> Duplication (fullscreen changed; ...)`.
2. Save a replay covering the time before, during and after the F11 toggle (and toggling back):
   - the video keeps moving and is not frozen;
   - at most a short hitch (about 1 s) at each toggle;
   - the buffer is continuous across the toggle (no lost earlier footage).
3. Cursor in the recording: present in windowed mode. Absent while in OpenGL exclusive fullscreen
   (expected trade-off, see above).
4. F11 back to windowed: the log shows `Duplication -> Wgc`, and the recording has the cursor again.
5. Start a manual recording, toggle F11 a few times: the recording must not stop.
6. Optional: a Direct3D fullscreen game should stay on WGC, with no switch lines in the log.
7. If anything misbehaves, send `%LOCALAPPDATA%\QuickReplay\quickreplay.log` (or `data\quickreplay.log` next to a portable exe) (lines containing
   `screen capture`, `desktop duplication`).

QR_FULLSCREEN_RESULT: v0.1.8 https://github.com/brksfrb/quick-replay/releases/tag/v0.1.8 8aed60e release-success
