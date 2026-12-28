//! User settings, stored as `config.toml` in the data folder.
//! Every field has a default so old or hand-edited files always load.

use crate::hotkey::Hotkey;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const VK_R: u16 = 0x52;
const VK_S: u16 = 0x53;
/// Ctrl+Alt+S / Ctrl+Alt+R: memorable and free by default (NVIDIA's overlay already owns Alt+F9/F10).
const fn ctrl_alt(vk: u16) -> Hotkey {
    Hotkey { ctrl: true, alt: true, shift: false, win: false, vk }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub general: General,
    pub replay: Replay,
    pub recording: Recording,
    pub video: Video,
    pub audio: Audio,
    pub notifications: Notifications,
    pub storage: Storage,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    pub start_with_windows: bool,
    /// Where videos are saved; empty means the default folder.
    pub video_dir: Option<PathBuf>,
    /// Put every saved replay/recording on the clipboard as a file, ready to paste.
    pub copy_to_clipboard: bool,
    /// Name files after the app in the foreground, e.g. "VALORANT 2026-10-14 21-03-55.mp4".
    pub name_after_app: bool,
    /// Download and install new versions from GitHub on its own.
    pub auto_update: bool,
    /// Start again if the process is killed by a crash.
    pub restart_on_crash: bool,
    /// Write the replay buffer to a "Recovered replay" file when QuickReplay crashes or the
    /// capture has to start over with a different format. Off: that buffer is simply dropped.
    pub recover_replays: bool,
    /// Open the window maximized instead of centered.
    pub open_maximized: bool,
    /// One folder per game or app inside the video folder.
    pub organize_by_app: bool,
}

