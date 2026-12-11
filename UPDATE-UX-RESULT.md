# QuickReplay v0.1.12 update UX and tray lifecycle

The fix is committed on a local branch based on v0.1.11. The feature push failed before reaching GitHub, so the fix is unmerged and v0.1.12 is pending. Checked on 2026-11-21 at 16:37 TRT.

## What changed

- `src/service/mod.rs`, `src/update_policy.rs`, `src/check_now.rs`, and `src/gui/{mod,settings}.rs` make Check now start the service if needed and restart into a verified update once it is ready. When capture is active, **Restart now** finishes any recording and clears the replay buffer. **Later** leaves capture and the ready update in place. A background download shows a tray notification and a Settings banner with **Restart now**. Automatic updates apply on an idle Quit or the next start, with Quit leaving the app closed. Settings displays the running version and the first launch after the swap shows **QuickReplay updated to v0.1.x**.
- `src/update.rs`, `src/update/processes.rs`, `src/update_files.rs`, `src/install.rs`, and `src/supervisor.rs` handle verified staging and replacement. The replacement process asks the old service and window to close, waits for exit, then terminates unresponsive matches from the same installation and Windows session. It replaces the executable and cleans up the staging file and backup. If launching the replacement fails, it restores the previous executable and keeps the update for retry. The new launcher also waits for the v0.1.11 supervisor during the legacy handoff.
- `src/ipc.rs`, `src/window_lifecycle.rs`, `src/gui/{mod,player}.rs`, and `src/service/tray.rs` keep the window tied to the service. Quit from either surface closes the service and its window. Title-bar close hides the window and preserves its page while the service keeps running. The tray reopens the window and the sidebar polls the live capture state. The window closes when its service exits or crashes, including while hidden. A standalone window still shows **Not running** and can start the service.

## Existing QuickReplay.new.exe

A staging file with no verified metadata triggers a release check. QuickReplay reuses the file only if its SHA-256 matches the latest newer GitHub release. An outdated, partial, or mismatched file is replaced only after a fresh download verifies. If verification is temporarily unavailable, QuickReplay keeps the file, reports the failure, and can retry. If GitHub confirms there is no newer release, QuickReplay removes the obsolete staging file. A verified update follows the normal ready, prompt, or restart flow.

An already-running v0.1.11 or v0.1.10 process still uses its original updater. If it downloads and swaps v0.1.12 successfully, the new launcher completes the handoff and shows the updated notice. If the old updater cannot swap the files, explicitly running the official v0.1.12 download against the existing installation invokes the new recovery path. It asks before interrupting active capture, closes old processes from that installation, and reuses the leftover only if its bytes match the selected release executable. Otherwise it stages the selected executable in its place. This recovery path requires the v0.1.12 download to exist.

## Git and release

| Item | Result |
| --- | --- |
| Base | `7b3a3d643fafc5a4c06d1391715d69111c28f81d`, the v0.1.11 commit and cached `origin/main` |
| Branch | `fix/update-ux-and-tray-lifecycle` |
| Fix commit | `0b68a0616caeef538ec734c41f9499657688f5ad` — fix: make updates visible and synchronize tray and window lifetime |
| Merge commit | None. The original local main ref still points to `7b3a3d6`. |
| Release commit and tag | Pending. No version bump, release commit, or annotated tag was made. |
| Compare and PR | [GitHub compare](https://github.com/brksfrb/quick-replay/compare/main...fix/update-ux-and-tray-lifecycle) will resolve after the feature branch is pushed. No PR was created. |
| Release and download | [v0.1.12 release page](https://github.com/brksfrb/quick-replay/releases/tag/v0.1.12) is the intended destination. No Windows build or download URL was produced by this work. |

The sandbox mounted the original Git metadata read-only. `git add` returned `Unable to create '/home/claude/repos/quick-replay/.git/worktrees/quick-replay-update-ux/index.lock': Read-only file system`. The commit is in writable fallback metadata and in [UPDATE-UX.bundle](UPDATE-UX.bundle), verified with `git bundle verify` against the v0.1.11 base. The requested SSH push using the committed branch failed with `Could not resolve hostname github.com: Temporary failure in name resolution`. GitHub CLI also reported that it is unauthenticated.

To resume, import the verified bundle in a writable clone with the base commit, push the feature branch, and merge the fix into current main after checks. Then bump the workspace versions in `Cargo.toml` and `Cargo.lock`, commit `chore: release 0.1.12`, push main with the annotated `v0.1.12` tag, and verify that the Release workflow publishes the executable and checksum.

## Test and build results

| Command or workflow | Result |
| --- | --- |
| `cargo fmt --all --check` and `git diff --check` | Passed. |
| `RUSTC_WRAPPER= cargo test --offline --workspace` | Passed on Linux. 139 tests passed, including the FFmpeg round-trip suite, update decisions, failed-launch rollback, existing Check now startup behavior, and window-lifecycle logic. |
| `RUSTC_WRAPPER= cargo clippy --offline --target x86_64-pc-windows-msvc --workspace --all-targets -- -D warnings` | Passed. This compiled the Windows test targets, including digest, staging, receipt, service shutdown signal, and stale-process test code. |
| `RUSTC_WRAPPER= cargo clippy --offline --workspace --all-targets -- -D warnings` | Failed on Linux with dead-code errors for the Windows app. The same command on the v0.1.11 base produced the same 108 binary and 41 test-target errors. |
| Windows CI and Release | The push and tag blockers prevented workflow runs for this fix. Windows runtime tests and the official `cargo build --release` remain pending. [CI workflow](https://github.com/brksfrb/quick-replay/actions/workflows/ci.yml) · [Release workflow](https://github.com/brksfrb/quick-replay/actions/workflows/release.yml) |

## Windows verification still required

- Click **Check now** with a newer release available. Verify the service starts if it was stopped, then the update restarts QuickReplay. With an active replay buffer or recording, verify both prompt buttons. **Later** should preserve the buffer and ready update. **Restart now** should save an active recording and restart.
- Verify the background download produces a tray notification and Settings banner. Verify an idle Quit closes QuickReplay and that the next launch is updated.
- Verify **QuickReplay updated to v0.1.12** appears once on the first launch after upgrading and Settings shows **QuickReplay v0.1.12**.
- Reproduce a stale QuickReplay process and an existing `QuickReplay.new.exe` next to `QuickReplay.exe`. Check the legacy handoff and recovery launcher with both a valid and a partial or wrong staged file. Confirm the old processes exit and the `.new.exe` and `.old.exe` files are cleaned up after success.
- Verify tray Quit closes the open Settings or Library window and window Quit closes the tray service. Close the window with its title-bar control, verify the tray remains, and reopen to the same page. Stop or crash the service with the window visible and hidden, and verify neither leaves an orphan window. With crash recovery enabled, verify the restarted service owns the tray icon.
- Smoke-test audio device selection, recording, and saving a replay after the update. Burak's PC was untouched.

QR_UPDATE_UX_RESULT: pending pending 0b68a0616caeef538ec734c41f9499657688f5ad blocked-dns
