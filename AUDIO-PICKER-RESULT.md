# QuickReplay audio device picker

## Changes

- **Settings → Sound → System audio output** lists active Windows render endpoints by friendly name. **Windows default** is the first choice. Settings refreshes the lists when opened and every three seconds while visible. The **Microphone input** picker shares the same behavior for active capture endpoints. `src/gui/settings.rs`, `src/gui/mod.rs`, `src/win/audio_devices.rs`
- The config saves endpoint IDs. Existing configs and an explicit **Windows default** selection follow the Windows default for each source. `src/config.rs`
- WASAPI loopback opens the selected render endpoint. If a saved endpoint becomes unavailable, the source tries the Windows default, logs the fallback, and retries the saved endpoint every two seconds. It logs when the selected endpoint is restored. Device changes reopen only the affected WASAPI source while the audio encoder, active recording, and replay buffer continue. `src/capture/audio.rs`, `src/audio_device_policy.rs`, `src/capture/mod.rs`, `src/service/mod.rs`

## Git and release

| Item | Status |
| --- | --- |
| Base and last verified local `origin/main` | `44e4dc7b2b2fed81382ba7b6eafb286deb200ef5` (`v0.1.9`) |
| Feature branch | `feat/audio-output-picker` in the isolated checkout at `/tmp/quick-replay-picker-commit.mUJzCk` |
| Feature commit | `f217cbbd8f3a0fb8e9f60fc66ed97099ddee0d5b` (`feat: add audio endpoint pickers`) |
| Merge and main commit | Pending. The feature remains off `main` and the remote tip could not be rechecked. |
| Release commit and tag | Pending. Target `chore: release 0.1.10` and annotated tag `v0.1.10`. |
| Windows build download | Pending. The feature push failed before SSH authentication, so GitHub Actions has no feature or release artifact. |

The shared Git metadata is read-only. `git add` failed while creating `/home/claude/repos/quick-replay/.git/worktrees/quick-replay-audio-picker/index.lock`. The commit is available in the isolated checkout and in a verified Git bundle with `44e4dc7` as its prerequisite. [Download the feature commit bundle](/tmp/quick-replay-picker-commit.mUJzCk/audio-output-picker.bundle).

The feature push to `git@github.com:brksfrb/quick-replay.git` failed with `ssh: Could not resolve hostname github.com: Temporary failure in name resolution`. `gh auth status` reports no logged-in GitHub host. Shipping requires working GitHub DNS and SSH access for the push. Once Windows CI passes, the feature can merge and the release commit and annotated tag can trigger the official Windows Release workflow.

- [GitHub compare for the feature branch](https://github.com/brksfrb/quick-replay/compare/main...feat/audio-output-picker) (pending branch push).
- [GitHub CI workflow](https://github.com/brksfrb/quick-replay/actions/workflows/ci.yml) and [GitHub Release workflow](https://github.com/brksfrb/quick-replay/actions/workflows/release.yml). Both are pending a push that triggers them. PR pending if needed for CI.
- [Planned v0.1.10 release](https://github.com/brksfrb/quick-replay/releases/tag/v0.1.10) (pending publication).

## Tests and build

| Command or check | Result |
| --- | --- |
| `cargo fmt --all --check` | Passed. |
| `cargo test --workspace` | Passed on Linux, 124 tests including five new endpoint selection and config tests. |
| `cargo clippy --workspace --all-targets -- -D warnings` | Fails on native Linux on dead-code warnings from the Windows-only app. Reproduced on the unmodified v0.1.9 base. |
| `cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings` | Passed from Linux with the Windows target, including test compilation. |
| `git diff --check` and `git bundle verify` | Passed. |
| Windows CI and release build (`cargo test --workspace`, `cargo build --release`) | Pending GitHub Actions. The v0.1.9 running executable hash, v0.1.10 executable and checksum, and Windows WASAPI behavior remain unverified. |

Cargo tests and Clippy ran as `claude`, offline with `RUSTC_WRAPPER=` because the configured `sccache` was blocked in the sandbox. Verification used the Linux test suite and Windows-target compilation. Windows hardware and live load verification remain pending.

## Checks on Burak's Windows PC

1. Open **Settings → Sound**. Confirm **Windows default** is first and active outputs appear by name. Choose **SteelSeries Sonar - Gaming**, reopen QuickReplay, and verify the selection persists.
2. Play game audio through Gaming and music through a separate Sonar Media endpoint. Save a clip covering audio after the switch. Confirm the game is audible and the music is absent. Also save a replay spanning the switch to confirm the earlier video remains available.
3. Select **Windows default**, change the system's default output, and verify later clips follow that output.
4. With Gaming selected, disconnect or disable its endpoint while Settings is open. Watch the dropdown and logs, verify new audio falls back to the Windows default, and reconnect or enable Gaming. Verify the saved choice resumes capturing Gaming automatically and that the replay buffer and any active recording continue through both transitions.
5. If microphone capture is enabled, select a named input and confirm the expected mic is mixed in. Repeat with **Windows default**.

QR_AUDIO_PICKER_RESULT: pending pending f217cbbd8f3a0fb8e9f60fc66ed97099ddee0d5b blocked-before-ci
