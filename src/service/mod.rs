//! The always-running tray process: hotkeys, the capture pipeline, notifications.
//! It has no visible window; the settings/library window is a separate process started on demand.

mod files;
mod overlay;
mod tray;

use crate::capture::{Event, EventSink, Pipeline, PreservedReplay};
use crate::check_now::UpdateStatus;
use crate::config::Config;
use crate::ipc::{self, Command, Status};
use crate::safety::{self, wake_schedule, WakeSchedule};
use crate::update::{self, AfterSwap, Pending};
use crate::update_policy::{apply_on_restart, CheckRequest, ReadyAction, RestartPrompt};
use crate::win::{clipboard, monitors, wide, ComGuard};
use crate::{install, paths};
use overlay::{Glyph, Overlay, Placement, Toast};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tray::{MenuItem, Tray, WM_TRAY};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct StartMode {
    pub open_window: bool,
    pub first_run: bool,
    pub updated: bool,
    pub update_failed: bool,
    pub open_settings: bool,
}

/// What clicking the visible notification does.
enum ToastAction {
    OpenVideo(PathBuf),
}

const HOTKEY_RECORD: i32 = 100;
const TIMER_ANIMATE: usize = 1;
const TIMER_BADGE: usize = 2;
const TIMER_RESTART: usize = 3;
const TIMER_CLEANUP: usize = 4;
const TIMER_TRIM: usize = 5;
const TIMER_UPDATE: usize = 6;
const TIMER_RESUME: usize = 7;
const TIMER_WATCHDOG: usize = 8;
const TIMER_CHECKPOINT: usize = 9;
/// How often the service checks that the capture thread is still making progress.
const WATCHDOG_TICK_MS: u32 = 2_000;
/// How often the in-memory replay buffer is copied to disk so a process crash can still be saved.
const CHECKPOINT_MS: u32 = 20_000;
/// After waking from sleep, give the display and GPU time to come back before capturing again.
const RESUME_DELAY_MS: u32 = 5_000;
/// First update check a minute after start (not during login rush), then every 6 hours.
const FIRST_UPDATE_MS: u32 = 60_000;
const UPDATE_INTERVAL_MS: u32 = 6 * 60 * 60 * 1000;
/// Shortly after the pipeline starts, hand back the memory only driver setup touched. Only once:
/// trimming later would push the replay buffer out to the page file (disk writes).
const FIRST_TRIM_MS: u32 = 5_000;
const ANIMATE_MS: u32 = 16;
const CLEANUP_MS: u32 = 60 * 60 * 1000;
const MAX_RESTART_DELAY_SECS: u32 = 60;
/// A pipeline that ran this long counts as healthy, resetting the retry backoff.
const HEALTHY_RUN: Duration = Duration::from_secs(30);
const PBT_APMRESUMEAUTOMATIC: usize = 0x12;
const PBT_APMRESUMESUSPEND: usize = 0x7;
/// A monitor that was off at least this long may bring back a broken capture session.
const DISPLAY_OFF_MIN: Duration = Duration::from_secs(5);
/// Capture failures this soon after a wake-up are expected (the display and GPU are still coming
/// back) and are retried without a notification.
const QUIET_AFTER_WAKE: Duration = Duration::from_secs(60);
const WTS_SESSION_UNLOCK: usize = 0x8;
/// GUID_CONSOLE_DISPLAY_STATE: the monitor turned off (0), on (1) or dimmed (2).
const DISPLAY_STATE_GUID: windows::core::GUID = windows::core::GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);
const MENU_OPEN: u32 = 1;
const MENU_RECORD: u32 = 2;
const MENU_BUFFER: u32 = 3;
const MENU_QUIT: u32 = 4;
const MENU_UPDATE: u32 = 5;
const MENU_SAVE_BASE: u32 = 100;

thread_local! {
    static SERVICE: RefCell<Option<Service>> = const { RefCell::new(None) };
}

/// True when a pipeline was started at or after the wake that asked for a restart.
fn started_after_wake(started: Option<Instant>, woke: Option<Instant>) -> bool {
    match (started, woke) {
        (Some(started), Some(woke)) => started >= woke,
        _ => false,
    }
}

struct Service {
    hwnd: HWND,
    config: Config,
    pipeline: Option<Pipeline>,
    pipeline_started: Option<Instant>,
    /// Counts pipeline starts so failure reports from an old pipeline are ignored.
    pipeline_generation: u64,
    events_rx: Receiver<Event>,
    events: EventSink,
    tray: Tray,
    toast: Option<Overlay>,
    /// The video the visible notification is about; clicking it opens the player.
    toast_action: Option<ToastAction>,
    opengl_front: bool,
    display_off_since: Option<Instant>,
    /// When the PC last woke up (sleep, monitor or unlock): capture may need a few tries then.
    woke_at: Option<Instant>,
    /// A wake restart is waiting on TIMER_RESUME. Further wake events only push that timer.
    wake_restart_pending: bool,
    /// Stop+start is on the stack. A nested request is stored in `restart_again` and run after.
    restart_in_progress: bool,
    restart_again: bool,
    failure_notified: bool,
    pending_update: Option<Pending>,
    update_check: CheckRequest,
    update_prompt: RestartPrompt,
    update_status: Option<UpdateStatus>,
    badge: Option<Overlay>,
    replay_hotkeys: Vec<(i32, u32)>,
    recording_since: Option<Instant>,
    buffer_enabled: bool,
    restart_after_recording: bool,
    failure: Option<String>,
    restart_delay_secs: u32,
    /// Replay buffer taken from the pipeline that just stopped, waiting for the next start.
    preserved: Option<PreservedReplay>,
    /// Set on quit so an in-flight checkpoint doesn't publish a file after a normal exit.
    checkpoint_cancel: Arc<AtomicBool>,
    /// The rolling checkpoint path still holds crash evidence we could not move aside.
    checkpoint_blocked: bool,
    taskbar_created: u32,
    gui_shutdown: Option<ipc::GuiShutdown>,
    shutting_down: bool,
}