impl Default for General {
    fn default() -> Self {
        Self {
            start_with_windows: true,
            video_dir: None,
            copy_to_clipboard: false,
            name_after_app: true,
            auto_update: true,
            restart_on_crash: true,
            recover_replays: false,
            open_maximized: false,
            organize_by_app: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayHotkey {
    pub hotkey: Hotkey,
    pub seconds: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Replay {
    /// Keep the last moments in memory so they can be saved at any time.
    pub enabled: bool,
    /// One shortcut per replay length; the buffer keeps as much as the longest one needs.
    pub hotkeys: Vec<ReplayHotkey>,
}

impl Default for Replay {
    fn default() -> Self {
        Self { enabled: true, hotkeys: vec![ReplayHotkey { hotkey: ctrl_alt(VK_S), seconds: 30 }] }
    }
}

impl Replay {
    pub const MIN_SECONDS: u32 = 5;
    pub const MAX_SECONDS: u32 = 20 * 60;

    /// How much the in-memory buffer has to hold.
    pub fn buffer_seconds(&self) -> u32 {
        self.hotkeys.iter().map(|h| h.seconds).max().unwrap_or(30).clamp(Self::MIN_SECONDS, Self::MAX_SECONDS)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Corner {
    TopLeft,
    TopCenter,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Corner; 5] =
        [Corner::TopLeft, Corner::TopCenter, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight];

    pub fn label(self) -> &'static str {
        match self {
            Corner::TopLeft => "Top left",
            Corner::TopCenter => "Top center",
            Corner::TopRight => "Top right",
            Corner::BottomLeft => "Bottom left",
            Corner::BottomRight => "Bottom right",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Recording {
    /// Starts and stops a normal recording.
    pub hotkey: Option<Hotkey>,
    /// Small "REC" badge on screen while recording.
    pub show_indicator: bool,
    pub indicator_position: Corner,
    /// Keep the badge out of the recorded video (it stays visible on screen).
    pub hide_indicator_from_capture: bool,
}

impl Default for Recording {
    fn default() -> Self {
        Self {
            hotkey: Some(ctrl_alt(VK_R)),
            show_indicator: true,
            indicator_position: Corner::TopLeft,
            hide_indicator_from_capture: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    H264,
    Hevc,
}

impl Codec {
    pub fn label(self) -> &'static str {
        match self {
            Codec::H264 => "H.264 (plays everywhere)",
            Codec::Hevc => "HEVC (smaller files)",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Resolution {
    Native,
    #[serde(rename = "1440p")]
    P1440,
    #[serde(rename = "1080p")]
    P1080,
    #[serde(rename = "720p")]
    P720,
    #[serde(rename = "480p")]
    P480,
}

impl Resolution {
    pub const ALL: [Resolution; 5] =
        [Resolution::Native, Resolution::P1440, Resolution::P1080, Resolution::P720, Resolution::P480];

    pub fn max_height(self) -> Option<u32> {
        match self {
            Resolution::Native => None,
            Resolution::P1440 => Some(1440),
            Resolution::P1080 => Some(1080),
            Resolution::P720 => Some(720),
            Resolution::P480 => Some(480),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Resolution::Native => "Native",
            Resolution::P1440 => "1440p",
            Resolution::P1080 => "1080p",
            Resolution::P720 => "720p",
            Resolution::P480 => "480p",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    Low,
    Medium,
    High,
    Maximum,
    Custom,
}

impl Quality {
    pub const ALL: [Quality; 5] = [Quality::Low, Quality::Medium, Quality::High, Quality::Maximum, Quality::Custom];

    pub fn label(self) -> &'static str {
        match self {
            Quality::Low => "Low (smallest files)",
            Quality::Medium => "Medium",
            Quality::High => "High",
            Quality::Maximum => "Maximum (best, larger files)",
            Quality::Custom => "Custom bitrate",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Video {
    /// Monitor device name like `\\.\DISPLAY2`; empty means the primary monitor.
    pub monitor: String,
    pub resolution: Resolution,
    pub fps: u32,
    pub codec: Codec,
    pub quality: Quality,
    pub custom_bitrate_kbps: u32,
    pub capture_cursor: bool,
    /// Opt-in GPU saver: games and fullscreen video keep the full frame rate, everything else is
    /// capped at 30 fps. Off by default (desktop apps get the full frame rate too).
    pub full_rate_only_fullscreen: bool,
}

impl Default for Video {
    fn default() -> Self {
        Self {
            monitor: String::new(),
            resolution: Resolution::P1080,
            fps: 60,
            codec: Codec::H264,
            quality: Quality::Medium,
            custom_bitrate_kbps: 15_000,
            capture_cursor: true,
            full_rate_only_fullscreen: false,
        }
    }
}

/// H.264 hardware encoders top out at 4096 pixels per side.
const H264_MAX_SIDE: u32 = 4096;

impl Video {
    /// Maximum always requests HEVC, regardless of the stored format preference.
    pub fn encoding_codec(&self) -> Codec {
        if self.quality == Quality::Maximum {
            Codec::Hevc
        } else {
            self.codec
        }
    }

    /// Encoded size for a monitor: scaled down to the chosen height (never up), even dimensions.
    pub fn output_size(&self, src_w: u32, src_h: u32) -> (u32, u32) {
        let mut scale = match self.resolution.max_height() {
            Some(max) if src_h > max => f64::from(max) / f64::from(src_h),
            _ => 1.0,
        };
        if self.encoding_codec() == Codec::H264 {
            let longest = f64::from(src_w.max(src_h)) * scale;
            if longest > f64::from(H264_MAX_SIDE) {
                scale *= f64::from(H264_MAX_SIDE) / longest;
            }
        }
        let w = ((f64::from(src_w) * scale).round() as u32).max(2) & !1;
        let h = ((f64::from(src_h) * scale).round() as u32).max(2) & !1;
        (w, h)
    }

    pub const FPS_CHOICES: [u32; 5] = [30, 60, 90, 120, 144];

    /// Target bitrate with constant bits per pixel per frame, up to the bitrate limits.
    pub fn bitrate_kbps(&self, width: u32, height: u32) -> u32 {
        let bpp = match self.quality {
            Quality::Low => 0.08,
            Quality::Medium => 0.16,
            Quality::High => 0.32,
            Quality::Maximum => 0.48,
            Quality::Custom => return self.custom_bitrate_kbps.clamp(500, 150_000),
        };
        let pixel_rate = f64::from(width) * f64::from(height) * f64::from(self.fps);
        let codec_factor =
            if self.encoding_codec() == Codec::Hevc && self.quality != Quality::Maximum { 0.65 } else { 1.0 };
        (bpp * pixel_rate * codec_factor / 1000.0).clamp(1_000.0, 150_000.0) as u32
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Audio {
    /// Master switch: off records silent video with no audio track at all.
    pub enabled: bool,
    pub system: bool,
    /// Percent, 0..=200.
    pub system_volume: u32,
    pub microphone: bool,
    pub microphone_volume: u32,
    pub bitrate_kbps: u32,
    #[serde(flatten)]
    pub devices: AudioDevices,
}

/// Endpoint IDs are stable across renames. An unset ID follows the Windows default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioDevices {
    pub system_device_id: Option<String>,
    pub microphone_device_id: Option<String>,
}

impl Default for Audio {
    fn default() -> Self {
        Self {
            enabled: true,
            system: true,
            system_volume: 100,
            microphone: false,
            microphone_volume: 100,
            bitrate_kbps: 160,
            devices: AudioDevices::default(),
        }
    }
}

impl Audio {
    pub const BITRATES: [u32; 4] = [96, 128, 160, 192];

    pub fn is_active(&self) -> bool {
        self.enabled && (self.system || self.microphone)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Notifications {
    pub enabled: bool,
    pub position: Corner,
    pub duration_ms: u32,
    pub sound: bool,
    /// Keep notifications out of recordings and replays.
    pub hide_from_capture: bool,
    /// Place notifications and the REC badge at the real screen edge, over the taskbar,
    /// instead of stopping above it.
    pub over_taskbar: bool,
    /// Accent color as `#RRGGBB`.
    pub accent: String,
}

impl Default for Notifications {
    fn default() -> Self {
        Self {
            enabled: true,
            position: Corner::TopRight,
            duration_ms: 2500,
            sound: false,
            hide_from_capture: true,
            over_taskbar: false,
            accent: "#FF4D5E".into(),
        }
    }
}

impl Notifications {
    pub fn accent_rgb(&self) -> [u8; 3] {
        parse_hex_color(&self.accent).unwrap_or([0xFF, 0x4D, 0x5E])
    }
}

pub fn parse_hex_color(text: &str) -> Option<[u8; 3]> {
    let hex = text.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    Some([(value >> 16) as u8, (value >> 8) as u8, value as u8])
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Storage {
    /// Delete videos older than this many days; 0 keeps them forever.
    pub delete_after_days: u32,
    /// Delete the oldest videos when the folder grows past this size; 0 means no limit.
    pub max_folder_gb: u32,
}

impl Config {
    pub fn load(path: &Path) -> Config {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|err| {
                // Keep the broken file so a hand-edit typo doesn't silently lose every setting.
                let backup = path.with_extension("toml.bak");
                let _ = std::fs::copy(path, &backup);
                log::warn!("config.toml is invalid ({err}); using defaults, old file kept as {}", backup.display());
                Config::default()
            }),
            Err(_) => Config::default(),
        }
    }

    /// Writes atomically (temp file + rename) so a crash never leaves a half-written config.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let text = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        crate::persist::write_atomic(path, text.as_bytes())
    }

    /// True when a change needs the capture pipeline to restart.
    pub fn capture_differs(&self, other: &Config) -> bool {
        // Endpoint changes are applied in place by the audio thread.
        let audio = Audio { devices: other.audio.devices.clone(), ..self.audio.clone() };
        self.video != other.video || audio != other.audio || self.replay.enabled != other.replay.enabled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_round_trips_through_toml() {
        let config = Config::default();
        let text = toml::to_string_pretty(&config).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(config, back);
    }

    #[test]
    fn partial_file_fills_defaults() {
        let config: Config = toml::from_str("[video]\nfps = 30\n").unwrap();
        assert_eq!(config.video.fps, 30);
        assert_eq!(config.replay, Replay::default());
        assert!(config.general.restart_on_crash);
        assert!(!config.general.recover_replays, "recovery files are opt-in");
    }

    #[test]
    fn legacy_audio_config_follows_windows_defaults() {
        let config: Config = toml::from_str("[audio]\nsystem = true\nmicrophone = true\n").unwrap();
        assert_eq!(config.audio.devices, AudioDevices::default());
        assert!(config.audio.microphone);
    }

    #[test]
    fn audio_endpoint_ids_round_trip_without_restarting_capture() {
        let default = Config::default();
        let mut config = default.clone();
        config.audio.devices = AudioDevices {
            system_device_id: Some("{0.0.0.00000000}.{render-id}".into()),
            microphone_device_id: Some("{0.0.1.00000000}.{capture-id}".into()),
        };
        let text = toml::to_string_pretty(&config).unwrap();
        let restored: Config = toml::from_str(&text).unwrap();
        assert_eq!(restored, config);
        assert!(!default.capture_differs(&restored));
        config.audio.bitrate_kbps = 192;
        assert!(default.capture_differs(&config));
    }

    #[test]
    fn buffer_covers_longest_hotkey() {
        let mut replay = Replay::default();
        replay.hotkeys.push(ReplayHotkey { hotkey: Hotkey::alt(0x7A), seconds: 120 });
        assert_eq!(replay.buffer_seconds(), 120);
    }

    #[test]
    fn bitrate_scales_with_resolution() {
        let video = Video::default();
        for (width, height) in [(1280, 720), (1920, 1080), (2560, 1440)] {
            let expected = 0.16 * f64::from(width) * f64::from(height) * 60.0 / 1000.0;
            assert!((f64::from(video.bitrate_kbps(width, height)) - expected).abs() < 1.0);
        }
        assert!(video.bitrate_kbps(2560, 1440) < 40_000);
    }

    #[test]
    fn bitrate_preserves_bpp_across_fps_and_presets() {
        for (quality, bpp) in [(Quality::Low, 0.08), (Quality::Medium, 0.16), (Quality::High, 0.32)] {
            for fps in [30, 60, 144] {
                let video = Video { quality, fps, codec: Codec::H264, ..Video::default() };
                let expected = bpp * 1920.0 * 1080.0 * f64::from(fps) / 1000.0;
                assert!((f64::from(video.bitrate_kbps(1920, 1080)) - expected).abs() < 1.0);
            }
        }
        let mut video = Video { quality: Quality::High, fps: 144, ..Video::default() };
        let h264 = video.bitrate_kbps(1920, 1080);
        assert!((85_000..=110_000).contains(&h264));
        video.codec = Codec::Hevc;
        assert!((f64::from(video.bitrate_kbps(1920, 1080)) - f64::from(h264) * 0.65).abs() < 1.0);
        assert_eq!(video.bitrate_kbps(7680, 4320), 150_000);
        assert_eq!(video.bitrate_kbps(2, 2), 1_000);
        video.quality = Quality::Custom;
        video.custom_bitrate_kbps = 1;
        assert_eq!(video.bitrate_kbps(1920, 1080), 500);
        video.custom_bitrate_kbps = 200_000;
        assert_eq!(video.bitrate_kbps(1920, 1080), 150_000);
    }

    #[test]
    fn maximum_spends_bits_and_overrides_codec() {
        let mut video = Video { quality: Quality::Maximum, fps: 144, ..Video::default() };
        let target = video.bitrate_kbps(1920, 1080);
        assert!((143_000..=144_000).contains(&target));
        assert_eq!(target, 143_327);
        assert_eq!(video.encoding_codec(), Codec::Hevc);
        video.codec = Codec::Hevc;
        assert_eq!(video.bitrate_kbps(1920, 1080), target);
        assert_eq!(serde_json::to_string(&Quality::Maximum).unwrap(), "\"maximum\"");
        assert_eq!(serde_json::from_str::<Quality>("\"maximum\"").unwrap(), Quality::Maximum);
    }

    #[test]
    fn output_size_scales_down_only() {
        let mut video = Video { resolution: Resolution::P1080, ..Video::default() };
        assert_eq!(video.output_size(2560, 1440), (1920, 1080));
        assert_eq!(video.output_size(1280, 720), (1280, 720));
        video.codec = Codec::Hevc;
        assert_eq!(video.output_size(3440, 1440), (2580, 1080));
        video.resolution = Resolution::Native;
        assert_eq!(video.output_size(5120, 1440), (5120, 1440));
        video.codec = Codec::H264;
        let (w, h) = video.output_size(5120, 1440);
        assert!(w <= 4096 && w % 2 == 0 && h % 2 == 0);
    }

    #[test]
    fn parses_hex_colors() {
        assert_eq!(parse_hex_color("#ff4d5e"), Some([0xFF, 0x4D, 0x5E]));
        assert_eq!(parse_hex_color("nope"), None);
    }
}
