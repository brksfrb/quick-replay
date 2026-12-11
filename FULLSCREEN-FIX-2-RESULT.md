# QuickReplay v0.1.9: Desktop Duplication reliability fix

## Root causes (0.1.8 log, session from line 4277 to the end)

What the log shows: Burak toggled Minecraft fullscreen and alt-tabbed about 10 times.

- **7×** `Duplication -> Duplication failed (fullscreen change settled): The parameter is incorrect. (0x80070057)`. The settle restart succeeded once.
- **1×** `couldn't refresh the screen capture: 0x80070057`.
- **225×** `desktop duplication reopened after 0 ms`. They come in runs at exactly 1 s intervals (127, 64, 12, 9, … in a row). Each run lasted until the next switch to WGC.

### 1. E_INVALIDARG on Duplication -> Duplication

- **Where:** `src/capture/video.rs` `reopen()`.
- **What went wrong:** `reopen()` called `Source::open()`, which runs `DesktopDuplication::new` → `IDXGIOutput1::DuplicateOutput`. Only after that did it shut down and drop the old session.
- **Why it fails:** DXGI allows one `IDXGIOutputDuplication` per output per process. `DuplicateOutput` returns E_INVALIDARG while the earlier duplication is still alive.
- **Where it hit:** the policy's 4-second "settle" refresh (`capture_policy::CaptureWatch::check`, `second_refresh_at`). The same path served the service's OpenGL refresh request (`service::check_opengl` → `refresh_capture`), which caused the "couldn't refresh the screen capture" line.

### 2. Duplication reopened once a second ("reopened after 0 ms")

- **Same ordering bug, after an ACCESS_LOST:** the old duplication was lost but still referenced. `DuplicateOutput` succeeded next to it. Then `s.capture = fresh` dropped the lost one, which invalidated the new session.
- **The loop:** the next `AcquireNextFrame` returned ACCESS_LOST again, and the `last_reopen_try` 1 s gate turned that into a reopen every second. Each "reopen" succeeded instantly, so the 5 s fallback to WGC never fired. The loop only ended when the user left fullscreen.
- **Effect:** frames were dropped and clips stuttered or froze.
- **Timeouts were not the cause:** `DXGI_ERROR_WAIT_TIMEOUT` was already handled as "no frame". `LastPresentTime == 0` was handled as "no new picture", not as a loss.

### Other findings

- **Unnecessary refreshes:** the settle refresh of a healthy duplication was pointless. A duplication follows the monitor, not a window, and a late mode switch already invalidates it (ACCESS_LOST). The same applied to the refresh when LWJGL2 recreates its fullscreen window, and to the service's OpenGL refresh, which is a WGC-only workaround.
- **AcquireNextFrame errors restarted the pipeline:** any error other than timeout/lost (e.g. DXGI_ERROR_INVALID_CALL, E_ACCESSDENIED on the secure desktop) went out through `poll()?` and restarted the whole capture pipeline.
- **The old fallback brought the cursor bug back:** after 5 s of failed reopens, 0.1.8 fell back to WGC and blocked duplication for a flat 60 s. That re-enabled the hidden cursor and frozen frames.
- **Older log lines are not from 0.1.8:** "screen capture went stale", "encoder stopped responding", and the watchdog lines all predate the 0.1.8 install (line 4268). None of them appear in the 0.1.8 session, so they were not touched.

## What changed

### `src/capture/duplication.rs`
- The duplication is now an `Option`.
- New `restart()` releases the old duplication, flushes queued copies, and only then calls `DuplicateOutput`. If that fails, the source stays a released duplication (it reports itself lost) and keeps its last picture.
- `poll()` releases a lost session immediately. It uses `capture_policy::acquire_failure`: only WAIT_TIMEOUT means "no new frame"; every other acquire error means "lost", so the session is reopened instead of the pipeline being restarted.
- The last loss cause is kept for the log.
- Frames are never held between polls (`ReleaseFrame` is always called).

### `src/capture/video.rs`
- `reopen()` uses `reopen_order()`:
  - **Duplication -> Duplication:** release the old session first.
  - **Every other switch:** open the new session first and keep the old one if that fails.
- A lost duplication is handled by the new `DuplicationRecovery` (below). It no longer falls back to WGC while the OpenGL fullscreen game is in front. Leaving fullscreen or alt-tabbing still switches to WGC through the policy.
- The service's refresh request is skipped while on Duplication.
- Every successful re-acquire requests a keyframe.
- The replay buffer, encoder and converter are untouched by any switch.