fn modifiers(key: &crate::hotkey::Hotkey) -> HOT_KEY_MODIFIERS {
    let mut m = MOD_NOREPEAT;
    for (on, flag) in [(key.ctrl, MOD_CONTROL), (key.alt, MOD_ALT), (key.shift, MOD_SHIFT), (key.win, MOD_WIN)] {
        if on {
            m |= flag;
        }
    }
    m
}

fn format_duration(seconds: f64) -> String {
    let secs = seconds.round() as u64;
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

impl Service {
    /// An OpenGL game fills the screen. Hiding our windows from the recording would freeze the
    /// capture of such a game, so in that case nothing may be hidden that way.
    fn opengl_fullscreen(&self) -> bool {
        let monitor = monitors::find(&self.config.video.monitor).map_or(0, |m| m.handle);
        monitors::fullscreen_app_on(monitor) && monitors::foreground_uses_opengl()
    }

    /// Notices an OpenGL fullscreen app taking over (or leaving). Windows hidden from the recording
    /// that were on screen when such an app started leave its capture frozen even after they are
    /// gone, so the capture session is replaced by a fresh one (the replay buffer is kept).
    fn check_opengl(&mut self) {
        let now = self.opengl_fullscreen();
        if now != self.opengl_front {
            log::info!(
                "OpenGL fullscreen app {}",
                if now { "in front: nothing is hidden from the recording" } else { "gone" }
            );
            if now {
                if let Some(pipeline) = &self.pipeline {
                    pipeline.refresh_capture();
                }
            }
        }
        self.opengl_front = now;
    }

    fn placement(&self, corner: crate::config::Corner, hide: bool) -> Placement {
        let monitor = monitors::find(&self.config.video.monitor).map_or(0, |m| m.handle);
        let hide = hide && !self.opengl_fullscreen();
        Placement { monitor, corner, hide_from_capture: hide, over_taskbar: self.config.notifications.over_taskbar }
    }

    /// A notification that opens `video` in the player when clicked.
    fn notify_video(&mut self, title: &str, subtitle: &str, video: &Path) {
        self.notify(Glyph::Check, title, &format!("{subtitle} · click to watch"));
        self.toast_action = Some(ToastAction::OpenVideo(video.to_path_buf()));
    }

    /// Checks GitHub on a worker thread; the result comes back as an event.
    fn check_updates(&mut self, explicit: bool) {
        if paths::is_dev_build() || paths::is_isolated() {
            self.update_status = Some(UpdateStatus::Disabled);
            return;
        }
        if self.pending_update.is_some() {
            if explicit {
                self.offer_update(true);
            }
            return;
        }
        if !explicit && !self.config.general.auto_update && !update::has_staged_exe() {
            return;
        }
        if !self.update_check.begin(explicit) {
            return;
        }
        self.update_status = Some(UpdateStatus::Checking);
        let events = self.events.clone();
        let spawned = std::thread::Builder::new().name("update".into()).spawn(move || {
            events.send(Event::UpdateChecked(update::prepare()));
        });
        if let Err(err) = spawned {
            self.update_check.finish();
            self.update_status = Some(UpdateStatus::Failed);
            log::warn!("could not start the update check: {err}");
            if explicit {
                self.notify(Glyph::Warning, "Couldn't check for updates", "The update check could not start");
            }
        }
    }

    fn update_checked(&mut self, result: Result<Option<Pending>, String>) {
        let explicit = self.update_check.finish();
        match result {
            Ok(Some(pending)) => {
                self.update_status = Some(UpdateStatus::Available);
                self.pending_update = Some(pending);
                self.offer_update(explicit);
            }
            Ok(None) => {
                self.update_status = Some(UpdateStatus::UpToDate);
                if explicit {
                    self.notify(
                        Glyph::Check,
                        "QuickReplay is up to date",
                        &format!("Version {}", env!("CARGO_PKG_VERSION")),
                    );
                }
            }
            Err(message) => {
                self.update_status = Some(UpdateStatus::Failed);
                log::warn!("update check failed: {message}");
                if explicit {
                    self.notify(Glyph::Warning, "Couldn't check for updates", &message);
                } else if update::has_staged_exe() {
                    self.notify_update(
                        "Couldn't verify the QuickReplay update",
                        "Open Settings and select Check now to retry.",
                    );
                }
            }
        }
    }

    fn notify_update(&mut self, title: &str, message: &str) {
        if !self.tray.notify(title, message) {
            log::warn!("could not show tray notification: {title}");
            self.notify(Glyph::Check, title, message);
        }
    }

    fn notify_update_ready(&mut self) {
        if let Some(pending) = &self.pending_update {
            let title = format!("QuickReplay update v{} ready", pending.version);
            self.notify_update(&title, "Open Settings to restart now.");
        }
    }

    fn offer_update(&mut self, explicit: bool) {
        if self.pending_update.is_none() {
            return;
        }
        if explicit {
            self.update_status = Some(UpdateStatus::Available);
        }
        let status = self.status();
        let capture_active = status.recording || status.buffer_active || self.preserved.is_some();
        match self.update_prompt.offer(explicit, capture_active) {
            ReadyAction::Confirm => ipc::open_gui(),
            ReadyAction::Restart => {
                self.restart_for_update(AfterSwap::Settings);
            }
            ReadyAction::Notify => self.notify_update_ready(),
        }
    }

    fn restart_for_update(&mut self, after: AfterSwap) -> bool {
        self.update_prompt.dismiss();
        let Some(pending) = &self.pending_update else { return false };
        match update::start_helper(pending, after) {
            Ok(()) => {
                self.finish_quit();
                true
            }
            Err(message) => {
                log::error!("could not start the update to v{}: {message}", pending.version);
                self.pending_update = update::pending();
                self.update_status = Some(UpdateStatus::InstallFailed);
                self.notify(Glyph::Warning, "Update failed", &message);
                false
            }
        }
    }

    fn notify(&mut self, glyph: Glyph, title: &str, subtitle: &str) {
        self.toast_action = None;
        let n = &self.config.notifications;
        if !n.enabled {
            return;
        }
        let place = self.placement(n.position, n.hide_from_capture);
        let accent = n.accent_rgb();
        let hold = Duration::from_millis(u64::from(n.duration_ms.clamp(800, 10_000)));
        if n.sound {
            let alias = wide("Notification.Default");
            unsafe {
                let _ = PlaySoundW(PCWSTR(alias.as_ptr()), None, SND_ALIAS | SND_ASYNC | SND_NODEFAULT);
            }
        }
        if let Some(toast) = &mut self.toast {
            let content = Toast { glyph, title: title.into(), subtitle: subtitle.into() };
            toast.show_toast(&content, &place, accent, hold);
            unsafe { SetTimer(Some(self.hwnd), TIMER_ANIMATE, ANIMATE_MS, None) };
        }
    }

    fn register_hotkeys(&mut self) {
        unsafe {
            for (id, _) in self.replay_hotkeys.drain(..) {
                let _ = UnregisterHotKey(Some(self.hwnd), id);
            }
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_RECORD);
        }
        let mut taken = Vec::new();
        for (index, entry) in self.config.replay.hotkeys.iter().enumerate() {
            let id = index as i32 + 1;
            if unsafe { RegisterHotKey(Some(self.hwnd), id, modifiers(&entry.hotkey), u32::from(entry.hotkey.vk)) }
                .is_ok()
            {
                self.replay_hotkeys.push((id, entry.seconds));
            } else {
                taken.push(entry.hotkey.to_string());
            }
        }
        if let Some(key) = self.config.recording.hotkey {
            if unsafe { RegisterHotKey(Some(self.hwnd), HOTKEY_RECORD, modifiers(&key), u32::from(key.vk)) }.is_err() {
                taken.push(key.to_string());
            }
        }
        if !taken.is_empty() {
            log::warn!("hotkeys already in use: {taken:?}");
            self.notify(
                Glyph::Warning,
                "Shortcut already in use",
                &format!("{} · pick another in settings", taken.join(", ")),
            );
        }
    }

    fn buffer_seconds(&self) -> Option<u32> {
        self.buffer_enabled.then(|| self.config.replay.buffer_seconds())
    }

    fn start_pipeline(&mut self, restart_reason: Option<&'static str>) -> bool {
        if self.pipeline.is_some() {
            return true;
        }
        self.pipeline_generation += 1;
        let result = Pipeline::start(
            &self.config,
            self.buffer_seconds(),
            self.events.clone(),
            self.pipeline_generation,
            self.preserved.as_ref(),
            restart_reason,
        );
        self.accept_pipeline(result)
    }

    fn accept_pipeline(&mut self, result: Result<Pipeline, String>) -> bool {
        match result {
            Ok(pipeline) => {
                let i = &pipeline.info;
                log::info!("capturing {}x{} {:?} via {} (audio: {})", i.width, i.height, i.codec, i.encoder, i.audio);
                if i.codec != self.config.video.codec {
                    self.notify(Glyph::Warning, "Using H.264 instead", "This PC has no hardware HEVC encoder");
                }
                self.pipeline = Some(pipeline);
                self.preserved = None;
                self.pipeline_started = Some(Instant::now());
                unsafe { SetTimer(Some(self.hwnd), TIMER_TRIM, FIRST_TRIM_MS, None) };
                self.failure = None;
                self.failure_notified = false;
                true
            }
            Err(err) => {
                self.pipeline_failed(err);
                false
            }
        }
    }

    fn stop_pipeline(&mut self) {
        // Joins the capture threads (or gives up if one is stuck inside the encoder) and keeps
        // the replay buffer for the next start.
        if let Some(pipeline) = self.pipeline.take() {
            let kept = pipeline.stop_and_take();
            if let Some(replay) = &kept {
                log::info!("kept {:.1}s of replay buffer across the capture restart", replay.seconds());
            }
            self.preserved = kept;
        }
        self.pipeline_started = None;
    }

    fn restart_pipeline(&mut self, reason: &'static str) {
        if self.recording_since.is_some() {
            self.restart_after_recording = true;
            return;
        }
        if self.restart_in_progress {
            self.restart_again = true;
            return;
        }
        self.restart_in_progress = true;
        loop {
            self.restart_again = false;
            // This call is the one restart. A wake timer must not start a second stop/start
            // as soon as the message loop runs again.
            self.wake_restart_pending = false;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_RESUME);
            }
            if let Some(seconds) = self.buffer_seconds() {
                self.pipeline_started = None;
                self.pipeline_generation += 1;
                let result = Pipeline::restart(
                    self.pipeline.take(),
                    &mut self.preserved,
                    &self.config,
                    seconds,
                    self.events.clone(),
                    self.pipeline_generation,
                    reason,
                );
                self.accept_pipeline(result);
            } else {
                self.stop_pipeline();
                self.preserved = None;
            }
            if !self.restart_again {
                break;
            }
            log::info!("running the capture restart that arrived while the previous one was still stopping");
        }
        self.restart_in_progress = false;
    }

    /// After the PC woke up (sleep, monitor or unlock): start a fresh capture once the display is back.
    /// Resume, monitor-on and unlock often arrive as a burst; they share one delayed restart.
    fn schedule_wake_restart(&mut self) {
        self.woke_at = Some(Instant::now());
        match wake_schedule(self.restart_in_progress, self.wake_restart_pending) {
            WakeSchedule::Defer => {
                self.restart_again = true;
                log::info!("wake during a capture restart; it will run again once the encoder is released");
            }
            WakeSchedule::Coalesce => {
                log::info!(
                    "another wake event; keeping a single capture restart {} s from now",
                    RESUME_DELAY_MS / 1000
                );
                unsafe { SetTimer(Some(self.hwnd), TIMER_RESUME, RESUME_DELAY_MS, None) };
            }
            WakeSchedule::Arm => {
                log::info!("the PC woke up: restarting the screen capture in {} s", RESUME_DELAY_MS / 1000);
                self.wake_restart_pending = true;
                unsafe { SetTimer(Some(self.hwnd), TIMER_RESUME, RESUME_DELAY_MS, None) };
            }
        }
    }

    fn pipeline_failed(&mut self, message: String) {
        log::error!("capture failed: {message}");
        let healthy = self.pipeline_started.is_some_and(|t| t.elapsed() > HEALTHY_RUN);
        if healthy {
            self.restart_delay_secs = 0;
        }
        if self.recording_since.take().is_some() {
            self.hide_badge();
        }
        self.stop_pipeline();
        let waking = self.woke_at.is_some_and(|t| t.elapsed() < QUIET_AFTER_WAKE);
        if !self.failure_notified && !waking {
            self.failure_notified = true;
            self.notify(Glyph::Warning, "Capture stopped", &format!("{message} · retrying"));
        }
        self.failure = Some(message);
        self.restart_delay_secs = (self.restart_delay_secs * 2).clamp(2, MAX_RESTART_DELAY_SECS);
        unsafe { SetTimer(Some(self.hwnd), TIMER_RESTART, self.restart_delay_secs * 1000, None) };
    }

    /// `seconds == 0` means the length of the first replay shortcut.
    fn save_replay(&mut self, seconds: u32) {
        let seconds = match seconds {
            0 => self.config.replay.hotkeys.first().map_or(self.config.replay.buffer_seconds(), |h| h.seconds),
            s => s,
        };
        let Some(pipeline) = self.pipeline.as_ref().filter(|p| p.has_buffer()) else {
            self.notify(Glyph::Warning, "Replay buffer is off", "Turn it on from the tray menu");
            return;
        };
        let path = files::new_video_path(&self.config, "Replay");
        if !pipeline.save_replay(seconds, path) {
            self.notify(Glyph::Warning, "Nothing to save yet", "The replay buffer is still starting");
        }
    }

    fn toggle_recording(&mut self) {
        if self.recording_since.take().is_some() {
            if let Some(pipeline) = &self.pipeline {
                pipeline.stop_recording();
            }
            self.hide_badge();
            if !self.buffer_enabled || self.restart_after_recording {
                let restart = self.buffer_enabled;
                self.restart_after_recording = false;
                if restart {
                    self.restart_pipeline("recording finished");
                } else {
                    self.stop_pipeline();
                }
            }
        } else {
            if !self.start_pipeline(None) {
                return;
            }
            let path = files::new_video_path(&self.config, "Recording");
            if let Some(pipeline) = &self.pipeline {
                pipeline.start_recording(path);
            }
            self.recording_since = Some(Instant::now());
            let indicator_shown = self.config.recording.show_indicator;
            self.update_badge();
            if indicator_shown {
                unsafe { SetTimer(Some(self.hwnd), TIMER_BADGE, 1000, None) };
            } else {
                self.notify(Glyph::Record, "Recording started", "Press the shortcut again to stop");
            }
        }
        self.update_tray();
    }

    fn toggle_buffer(&mut self) {
        self.buffer_enabled = !self.buffer_enabled;
        match &self.pipeline {
            Some(pipeline) if self.recording_since.is_some() => pipeline.set_buffer_seconds(self.buffer_seconds()),
            _ => self.restart_pipeline("replay buffer toggled"),
        }
        let state = if self.buffer_enabled { "on" } else { "off" };
        self.notify(Glyph::Check, &format!("Replay buffer {state}"), "");
        self.update_tray();
    }

    fn update_badge(&mut self) {
        self.check_opengl();
        let Some(since) = self.recording_since else {
            return;
        };
        if !self.config.recording.show_indicator {
            return;
        }
        let r = &self.config.recording;
        // The badge was asked to stay out of the video, which isn't possible over an OpenGL game
        // without freezing it: leave it away until that game is closed or left.
        if r.hide_indicator_from_capture && self.opengl_fullscreen() {
            if let Some(badge) = &mut self.badge {
                badge.hide();
            }
            return;
        }
        let place = self.placement(r.indicator_position, r.hide_indicator_from_capture);
        if let Some(badge) = &mut self.badge {
            badge.show_badge(since.elapsed(), &place);
        }
    }

    fn hide_badge(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_BADGE);
        }
        if let Some(badge) = &mut self.badge {
            badge.hide();
        }
    }

    fn status(&self) -> Status {
        Status {
            buffer_active: self.pipeline.as_ref().is_some_and(Pipeline::has_buffer),
            recording: self.recording_since.is_some(),
            error: self.failure.is_some(),
            recording_secs: self.recording_since.map_or(0, |t| t.elapsed().as_secs() as u32),
        }
    }

    fn update_tray(&mut self) {
        let tooltip = if self.recording_since.is_some() {
            "QuickReplay · recording".to_string()
        } else if self.failure.is_some() {
            "QuickReplay · capture error".to_string()
        } else if self.buffer_enabled {
            format!("QuickReplay · replay buffer on ({}s)", self.config.replay.buffer_seconds())
        } else {
            "QuickReplay · replay buffer off".to_string()
        };
        let recording = self.recording_since.is_some();
        self.tray.update(recording, &tooltip);
    }

    fn menu_items(&self) -> Vec<MenuItem> {
        let mut items = vec![MenuItem { default: true, ..MenuItem::new(MENU_OPEN, "Open QuickReplay") }];
        items.push(MenuItem::new(MenuItem::SEPARATOR, ""));
        let buffer_ready = self.pipeline.as_ref().is_some_and(Pipeline::has_buffer);
        for (index, entry) in self.config.replay.hotkeys.iter().enumerate() {
            let label = format!("Save last {}\t{}", format_duration(f64::from(entry.seconds)), entry.hotkey);
            items.push(MenuItem { enabled: buffer_ready, ..MenuItem::new(MENU_SAVE_BASE + index as u32, label) });
        }
        let record_label = if self.recording_since.is_some() { "Stop recording" } else { "Start recording" };
        let record_key = self.config.recording.hotkey.map(|k| format!("\t{k}")).unwrap_or_default();
        items.push(MenuItem::new(MENU_RECORD, format!("{record_label}{record_key}")));
        items.push(MenuItem { checked: self.buffer_enabled, ..MenuItem::new(MENU_BUFFER, "Replay buffer") });
        items.push(MenuItem::new(MenuItem::SEPARATOR, ""));
        if let Some(pending) = &self.pending_update {
            items.push(MenuItem::new(MENU_UPDATE, format!("Update v{} ready · Restart now", pending.version)));
        }
        items.push(MenuItem::new(MENU_QUIT, "Quit"));
        items
    }

    fn menu_command(&mut self, id: u32) {
        match id {
            MENU_OPEN => ipc::open_gui(),
            MENU_RECORD => self.toggle_recording(),
            MENU_BUFFER => self.toggle_buffer(),
            MENU_QUIT => self.quit(),
            MENU_UPDATE => self.offer_update(true),
            id if id >= MENU_SAVE_BASE => {
                if let Some(entry) = self.config.replay.hotkeys.get((id - MENU_SAVE_BASE) as usize) {
                    self.save_replay(entry.seconds);
                }
            }
            _ => {}
        }
    }

    fn reload_config(&mut self) {
        let new = Config::load(&paths::config_path());
        let capture_changed = self.config.capture_differs(&new);
        let replay_toggled = self.config.replay.enabled != new.replay.enabled;
        self.config = new;
        install::sync_autostart(self.config.general.start_with_windows);
        self.register_hotkeys();
        if replay_toggled {
            self.buffer_enabled = self.config.replay.enabled;
        }
        if let Some(pipeline) = &self.pipeline {
            // A restart for another setting may be deferred until the recording finishes.
            pipeline.set_audio_devices(&self.config.audio.devices);
        }
        if capture_changed {
            self.restart_pipeline("capture settings changed");
        } else if let Some(pipeline) = &self.pipeline {
            pipeline.set_buffer_seconds(self.buffer_seconds());
        }
        if self.recording_since.is_some() {
            if self.config.recording.show_indicator {
                self.update_badge();
                unsafe { SetTimer(Some(self.hwnd), TIMER_BADGE, 1000, None) };
            } else {
                self.hide_badge();
            }
        }
        self.update_tray();
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::ReloadConfig => self.reload_config(),
            Command::SaveReplay(seconds) => self.save_replay(seconds),
            Command::ToggleRecording => self.toggle_recording(),
            Command::ToggleBuffer => self.toggle_buffer(),
            Command::Quit => self.quit(),
            Command::QuitWithoutUpdate => self.finish_quit(),
            Command::CheckUpdates => self.check_updates(true),
            Command::RestartForUpdate => self.offer_update(true),
            Command::ConfirmUpdate if self.update_prompt.is_open() => {
                self.restart_for_update(AfterSwap::Settings);
            }
            Command::ConfirmUpdate => {}
            Command::DeferUpdate => self.update_prompt.dismiss(),
        }
    }

    fn saved(&mut self, path: &Path, title: &str, subtitle: String) {
        let copied = self.config.general.copy_to_clipboard && clipboard::copy_file(Some(self.hwnd), path);
        let subtitle = if copied { format!("{subtitle} · copied to clipboard") } else { subtitle };
        self.notify_video(title, &subtitle, path);
        files::enforce_limits(&paths::video_dir(&self.config), &self.config.storage);
    }

    fn drain_events(&mut self) {
        while let Ok(event) = self.events_rx.try_recv() {
            match event {
                Event::ReplaySaved { path, seconds } => {
                    log::info!("replay saved: {}", path.display());
                    self.saved(&path, "Replay saved", format!("Last {}", format_duration(seconds)));
                }
                Event::RecordingSaved { path, seconds } => {
                    log::info!("recording saved: {}", path.display());
                    self.saved(&path, "Recording saved", format_duration(seconds));
                }
                Event::SaveFailed(message) => self.notify(Glyph::Warning, "Couldn't save", &message),
                Event::UpdateChecked(result) => {
                    self.update_checked(result);
                    if self.shutting_down {
                        break;
                    }
                }
                Event::PipelineStale { generation } => {
                    if generation == self.pipeline_generation && self.pipeline.is_some() {
                        log::warn!("screen capture went stale, restarting it");
                        if self.recording_since.take().is_some() {
                            self.hide_badge();
                            self.notify(
                                Glyph::Warning,
                                "Recording stopped",
                                "The screen capture was lost; what was recorded is saved",
                            );
                        }
                        self.restart_pipeline("capture stale");
                        self.update_tray();
                    }
                }
                Event::BufferRecovered { path, seconds } => {
                    log::info!("replay buffer saved after an encoder change: {}", path.display());
                    self.saved(
                        &path,
                        "Replay buffer saved",
                        format!("Encoder restarted · {}", format_duration(seconds)),
                    );
                }
                Event::PipelineFailed { generation, message } => {
                    if generation == self.pipeline_generation && self.pipeline.is_some() {
                        self.pipeline_failed(message);
                    }
                }
            }
        }
        self.update_tray();
    }

    fn timer(&mut self, id: usize) {
        match id {
            TIMER_ANIMATE => {
                let animating = self.toast.as_mut().is_some_and(Overlay::animate);
                if !animating {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), TIMER_ANIMATE);
                    }
                    self.check_opengl();
                }
            }
            TIMER_BADGE => self.update_badge(),
            TIMER_RESTART => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_RESTART);
                }
                if self.pipeline.is_none() && self.buffer_enabled {
                    self.start_pipeline(Some("capture failure retry"));
                }
                self.update_tray();
            }
            TIMER_RESUME => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_RESUME);
                }
                self.wake_restart_pending = false;
                if started_after_wake(self.pipeline_started, self.woke_at) {
                    // A failure retry (or another restart) already built a capture after this wake.
                    log::info!("screen capture already restarted after this wake");
                } else if self.recording_since.is_none() {
                    self.restart_pipeline("wake or unlock");
                }
            }
            TIMER_UPDATE => {
                unsafe { SetTimer(Some(self.hwnd), TIMER_UPDATE, UPDATE_INTERVAL_MS, None) };
                self.check_updates(false);
            }
            TIMER_CLEANUP => {
                files::enforce_limits(&paths::video_dir(&self.config), &self.config.storage);
            }
            TIMER_TRIM => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_TRIM);
                }
                trim_working_set();
            }
            TIMER_WATCHDOG => {
                self.tray.ensure_registered();
                self.watchdog();
            }
            TIMER_CHECKPOINT => self.checkpoint_buffer(),
            _ => {}
        }
    }

    /// The capture thread updates a heartbeat every frame. If that stops, the encoder or the
    /// capture call is stuck and the thread's own error path will never run.
    fn watchdog(&mut self) {
        if self.restart_in_progress {
            return;
        }
        let Some(pipeline) = &self.pipeline else {
            return;
        };
        let last = pipeline.last_heartbeat_ms();
        let running_long_enough = self.pipeline_started.is_some_and(|t| t.elapsed() > safety::WATCHDOG_LIMIT);
        if !running_long_enough || !safety::watchdog_due(last, safety::now_ms(), safety::WATCHDOG_LIMIT) {
            return;
        }
        let age_s = safety::now_ms().saturating_sub(last) as f64 / 1000.0;
        log::warn!("capture watchdog: no progress for {age_s:.1}s, restarting");
        if self.recording_since.take().is_some() {
            self.hide_badge();
            self.notify(
                Glyph::Warning,
                "Recording stopped",
                "The encoder stopped responding; what was recorded is saved",
            );
        }
        self.restart_pipeline("watchdog");
        self.update_tray();
    }

    fn checkpoint_buffer(&mut self) {
        for path in files::retry_pending_checkpoints(&self.config) {
            self.notify_video("Replay recovered", "Saved before QuickReplay stopped", &path);
        }
        if self.checkpoint_blocked {
            let _ = files::publish_checkpoint(&self.config);
            self.checkpoint_blocked = files::live_checkpoint_blocked();
            if self.checkpoint_blocked {
                log::warn!("not writing a new checkpoint over the unpublished crash file");
                return;
            }
        }
        if let Some(pipeline) = &self.pipeline {
            pipeline.checkpoint(paths::checkpoint_path(), &self.checkpoint_cancel);
        }
    }

    /// A POWERBROADCAST_SETTING for GUID_CONSOLE_DISPLAY_STATE: GUID (16 bytes), data length (4),
    /// then the data. After the monitor has been off, a capture session can come back black.
    fn display_state_changed(&mut self, lparam: LPARAM) {
        let base = lparam.0 as *const u8;
        if base.is_null() {
            return;
        }
        let (guid, len, state) = unsafe {
            (
                std::ptr::read_unaligned(base as *const windows::core::GUID),
                std::ptr::read_unaligned(base.add(16) as *const u32),
                std::ptr::read_unaligned(base.add(20) as *const u32),
            )
        };
        if guid != DISPLAY_STATE_GUID || len < 4 {
            return;
        }
        match state {
            0 => {
                crate::win::set_display_on(false);
                self.display_off_since.get_or_insert_with(Instant::now);
            }
            1 => {
                crate::win::set_display_on(true);
                let was_off_long = self.display_off_since.take().is_some_and(|t| t.elapsed() >= DISPLAY_OFF_MIN);
                if was_off_long {
                    log::info!("monitor turned back on, restarting the screen capture shortly");
                    self.schedule_wake_restart();
                }
            }
            _ => {}
        }
    }

    fn quit(&mut self) {
        if apply_on_restart(self.config.general.auto_update, self.recording_since.is_some())
            && !ipc::update_running(&paths::current_exe())
            && self.restart_for_update(AfterSwap::Quit)
        {
            return;
        }
        self.finish_quit();
    }

    fn finish_quit(&mut self) {
        self.shutting_down = true;
        if let Some(shutdown) = &self.gui_shutdown {
            shutdown.signal();
        }
        if self.recording_since.take().is_some() {
            if let Some(pipeline) = &self.pipeline {
                pipeline.stop_recording();
            }
        }
        // A normal quit doesn't need the rolling checkpoint. A file we could not publish is
        // unrecovered evidence: leave it so the next start can park and retry it.
        self.checkpoint_cancel.store(true, Ordering::Relaxed);
        self.stop_pipeline();
        self.preserved = None;
        if safety::keep_blocked_checkpoint(self.checkpoint_blocked) {
            log::warn!("keeping unpublished replay checkpoint {}", paths::checkpoint_path().display());
        } else {
            let _ = std::fs::remove_file(paths::checkpoint_path());
        }
        // `static` pools are not dropped at exit. Move parked MFTs to the graveyard thread
        // and wait out its delay so a retirement still pending is released before we exit.
        crate::capture::encoder::shutdown_pooled_encoders();
        if !crate::capture::encoder::finish_pending_retirements() {
            log::warn!("some hardware encoders were still in the graveyard at quit");
        }
        unsafe { PostQuitMessage(0) };
    }

    fn handle(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        if self.shutting_down {
            return None;
        }
        match msg {
            WM_HOTKEY => {
                let id = wparam.0 as i32;
                if id == HOTKEY_RECORD {
                    self.toggle_recording();
                } else if let Some(&(_, seconds)) = self.replay_hotkeys.iter().find(|(i, _)| *i == id) {
                    self.save_replay(seconds);
                }
            }
            ipc::WM_QR_COMMAND => {
                if let Some(command) = Command::decode(wparam.0, lparam.0) {
                    self.command(command);
                }
            }
            ipc::WM_QR_STATUS => return Some(LRESULT(self.status().encode())),
            ipc::WM_QR_UPDATE_STATUS => {
                if wparam.0 != 0 {
                    self.check_updates(true);
                }
                return Some(LRESULT(self.update_status.map_or(0, |status| status as isize)));
            }
            ipc::WM_QR_UPDATE_READY => {
                let state = if self.pending_update.is_none() {
                    0
                } else if self.update_prompt.is_open() {
                    2
                } else {
                    1
                };
                return Some(LRESULT(state));
            }
            ipc::WM_QR_EVENT => self.drain_events(),
            ipc::WM_QR_TOAST_CLICK => {
                if let Some(toast) = &mut self.toast {
                    toast.hide();
                }
                match self.toast_action.take() {
                    Some(ToastAction::OpenVideo(video)) => ipc::open_gui_on(&video),
                    None => {}
                }
            }
            WM_TIMER => self.timer(wparam.0),
            WM_POWERBROADCAST if matches!(wparam.0, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) => {
                // Capture sessions often come back black or dead after sleep. Start a fresh one,
                // but only once the display has had a moment to wake up.
                self.schedule_wake_restart();
            }
            WM_POWERBROADCAST if wparam.0 == PBT_POWERSETTINGCHANGE as usize => self.display_state_changed(lparam),
            WM_WTSSESSION_CHANGE if wparam.0 == WTS_SESSION_UNLOCK => {
                // The lock screen is a separate desktop that can't be captured; start fresh after it.
                self.schedule_wake_restart();
            }
            WM_ENDSESSION if wparam.0 != 0 => self.finish_quit(),
            m if m == self.taskbar_created && m != 0 => self.tray.add(),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        unsafe {
            for (id, _) in &self.replay_hotkeys {
                let _ = UnregisterHotKey(Some(self.hwnd), *id);
            }
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_RECORD);
        }
    }
}

/// Releases pages that aren't in active use (startup allocations, driver init) so the
/// tray app's real footprint is what Task Manager shows.
fn trim_working_set() {
    use windows::Win32::System::Memory::{GetProcessHeap, HeapCompact, HEAP_FLAGS};
    use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        if let Ok(heap) = GetProcessHeap() {
            HeapCompact(heap, HEAP_FLAGS(0));
        }
        let _ = K32EmptyWorkingSet(GetCurrentProcess());
    }
}

/// Messages that can wait if they arrive while the service is busy (e.g. a menu is open).
fn can_defer(msg: u32) -> bool {
    matches!(msg, WM_HOTKEY | ipc::WM_QR_COMMAND | ipc::WM_QR_EVENT | ipc::WM_QR_TOAST_CLICK)
}

fn show_tray_menu(hwnd: HWND) {
    let Some(items) = SERVICE.with(|cell| cell.try_borrow().ok().and_then(|s| s.as_ref().map(Service::menu_items)))
    else {
        return;
    };
    // No borrow is held here: the menu runs its own message loop.
    if let Some(id) = tray::show_menu(hwnd, &items) {
        SERVICE.with(|cell| {
            if let Some(service) = cell.borrow_mut().as_mut() {
                service.menu_command(id);
            }
        });
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_TRAY {
        match lparam.0 as u32 & 0xFFFF {
            WM_LBUTTONUP => ipc::open_gui(),
            windows::Win32::UI::Shell::NIN_BALLOONUSERCLICK => ipc::open_settings(),
            WM_RBUTTONUP | WM_CONTEXTMENU => show_tray_menu(hwnd),
            _ => {}
        }
        return LRESULT(0);
    }
    let handled = SERVICE.with(|cell| match cell.try_borrow_mut() {
        Ok(mut slot) => slot.as_mut().and_then(|s| s.handle(msg, wparam, lparam)),
        Err(_) if can_defer(msg) => {
            let _ = PostMessageW(Some(hwnd), msg, wparam, lparam);
            Some(LRESULT(0))
        }
        Err(_) => None,
    });
    handled.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam))
}