### `src/capture_policy.rs` (platform-independent, unit tested)
- **No refresh of a healthy duplication:** no settle refresh and no window-recreate refresh while on Duplication. WGC keeps both.
- **`DuplicationRecovery`:**
  - First reopen happens immediately.
  - After a failed reopen, or a loss soon after a reopen, it backs off 250 ms → 500 ms → … → 5 s (cap).
  - It never gives up.
  - Logging: one line when the loss starts, one on the first successful reopen, one "lost again right after reopening" / "can't be reopened yet" warning, then at most one reminder per minute, and a summary once the duplication has been stable for 10 s.
- **Faster retry after a failed WGC -> Duplication switch:** 2 s, doubling to 60 s (was a flat 60 s).
- **New helpers:** `reopen_order`, `external_refresh_needed`, `acquire_failure`.

## Branch / commits / tag

| | |
|---|---|
| Branch | `fix/fullscreen-duplication` (pushed) |
| Fix commit | `8b5bde9` fix: stop Desktop Duplication reopen loop and E_INVALIDARG settle restarts |
| Merge | fast-forward of `main` from 672b43c to 8b5bde9 |
| Release commit | `44e4dc7` chore: release 0.1.9 (Cargo.toml, Cargo.lock) |
| Tag | `v0.1.9` (annotated, pushed) |

Push note: `/etc/ssh/ssh_config.d/20-systemd-ssh-proxy.conf` on this host is owned by `nobody`, which makes ssh refuse to run. Git was run with `GIT_SSH_COMMAND="ssh -F ~/.ssh/config"`, i.e. only the user's own ssh config, with StrictHostKeyChecking still on. Nothing was force-pushed.

## Windows build / release

- Release workflow: https://github.com/brksfrb/quick-replay/actions/runs/44023484294
- CI on main: https://github.com/brksfrb/quick-replay/actions/runs/44023479906
- Release page: https://github.com/brksfrb/quick-replay/releases/tag/v0.1.9
- Release workflow result: **success**. CI on main (44e4dc7): **success** (fmt, Windows clippy `-D warnings`, `cargo test --workspace`, release build).
- Assets (published, not draft, not prerelease):
  - https://github.com/brksfrb/quick-replay/releases/download/v0.1.9/QuickReplay.exe (6,416,896 bytes)
  - https://github.com/brksfrb/quick-replay/releases/download/v0.1.9/SHA256SUMS.txt

## Verified here (Linux host)

- `cargo fmt --all --check`: clean.
- `cargo test --workspace`: all pass. That includes 17 `capture_policy` tests, 8 of them new or changed:
  - release-first ordering for Duplication -> Duplication
  - WAIT_TIMEOUT is not ACCESS_LOST
  - no Duplication -> Duplication settle refresh
  - a recreated OpenGL fullscreen window keeps the session
  - alt-tab out and back switches once each way
  - a failed switch retries with growing backoff
  - the 0.1.8 flapping pattern backs off (≤ ~33 reopens in 130 s instead of 127) and logs ≤ 5 lines
  - failing reopens keep retrying on duplication (no WGC fallback) with ≤ 4 log lines over 2 minutes
- `cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings`: clean. This type-checks the Windows code; it does not link.
- Linux-host clippy with `-D warnings` fails only on dead-code that is used solely on Windows. That failure already exists on main, and CI runs on Windows only.
- DXGI behaviour itself cannot run here.

## Still to test on Burak's Windows PC (do not install anything remotely)

1. **Enter fullscreen:** in Minecraft 1.8.9, press F11 into fullscreen.
   - The log shows one `Wgc -> Duplication` line.
   - There is no `Duplication -> Duplication failed` and no 0x80070057.
   - The in-game cursor stays visible in menus.
   - Clips are smooth, not frozen.
2. **Stay in fullscreen for several minutes.** `desktop duplication reopened` should appear at most once per real mode change, not every second. Any loss episode logs about 2–3 lines.
3. **Leave fullscreen:** press F11 again. Expect `Duplication -> Wgc`, then optionally `Wgc -> Wgc (settled)`. The desktop is captured with the cursor.
4. **Alt-tab:** alt-tab out of fullscreen and back. Expect one switch each way, no stuck session, no repeated lines, and clips from before and after the switch both play.
5. **Save during switches:** save a replay that spans the switches. The buffer is kept and the video resumes on a keyframe.
6. **Note:** while on Duplication the recording itself has no cursor drawn in (same trade-off as 0.1.8). The real in-game hardware cursor must still be visible on screen.

QR_FULLSCREEN_RESULT: v0.1.9 https://github.com/brksfrb/quick-replay/releases/tag/v0.1.9 8b5bde9 success