fn register_class(instance: HINSTANCE, name: &str, proc: WNDPROC) {
    let class = wide(name);
    let wc = WNDCLASSW {
        lpfnWndProc: proc,
        hInstance: instance,
        lpszClassName: PCWSTR(class.as_ptr()),
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let click_through = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TRANSPARENT.0 as isize != 0;
    match msg {
        WM_NCHITTEST if click_through => return LRESULT(-1), // HTTRANSPARENT: clicks go through
        // Clicking the card must not pull focus away from a game.
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            if let Ok(cursor) = LoadCursorW(None, IDC_HAND) {
                SetCursor(Some(cursor));
            }
            return LRESULT(1);
        }
        WM_LBUTTONUP => {
            if let Some(service) = ipc::service_window() {
                let _ = PostMessageW(Some(service), ipc::WM_QR_TOAST_CLICK, WPARAM(0), LPARAM(0));
            }
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn load_config() -> Config {
    let path = paths::config_path();
    if path.exists() {
        return Config::load(&path);
    }
    let mut config = Config::default();
    // A portable copy shouldn't register itself to start with Windows unless asked.
    config.general.start_with_windows = !paths::is_portable();
    if let Err(err) = config.save(&path) {
        log::warn!("could not write {}: {err}", path.display());
    }
    config
}

pub fn run(mode: StartMode) {
    let Some(_lock) = ipc::InstanceLock::service() else {
        // Already running: starting the exe again just opens the window.
        ipc::open_gui();
        return;
    };
    let updates_enabled = !paths::is_dev_build() && !paths::is_isolated();
    let pending_update = if updates_enabled { update::pending() } else { None };
    let config = load_config();
    let mut update_failed = mode.update_failed;
    if !mode.update_failed && apply_on_restart(config.general.auto_update, false) {
        if let Some(pending) = &pending_update {
            let after = if mode.open_window || mode.open_settings || ipc::gui_running() {
                AfterSwap::Settings
            } else {
                AfterSwap::Tray
            };
            match update::start_helper(pending, after) {
                Ok(()) => return,
                Err(err) => {
                    log::error!("could not apply the pending update at startup: {err}");
                    update_failed = true;
                }
            }
        }
    }
    let gui_shutdown = match ipc::GuiShutdown::new() {
        Ok(shutdown) => Some(shutdown),
        Err(err) => {
            log::warn!("could not create the window shutdown signal: {err}");
            None
        }
    };
    crate::capture::encoder::start_graveyard();
    let _com = ComGuard::sta();
    log::info!("QuickReplay {} starting ({})", env!("CARGO_PKG_VERSION"), paths::current_exe().display());
    install::sync_autostart(config.general.start_with_windows);

    let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }.map(|m| HINSTANCE(m.0)).unwrap_or_default();
    register_class(instance, &ipc::service_class(), Some(wndproc));
    register_class(instance, overlay::CLASS, Some(overlay_proc));
    let class = wide(ipc::service_class());
    let title = wide(paths::APP_NAME);
    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
    }) else {
        log::error!("could not create the service window");
        return;
    };

    let (tx, events_rx) = channel();
    let taskbar_created = unsafe { RegisterWindowMessageW(windows::core::w!("TaskbarCreated")) };
    unsafe {
        use windows::Win32::System::Power::RegisterPowerSettingNotification;
        use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
        let handle = windows::Win32::Foundation::HANDLE(hwnd.0);
        if let Err(err) = RegisterPowerSettingNotification(handle, &DISPLAY_STATE_GUID, DEVICE_NOTIFY_WINDOW_HANDLE) {
            log::warn!("can't watch the monitor's power state: {err}");
        }
        if let Err(err) = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) {
            log::warn!("can't watch session lock/unlock: {err}");
        }
    }
    let mut tray = Tray::new(hwnd, unsafe { GetDpiForSystem() });
    tray.add();
    let updated = updates_enabled && update::updated_launch(mode.updated);
    let buffer_enabled = config.replay.enabled;
    let service = Service {
        hwnd,
        config,
        pipeline: None,
        pipeline_started: None,
        pipeline_generation: 0,
        events_rx,
        events: EventSink::new(tx, hwnd.0 as isize),
        tray,
        toast: Overlay::new(instance, true),
        toast_action: None,
        opengl_front: false,
        display_off_since: None,
        woke_at: None,
        wake_restart_pending: false,
        restart_in_progress: false,
        restart_again: false,
        failure_notified: false,
        update_status: if update_failed {
            Some(UpdateStatus::InstallFailed)
        } else if pending_update.is_some() {
            Some(UpdateStatus::Available)
        } else {
            updated.then_some(UpdateStatus::Installed)
        },
        pending_update,
        update_check: CheckRequest::default(),
        update_prompt: RestartPrompt::default(),
        badge: Overlay::new(instance, false),
        replay_hotkeys: Vec::new(),
        recording_since: None,
        buffer_enabled,
        restart_after_recording: false,
        failure: None,
        restart_delay_secs: 0,
        preserved: None,
        checkpoint_cancel: Arc::new(AtomicBool::new(false)),
        checkpoint_blocked: false,
        taskbar_created,
        gui_shutdown,
        shutting_down: false,
    };
    SERVICE.with(|cell| *cell.borrow_mut() = Some(service));
    SERVICE.with(|cell| {
        if let Some(s) = cell.borrow_mut().as_mut() {
            s.register_hotkeys();
            if s.buffer_enabled {
                s.start_pipeline(None);
            }
            s.update_tray();
            let recovered = files::recover_interrupted(&paths::video_dir(&s.config));
            if let Some((path, seconds)) = recovered.first() {
                let name = path.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let more =
                    if recovered.len() > 1 { format!(" (+{} more)", recovered.len() - 1) } else { String::new() };
                let subtitle = format!("{name} · {}{more}", format_duration(*seconds));
                s.notify_video("Recording recovered", &subtitle, path);
            }
            files::enforce_limits(&paths::video_dir(&s.config), &s.config.storage);
            unsafe { SetTimer(Some(hwnd), TIMER_CLEANUP, CLEANUP_MS, None) };
            unsafe { SetTimer(Some(hwnd), TIMER_UPDATE, FIRST_UPDATE_MS, None) };
            unsafe { SetTimer(Some(hwnd), TIMER_WATCHDOG, WATCHDOG_TICK_MS, None) };
            unsafe { SetTimer(Some(hwnd), TIMER_CHECKPOINT, CHECKPOINT_MS, None) };
            for path in files::publish_checkpoint(&s.config) {
                s.notify_video("Replay recovered", "Saved before QuickReplay stopped", &path);
            }
            s.checkpoint_blocked = files::live_checkpoint_blocked();
            if updated {
                s.notify_update(&format!("QuickReplay updated to v{}", env!("CARGO_PKG_VERSION")), "");
                install::refresh_version();
            }
            if update_failed {
                s.notify_update("Couldn't install the QuickReplay update", "Open Settings to retry.");
            } else if s.pending_update.is_some() {
                s.notify_update_ready();
            } else if updates_enabled && update::has_staged_exe() {
                // Left by a legacy build or an interrupted download. Verify it against GitHub.
                s.check_updates(false);
            }
            if mode.first_run {
                let key = s.config.replay.hotkeys.first().map(|h| (h.hotkey.to_string(), h.seconds));
                let hint = key.map_or("Running in the tray".to_string(), |(k, secs)| {
                    format!("Press {k} to save the last {secs}s")
                });
                s.notify(Glyph::Check, "QuickReplay is ready", &hint);
            }
        }
    });
    if mode.open_settings {
        ipc::open_settings();
    } else if mode.open_window {
        ipc::open_gui();
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    SERVICE.with(|cell| cell.borrow_mut().take());
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    log::info!("QuickReplay stopped");
}

#[cfg(test)]
mod tests {
    use super::started_after_wake;
    use std::time::{Duration, Instant};

    #[test]
    fn a_capture_started_after_wake_is_not_restarted_again() {
        let woke = Instant::now();
        let earlier = woke.checked_sub(Duration::from_secs(5)).unwrap();
        assert!(!started_after_wake(Some(earlier), Some(woke)));
        assert!(started_after_wake(Some(woke), Some(woke)));
        assert!(started_after_wake(Some(woke + Duration::from_secs(1)), Some(woke)));
        assert!(!started_after_wake(None, Some(woke)));
        assert!(!started_after_wake(Some(woke), None));
    }
}
