use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result};
use directories::ProjectDirs;
use gpui::{Keystroke, WindowAppearance};
use lyrune_api::{
    CdnCache, Quality, Track, UserPlaylist, UserPlaylistId, UserProfile, new_client_guid,
};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::design::ColorTheme;
use crate::runtime::RUNTIME;

pub const DEFAULT_AUDIO_CACHE_LIMIT_GB: u64 = 10;
pub const DEFAULT_IMAGE_CACHE_CAPACITY: usize = 80;
pub const DEFAULT_NAVIGATION_HISTORY_LIMIT: usize = 10;
pub const MAX_IMAGE_CACHE_CAPACITY: usize = 512;
pub const MAX_NAVIGATION_HISTORY_LIMIT: usize = 100;
pub const DEFAULT_SCALE_PERCENT: u32 = 100;
pub const MIN_SCALE_PERCENT: u32 = 50;
pub const MIN_UI_SCALE_PERCENT: u32 = 80;
pub const MAX_UI_SCALE_PERCENT: u32 = 130;
pub const MAX_LYRIC_SCALE_PERCENT: u32 = 300;
pub const DEFAULT_LYRIC_GLOW_PERCENT: u32 = 65;
pub const DEFAULT_LYRIC_BACKGROUND_BLUR_PERCENT: u32 = 15;
pub const MAX_LYRIC_BACKGROUND_BLUR_PERCENT: u32 = 20;
pub const MAX_LYRIC_TRANSITION_MS: u32 = 1000;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PersistedPlayback {
    pub account_id: u64,
    pub playlist_id: UserPlaylistId,
    pub track_mid: String,
    pub position_ms: u64,
    #[serde(default)]
    pub queue_tracks: Vec<Arc<Track>>,
    #[serde(default)]
    pub queue_modified: bool,
    #[serde(default)]
    pub queue_continuation: Option<PersistedQueueContinuation>,
    #[serde(default)]
    pub queue_shuffle_order: Option<Vec<usize>>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum PersistedQueueContinuation {
    Radar { next_page: u64, has_more: bool },
    Guess,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PersistedLibraryView {
    pub account_id: u64,
    pub playlist_id: UserPlaylistId,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LibrarySort {
    #[default]
    #[serde(alias = "type")]
    Recent,
    Name,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct LibraryPreferences {
    pub sort: LibrarySort,
    pub pinned: Vec<UserPlaylistId>,
    pub recently_played: Vec<UserPlaylistId>,
}

impl Default for LibraryPreferences {
    fn default() -> Self {
        Self {
            sort: LibrarySort::Recent,
            pinned: vec![UserPlaylistId::Liked],
            recently_played: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PersistedWindowSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

impl RepeatMode {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "循环",
            Self::All => "列表循环",
            Self::One => "单曲循环",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlayerMaterial {
    #[default]
    Solid,
    Acrylic,
    Frosted,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct PlayerSurface {
    pub material: PlayerMaterial,
    pub solid_tint: u32,
    pub acrylic_opacity: u32,
    pub frosted_opacity: u32,
    pub frosted_blur: u32,
}

impl Default for PlayerSurface {
    fn default() -> Self {
        Self {
            material: PlayerMaterial::Solid,
            solid_tint: 0,
            acrylic_opacity: 32,
            frosted_opacity: 50,
            frosted_blur: 20,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LyricPlayerBar {
    Fixed,
    Pinned,
    AutoHide,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LyricTransitionStyle {
    Reveal,
    Slide,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LyricTransitionCurve {
    Linear,
    EaseOutQuad,
    EaseOutCubic,
    EaseOutQuart,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct LyricTransition {
    pub style: LyricTransitionStyle,
    pub curve: LyricTransitionCurve,
    pub duration_ms: u32,
}

impl Default for LyricTransition {
    fn default() -> Self {
        Self {
            style: LyricTransitionStyle::Reveal,
            curve: LyricTransitionCurve::EaseOutQuart,
            duration_ms: 480,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrameRate {
    Fps30,
    Fps60,
    Fps90,
    Fps120,
    Display,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrayIconStyle {
    Light,
    Dark,
    #[default]
    Auto,
    Color,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowDecoration {
    Ssd,
    #[default]
    Csd,
}

impl WindowDecoration {
    pub const ALL: [Self; 2] = [Self::Ssd, Self::Csd];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Ssd => "window-decoration-ssd",
            Self::Csd => "window-decoration-csd",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Ssd => "SSD",
            Self::Csd => "CSD",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HomeEntry {
    #[default]
    Button,
    Logo,
}

impl HomeEntry {
    pub const ALL: [Self; 2] = [Self::Button, Self::Logo];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Button => "home-entry-button",
            Self::Logo => "home-entry-logo",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Button => "主页按钮",
            Self::Logo => "左上角 Logo",
        }
    }
}

impl TrayIconStyle {
    pub const ALL: [Self; 4] = [Self::Color, Self::Light, Self::Dark, Self::Auto];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Light => "tray-icon-light",
            Self::Dark => "tray-icon-dark",
            Self::Auto => "tray-icon-auto",
            Self::Color => "tray-icon-color",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Light => "亮色",
            Self::Dark => "暗色",
            Self::Auto => "系统",
            Self::Color => "彩色",
        }
    }

    pub const fn resolve(self, appearance: WindowAppearance) -> Self {
        match self {
            Self::Auto => match appearance {
                WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::Light,
                WindowAppearance::Light | WindowAppearance::VibrantLight => Self::Dark,
            },
            style => style,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColorThemeMode {
    Light,
    Dark,
    #[default]
    Auto,
}

impl ColorThemeMode {
    pub const ALL: [Self; 3] = [Self::Light, Self::Dark, Self::Auto];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Light => "theme-mode-light",
            Self::Dark => "theme-mode-dark",
            Self::Auto => "theme-mode-auto",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Light => "亮色",
            Self::Dark => "暗色",
            Self::Auto => "系统",
        }
    }

    pub const fn resolve(self, appearance: WindowAppearance) -> gpui_component::ThemeMode {
        match self {
            Self::Light => gpui_component::ThemeMode::Light,
            Self::Dark => gpui_component::ThemeMode::Dark,
            Self::Auto => match appearance {
                WindowAppearance::Dark | WindowAppearance::VibrantDark => {
                    gpui_component::ThemeMode::Dark
                }
                WindowAppearance::Light | WindowAppearance::VibrantLight => {
                    gpui_component::ThemeMode::Light
                }
            },
        }
    }
}

impl FrameRate {
    pub const ALL: [Self; 5] = [
        Self::Fps30,
        Self::Fps60,
        Self::Fps90,
        Self::Fps120,
        Self::Display,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Fps30 => "lyrics-fps-30",
            Self::Fps60 => "lyrics-fps-60",
            Self::Fps90 => "lyrics-fps-90",
            Self::Fps120 => "lyrics-fps-120",
            Self::Display => "lyrics-fps-display",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Fps30 => "30",
            Self::Fps60 => "60",
            Self::Fps90 => "90",
            Self::Fps120 => "120",
            Self::Display => "默认",
        }
    }

    pub const fn frame_interval(self) -> Option<Duration> {
        match self {
            Self::Fps30 => Some(Duration::from_nanos(1_000_000_000 / 30)),
            Self::Fps60 => Some(Duration::from_nanos(1_000_000_000 / 60)),
            Self::Fps90 => Some(Duration::from_nanos(1_000_000_000 / 90)),
            Self::Fps120 => Some(Duration::from_nanos(1_000_000_000 / 120)),
            Self::Display => None,
        }
    }
}

impl PersistedPlayback {
    pub fn resume_position(&self, duration_seconds: u64) -> Duration {
        let position = Duration::from_millis(self.position_ms);
        let duration = Duration::from_secs(duration_seconds);
        if duration.is_zero() || position >= duration {
            Duration::ZERO
        } else {
            position
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShortcutAction {
    NavigateBack,
    NavigateForward,
    TogglePlayback,
    SeekBackward,
    SeekForward,
    PreviousTrack,
    NextTrack,
    OpenSettings,
}

impl ShortcutAction {
    pub(crate) const ALL: [Self; 8] = [
        Self::NavigateBack,
        Self::NavigateForward,
        Self::TogglePlayback,
        Self::SeekBackward,
        Self::SeekForward,
        Self::PreviousTrack,
        Self::NextTrack,
        Self::OpenSettings,
    ];
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct Shortcuts {
    navigate_back_shortcut: Option<String>,
    navigate_forward_shortcut: Option<String>,
    toggle_playback_shortcut: Option<String>,
    seek_backward_shortcut: Option<String>,
    seek_forward_shortcut: Option<String>,
    previous_track_shortcut: Option<String>,
    next_track_shortcut: Option<String>,
    open_settings_shortcut: Option<String>,
}

impl Default for Shortcuts {
    fn default() -> Self {
        let track_modifier = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        Self {
            navigate_back_shortcut: Some("alt-left".into()),
            navigate_forward_shortcut: Some("alt-right".into()),
            toggle_playback_shortcut: Some("space".into()),
            seek_backward_shortcut: Some("left".into()),
            seek_forward_shortcut: Some("right".into()),
            previous_track_shortcut: Some(format!("{track_modifier}-left")),
            next_track_shortcut: Some(format!("{track_modifier}-right")),
            open_settings_shortcut: Some("ctrl-,".into()),
        }
    }
}

impl Shortcuts {
    pub(crate) fn binding(&self, action: ShortcutAction) -> Option<&str> {
        match action {
            ShortcutAction::NavigateBack => &self.navigate_back_shortcut,
            ShortcutAction::NavigateForward => &self.navigate_forward_shortcut,
            ShortcutAction::TogglePlayback => &self.toggle_playback_shortcut,
            ShortcutAction::SeekBackward => &self.seek_backward_shortcut,
            ShortcutAction::SeekForward => &self.seek_forward_shortcut,
            ShortcutAction::PreviousTrack => &self.previous_track_shortcut,
            ShortcutAction::NextTrack => &self.next_track_shortcut,
            ShortcutAction::OpenSettings => &self.open_settings_shortcut,
        }
        .as_deref()
    }

    pub(crate) fn set_binding(&mut self, action: ShortcutAction, binding: Option<String>) {
        *match action {
            ShortcutAction::NavigateBack => &mut self.navigate_back_shortcut,
            ShortcutAction::NavigateForward => &mut self.navigate_forward_shortcut,
            ShortcutAction::TogglePlayback => &mut self.toggle_playback_shortcut,
            ShortcutAction::SeekBackward => &mut self.seek_backward_shortcut,
            ShortcutAction::SeekForward => &mut self.seek_forward_shortcut,
            ShortcutAction::PreviousTrack => &mut self.previous_track_shortcut,
            ShortcutAction::NextTrack => &mut self.next_track_shortcut,
            ShortcutAction::OpenSettings => &mut self.open_settings_shortcut,
        } = binding;
    }

    fn normalize(&mut self) {
        let defaults = Self::default();
        let mut used = Vec::new();
        for action in ShortcutAction::ALL {
            let Some(binding) = self.binding(action) else {
                continue;
            };
            let binding = parse_shortcut(binding)
                .filter(|binding| !used.contains(binding))
                .or_else(|| {
                    defaults
                        .binding(action)
                        .map(str::to_owned)
                        .filter(|key| !used.contains(key))
                });
            used.extend(binding.iter().cloned());
            self.set_binding(action, binding);
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct UiFontScale {
    pub title: u32,
    pub body: u32,
    pub small: u32,
}

impl Default for UiFontScale {
    fn default() -> Self {
        Self {
            title: DEFAULT_SCALE_PERCENT,
            body: DEFAULT_SCALE_PERCENT,
            small: DEFAULT_SCALE_PERCENT,
        }
    }
}

impl UiFontScale {
    pub fn normalized(self) -> Self {
        let clamp = |value: u32| value.clamp(MIN_UI_SCALE_PERCENT, MAX_UI_SCALE_PERCENT);
        Self {
            title: clamp(self.title),
            body: clamp(self.body),
            small: clamp(self.small),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(test, derive(PartialEq))]
#[serde(default)]
pub struct AppSettings {
    pub client_guid: String,
    pub volume: f32,
    pub last_nonzero_volume: f32,
    pub color_theme_mode: ColorThemeMode,
    pub light_color_theme: ColorTheme,
    pub dark_color_theme: ColorTheme,
    #[serde(default, rename = "color_theme", skip_serializing)]
    legacy_color_theme: Option<ColorTheme>,
    pub tray_icon_style: TrayIconStyle,
    pub window_decoration: WindowDecoration,
    pub home_entry: HomeEntry,
    pub ui_font_families: Vec<String>,
    pub monospace_font_families: Vec<String>,
    pub lyric_font_families: Vec<String>,
    pub ui_font_scale: UiFontScale,
    pub lyric_font_scale: u32,
    pub lyric_line_spacing: u32,
    pub lyric_glow_percent: u32,
    pub lyric_background_blur_percent: u32,
    pub lyric_player_bar: LyricPlayerBar,
    pub lyric_player_duration_ms: u32,
    pub lyric_player_surface: PlayerSurface,
    #[serde(rename = "translucent_lyric_player", skip_serializing)]
    legacy_translucent_player: bool,
    pub lyric_transition: LyricTransition,
    pub audio_cache_limit_gb: u64,
    pub image_cache_capacity: usize,
    pub navigation_history_limit: usize,
    #[serde(flatten)]
    pub(crate) shortcuts: Shortcuts,
    pub playback_quality: Quality,
    pub sync_playback_history: bool,
    pub shuffle: bool,
    pub repeat_mode: RepeatMode,
    #[serde(alias = "lyric_frame_rate")]
    pub lyric_highlight_frame_rate: FrameRate,
    pub lyric_scroll_frame_rate: FrameRate,
    pub progress_frame_rate: FrameRate,
    pub last_library_view: Option<PersistedLibraryView>,
    pub library_preferences: BTreeMap<u64, LibraryPreferences>,
    pub current_playback: Option<PersistedPlayback>,
    #[serde(skip_serializing_if = "Option::is_none")]
    playback_revision: Option<u64>,
    pub window_size: Option<PersistedWindowSize>,
    pub sidebar_width: Option<u32>,
    pub check_updates_on_startup: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            client_guid: String::new(),
            volume: 1.,
            last_nonzero_volume: 1.,
            color_theme_mode: ColorThemeMode::default(),
            light_color_theme: ColorTheme::RosePineDawn,
            dark_color_theme: ColorTheme::RosePineMoon,
            legacy_color_theme: None,
            playback_revision: None,
            tray_icon_style: TrayIconStyle::default(),
            window_decoration: WindowDecoration::default(),
            home_entry: HomeEntry::default(),
            ui_font_families: default_ui_font_families(),
            monospace_font_families: default_monospace_font_families(),
            lyric_font_families: default_lyric_font_families(),
            ui_font_scale: UiFontScale::default(),
            lyric_font_scale: DEFAULT_SCALE_PERCENT,
            lyric_line_spacing: DEFAULT_SCALE_PERCENT,
            lyric_glow_percent: DEFAULT_LYRIC_GLOW_PERCENT,
            lyric_background_blur_percent: DEFAULT_LYRIC_BACKGROUND_BLUR_PERCENT,
            lyric_player_bar: LyricPlayerBar::Fixed,
            lyric_player_duration_ms: 100,
            lyric_player_surface: PlayerSurface::default(),
            legacy_translucent_player: false,
            lyric_transition: LyricTransition::default(),
            audio_cache_limit_gb: DEFAULT_AUDIO_CACHE_LIMIT_GB,
            image_cache_capacity: DEFAULT_IMAGE_CACHE_CAPACITY,
            navigation_history_limit: DEFAULT_NAVIGATION_HISTORY_LIMIT,
            shortcuts: Shortcuts::default(),
            playback_quality: Quality::default(),
            sync_playback_history: true,
            shuffle: false,
            repeat_mode: RepeatMode::Off,
            lyric_highlight_frame_rate: FrameRate::Display,
            lyric_scroll_frame_rate: FrameRate::Display,
            progress_frame_rate: FrameRate::Fps30,
            last_library_view: None,
            library_preferences: BTreeMap::new(),
            current_playback: None,
            window_size: None,
            sidebar_width: None,
            check_updates_on_startup: true,
        }
    }
}

impl AppSettings {
    fn normalized(mut self) -> Self {
        if let Some(theme) = self.legacy_color_theme.take() {
            self.light_color_theme = theme;
            self.dark_color_theme = theme;
        }
        self.volume = normalized_volume(self.volume, 1.);
        self.last_nonzero_volume = normalized_volume(self.last_nonzero_volume, 1.).max(0.01);
        self.ui_font_families =
            normalize_font_families(self.ui_font_families, default_ui_font_families());
        self.monospace_font_families = normalize_font_families(
            self.monospace_font_families,
            default_monospace_font_families(),
        );
        self.lyric_font_families =
            normalize_font_families(self.lyric_font_families, default_lyric_font_families());
        self.ui_font_scale = self.ui_font_scale.normalized();
        self.lyric_font_scale = self
            .lyric_font_scale
            .clamp(MIN_SCALE_PERCENT, MAX_LYRIC_SCALE_PERCENT);
        self.lyric_line_spacing = self
            .lyric_line_spacing
            .clamp(MIN_SCALE_PERCENT, MAX_LYRIC_SCALE_PERCENT);
        let surface = &mut self.lyric_player_surface;
        if std::mem::take(&mut self.legacy_translucent_player) {
            surface.material = PlayerMaterial::Frosted;
        }
        surface.solid_tint = surface.solid_tint.min(100);
        surface.acrylic_opacity = surface.acrylic_opacity.min(100);
        surface.frosted_opacity = surface.frosted_opacity.min(100);
        surface.frosted_blur = surface
            .frosted_blur
            .clamp(1, MAX_LYRIC_BACKGROUND_BLUR_PERCENT);
        self.lyric_glow_percent = self.lyric_glow_percent.min(100);
        self.lyric_background_blur_percent = self
            .lyric_background_blur_percent
            .clamp(1, MAX_LYRIC_BACKGROUND_BLUR_PERCENT);
        self.lyric_player_duration_ms = self.lyric_player_duration_ms.min(MAX_LYRIC_TRANSITION_MS);
        self.lyric_transition.duration_ms = self
            .lyric_transition
            .duration_ms
            .min(MAX_LYRIC_TRANSITION_MS);
        self.audio_cache_limit_gb = self.audio_cache_limit_gb.max(1);
        self.image_cache_capacity = self.image_cache_capacity.clamp(1, MAX_IMAGE_CACHE_CAPACITY);
        self.navigation_history_limit = self
            .navigation_history_limit
            .clamp(1, MAX_NAVIGATION_HISTORY_LIMIT);
        self.shortcuts.normalize();
        if self.current_playback.as_ref().is_some_and(|playback| {
            playback.track_mid.trim().is_empty()
                || playback.queue_tracks.is_empty()
                || !playback
                    .queue_tracks
                    .iter()
                    .any(|track| track.mid == playback.track_mid)
        }) {
            self.current_playback = None;
        }
        self
    }

    pub fn active_color_theme(&self, appearance: WindowAppearance) -> ColorTheme {
        match self.color_theme_mode.resolve(appearance) {
            gpui_component::ThemeMode::Light => self.light_color_theme,
            gpui_component::ThemeMode::Dark => self.dark_color_theme,
        }
    }
}

pub(crate) fn default_ui_font_families() -> Vec<String> {
    vec![".SystemUIFont".to_owned()]
}

/// 将可录制的单次按键转换为 GPUI 快捷键的规范格式。
pub(crate) fn parse_shortcut(value: &str) -> Option<String> {
    let value = value.trim();
    let os = if cfg!(target_os = "macos") {
        gpui::OperatingSystem::Mac
    } else if cfg!(target_os = "windows") {
        gpui::OperatingSystem::Windows
    } else {
        gpui::OperatingSystem::Linux
    };
    let key = Keystroke::parse_with_os(value, os).ok()?;
    if key.key_char.is_some() {
        return None;
    }
    if key.key == "-" && value != "-" {
        let modifiers = value.strip_suffix("--")?.to_ascii_lowercase();
        if !modifiers.split('-').all(|modifier| {
            matches!(
                modifier,
                "ctrl" | "alt" | "shift" | "cmd" | "super" | "win" | "fn" | "secondary"
            )
        }) {
            return None;
        }
    }
    let supported = matches!(key.key.as_bytes(), [byte] if byte.is_ascii_graphic())
        || matches!(
            key.key.as_str(),
            "escape"
                | "enter"
                | "space"
                | "tab"
                | "backspace"
                | "delete"
                | "insert"
                | "left"
                | "right"
                | "up"
                | "down"
                | "home"
                | "end"
                | "pageup"
                | "pagedown"
        )
        || key.key.strip_prefix('f').is_some_and(|suffix| {
            suffix
                .parse::<u8>()
                .is_ok_and(|n| (1..=24).contains(&n) && n.to_string() == suffix)
        });
    supported.then(|| key.unparse(os))
}

pub(crate) fn default_monospace_font_families() -> Vec<String> {
    let family = if cfg!(target_os = "macos") {
        "Menlo"
    } else if cfg!(target_os = "windows") {
        "Consolas"
    } else {
        "DejaVu Sans Mono"
    };
    vec![family.to_owned()]
}

pub(crate) fn default_lyric_font_families() -> Vec<String> {
    vec![".SystemUIFont".to_owned()]
}

pub(crate) fn parse_font_families(value: &str) -> Vec<String> {
    normalize_font_families(
        value
            .split([',', '，'])
            .map(str::trim)
            .filter(|family| !family.is_empty())
            .map(str::to_owned)
            .collect(),
        Vec::new(),
    )
}

fn normalize_font_families(families: Vec<String>, defaults: Vec<String>) -> Vec<String> {
    let mut normalized = Vec::with_capacity(families.len());
    for family in families {
        let family = family.trim();
        if !family.is_empty()
            && !normalized
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(family))
        {
            normalized.push(family.to_owned());
        }
    }
    if normalized.is_empty() {
        defaults
    } else {
        normalized
    }
}

pub struct SettingsStore;

#[derive(Serialize, Deserialize)]
struct PlaybackProgress {
    revision: u64,
    position_ms: u64,
}

enum SettingsWrite {
    Snapshot(Box<AppSettings>),
    Position(u64),
}

pub struct SettingsWriter {
    sender: mpsc::UnboundedSender<SettingsWrite>,
    has_snapshot: Arc<AtomicBool>,
    task: JoinHandle<()>,
}

impl SettingsWriter {
    pub fn new() -> Result<Self> {
        Ok(Self::start(settings_path()?))
    }

    fn start(path: PathBuf) -> Self {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let has_snapshot = Arc::new(AtomicBool::new(false));
        let committed = has_snapshot.clone();
        let task = RUNTIME.spawn(async move {
            let mut revision = None;
            while let Some(write) = receiver.recv().await {
                let path = path.clone();
                // 只有成功落盘的完整快照才能接收后续进度；失败时下次提交重试完整快照。
                revision = tokio::task::spawn_blocking(move || match write {
                    SettingsWrite::Snapshot(mut settings) => {
                        let id = settings.current_playback.as_ref().map(|_| rand::random());
                        settings.playback_revision = id;
                        SettingsStore::save_to(&path, *settings).ok().and(id)
                    }
                    SettingsWrite::Position(position_ms) => {
                        let progress = PlaybackProgress {
                            revision: revision?,
                            position_ms,
                        };
                        let bytes = serde_json::to_vec(&progress).ok()?;
                        SettingsStore::replace(&path.with_extension("position.json"), &bytes)
                            .ok()?;
                        revision
                    }
                })
                .await
                .unwrap_or_default();
                committed.store(revision.is_some(), Ordering::Release);
            }
        });
        Self {
            sender,
            has_snapshot,
            task,
        }
    }

    pub fn save(&self, settings: &AppSettings) {
        let _ = self
            .sender
            .send(SettingsWrite::Snapshot(Box::new(settings.clone())));
    }

    pub fn save_position(&self, settings: &AppSettings) {
        if self.has_snapshot.load(Ordering::Acquire)
            && let Some(playback) = &settings.current_playback
        {
            let _ = self
                .sender
                .send(SettingsWrite::Position(playback.position_ms));
        } else {
            self.save(settings);
        }
    }

    // 仅用于应用退出；关闭唯一发送端后，任务会排空队列再结束。
    pub fn finish(self) {
        drop(self.sender);
        let _ = RUNTIME.block_on(self.task);
    }
}

impl SettingsStore {
    pub fn load() -> Result<AppSettings> {
        Self::load_from(&settings_path()?)
    }

    fn load_from(path: &Path) -> Result<AppSettings> {
        let mut settings = match fs::read_to_string(path) {
            Ok(serialized) => {
                serde_json::from_str::<AppSettings>(&serialized).context("应用设置格式无效")?
            }
            Err(error) if error.kind() == ErrorKind::NotFound => AppSettings::default(),
            Err(error) => return Err(error).context("无法读取应用设置"),
        };
        if let Some(revision) = settings.playback_revision.take()
            && let Some(playback) = &mut settings.current_playback
            && let Ok(bytes) = fs::read(path.with_extension("position.json"))
            && let Ok(progress) = serde_json::from_slice::<PlaybackProgress>(&bytes)
            && progress.revision == revision
        {
            playback.position_ms = progress.position_ms;
        }
        if settings.client_guid.trim().is_empty() {
            settings.client_guid = new_client_guid();
            Self::save_to(path, settings.clone())?;
        }
        Ok(settings.normalized())
    }

    fn save_to(path: &Path, settings: AppSettings) -> Result<()> {
        let parent = path.parent().context("应用设置路径缺少父目录")?;
        fs::create_dir_all(parent).context("无法创建应用设置目录")?;
        let serialized =
            serde_json::to_vec_pretty(&settings.normalized()).context("无法序列化应用设置")?;
        Self::replace(path, &serialized)
    }

    fn replace(path: &Path, serialized: &[u8]) -> Result<()> {
        // 单一写入者使用同目录临时文件；中断时保留旧配置，下次保存覆盖残留临时文件。
        let temporary_path = path.with_extension("json.tmp");
        let mut temporary =
            fs::File::create(&temporary_path).context("无法创建应用设置临时文件")?;
        temporary
            .write_all(serialized)
            .context("无法写入应用设置临时文件")?;
        drop(temporary);
        fs::rename(&temporary_path, path).context("无法替换应用设置")?;
        Ok(())
    }
}

pub struct CdnCacheStore;

impl CdnCacheStore {
    pub fn load() -> Result<CdnCache> {
        Self::load_from(&cdn_cache_path()?)
    }

    pub fn save(cache: &CdnCache) -> Result<()> {
        Self::save_to(&cdn_cache_path()?, cache)
    }

    fn load_from(path: &Path) -> Result<CdnCache> {
        let serialized = match fs::read_to_string(path) {
            Ok(serialized) => serialized,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(CdnCache::default()),
            Err(error) => return Err(error).context("无法读取 CDN 缓存"),
        };
        serde_json::from_str(&serialized).context("CDN 缓存格式无效")
    }

    fn save_to(path: &Path, cache: &CdnCache) -> Result<()> {
        let parent = path.parent().context("CDN 缓存路径缺少父目录")?;
        fs::create_dir_all(parent).context("无法创建 CDN 缓存目录")?;
        let serialized = serde_json::to_vec_pretty(cache).context("无法序列化 CDN 缓存")?;
        fs::write(path, serialized).context("无法保存 CDN 缓存")
    }
}

#[derive(Debug, Default)]
pub struct LibraryCache {
    directories: Vec<CachedLibraryDirectory>,
}

#[derive(Debug)]
struct CachedLibraryDirectory {
    account_id: u64,
    fetched_at_secs: u64,
    profile: UserProfile,
    playlists: Vec<UserPlaylist>,
}

impl LibraryCache {
    pub fn invalidate_directory(&mut self, account_id: u64) {
        self.directories
            .retain(|directory| directory.account_id != account_id);
    }

    pub fn update_liked_track_count(&mut self, account_id: u64, liked: bool) {
        if let Some(directory) = self
            .directories
            .iter_mut()
            .find(|directory| directory.account_id == account_id)
            && let Some(playlist) = directory
                .playlists
                .iter_mut()
                .find(|playlist| playlist.id == UserPlaylistId::Liked)
        {
            playlist.track_count = if liked {
                playlist.track_count.saturating_add(1)
            } else {
                playlist.track_count.saturating_sub(1)
            };
        }
    }

    pub fn fresh_directory(
        &self,
        account_id: u64,
        now_secs: u64,
        ttl: Duration,
    ) -> Option<(UserProfile, Vec<UserPlaylist>)> {
        self.directories
            .iter()
            .find(|directory| {
                directory.account_id == account_id
                    && is_fresh(directory.fetched_at_secs, now_secs, ttl)
            })
            .map(|directory| (directory.profile.clone(), directory.playlists.clone()))
    }

    pub fn replace_directory(
        &mut self,
        account_id: u64,
        profile: UserProfile,
        playlists: Vec<UserPlaylist>,
        fetched_at_secs: u64,
    ) {
        if let Some(directory) = self
            .directories
            .iter_mut()
            .find(|directory| directory.account_id == account_id)
        {
            *directory = CachedLibraryDirectory {
                account_id,
                fetched_at_secs,
                profile,
                playlists,
            };
        } else {
            self.directories.push(CachedLibraryDirectory {
                account_id,
                fetched_at_secs,
                profile,
                playlists,
            });
        }
    }
}

fn settings_path() -> Result<PathBuf> {
    ProjectDirs::from("dev", "lyrune", "Lyrune")
        .map(|dirs| dirs.config_dir().join("settings.json"))
        .context("无法确定应用设置目录")
}

fn cdn_cache_path() -> Result<PathBuf> {
    ProjectDirs::from("dev", "lyrune", "Lyrune")
        .map(|dirs| dirs.cache_dir().join("cdn.json"))
        .context("无法确定 CDN 缓存目录")
}

fn is_fresh(fetched_at_secs: u64, now_secs: u64, ttl: Duration) -> bool {
    now_secs.saturating_sub(fetched_at_secs) < ttl.as_secs()
}

fn normalized_volume(value: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0., 1.)
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 测试线程名形如 `settings::tests::用例`，其中 `::` 在 Windows 上不是合法目录字符。
    fn test_directory(prefix: &str) -> PathBuf {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed").replace("::", "-");
        std::env::temp_dir().join(format!("{prefix}-{}-{name}", std::process::id()))
    }

    fn track(mid: &str) -> Track {
        Track {
            song_id: None,
            singer_id: None,
            song_type: 0,
            mid: mid.to_owned(),
            media_mid: None,
            standard_size_bytes: None,
            high_size_bytes: None,
            lossless_size_bytes: None,
            hi_res_size_bytes: None,
            atmos_stereo_size_bytes: None,
            atmos_surround_size_bytes: None,
            master_size_bytes: None,
            title: mid.to_owned(),
            artists: String::new(),
            artist_details: Vec::new(),
            album: String::new(),
            album_mid: String::new(),
            cover_url: None,
            duration_seconds: 180,
        }
    }

    #[test]
    fn migrate_player_surface() {
        let settings = serde_json::from_str::<AppSettings>(r#"{"translucent_lyric_player":true}"#)
            .unwrap()
            .normalized();
        assert_eq!(
            settings.lyric_player_surface.material,
            PlayerMaterial::Frosted
        );
        let saved = serde_json::to_string(&settings).unwrap();
        assert!(!saved.contains("translucent_lyric_player"));
        assert_eq!(
            serde_json::from_str::<AppSettings>(&saved)
                .unwrap()
                .lyric_player_surface,
            settings.lyric_player_surface
        );
    }

    #[test]
    fn missing_settings_fields_use_defaults() {
        let settings: AppSettings = serde_json::from_str("{}").expect("deserialize defaults");
        assert_eq!(settings.shortcuts, Shortcuts::default());
        assert_eq!(settings.volume, 1.);
        assert_eq!(settings.last_nonzero_volume, 1.);
        assert_eq!(settings.color_theme_mode, ColorThemeMode::Auto);
        assert_eq!(settings.light_color_theme, ColorTheme::RosePineDawn);
        assert_eq!(settings.dark_color_theme, ColorTheme::RosePineMoon);
        assert_eq!(settings.tray_icon_style, TrayIconStyle::Auto);
        assert_eq!(settings.window_decoration, WindowDecoration::Csd);
        assert_eq!(settings.ui_font_families, [".SystemUIFont"]);
        assert_eq!(
            settings.monospace_font_families,
            default_monospace_font_families()
        );
        assert_eq!(settings.lyric_font_families, [".SystemUIFont"]);
        assert_eq!(settings.ui_font_scale, UiFontScale::default());
        assert_eq!(settings.lyric_font_scale, DEFAULT_SCALE_PERCENT);
        assert_eq!(settings.lyric_line_spacing, DEFAULT_SCALE_PERCENT);
        assert_eq!(settings.lyric_player_bar, LyricPlayerBar::Fixed);
        assert_eq!(settings.lyric_player_duration_ms, 100);
        assert_eq!(settings.lyric_player_surface, PlayerSurface::default());
        assert_eq!(settings.lyric_glow_percent, 65);
        assert_eq!(settings.lyric_background_blur_percent, 15);
        assert_eq!(
            settings.lyric_transition,
            LyricTransition {
                style: LyricTransitionStyle::Reveal,
                curve: LyricTransitionCurve::EaseOutQuart,
                duration_ms: 480,
            }
        );
        assert_eq!(settings.audio_cache_limit_gb, DEFAULT_AUDIO_CACHE_LIMIT_GB);
        assert_eq!(settings.image_cache_capacity, 80);
        assert_eq!(
            settings.navigation_history_limit,
            DEFAULT_NAVIGATION_HISTORY_LIMIT
        );
        assert_eq!(settings.playback_quality, Quality::Standard);
        assert!(settings.sync_playback_history);
        assert!(!settings.shuffle);
        assert_eq!(settings.repeat_mode, RepeatMode::Off);
        assert_eq!(settings.lyric_highlight_frame_rate, FrameRate::Display);
        assert_eq!(settings.lyric_scroll_frame_rate, FrameRate::Display);
        assert_eq!(settings.progress_frame_rate, FrameRate::Fps30);
        assert_eq!(settings.last_library_view, None);
        assert_eq!(settings.current_playback, None);
        assert_eq!(settings.window_size, None);
        assert_eq!(settings.sidebar_width, None);
    }

    #[test]
    fn theme_mode_resolves_against_window_appearance() {
        assert_eq!(
            ColorThemeMode::Auto.resolve(WindowAppearance::Light),
            gpui_component::ThemeMode::Light
        );
        assert_eq!(
            ColorThemeMode::Auto.resolve(WindowAppearance::Dark),
            gpui_component::ThemeMode::Dark
        );
        assert_eq!(
            ColorThemeMode::Light.resolve(WindowAppearance::Dark),
            gpui_component::ThemeMode::Light
        );
    }

    #[test]
    fn legacy_color_theme_is_migrated_to_both_theme_modes() {
        let settings = serde_json::from_str::<AppSettings>(r#"{"color_theme":"ayu-dark"}"#)
            .expect("deserialize legacy theme")
            .normalized();
        assert_eq!(settings.color_theme_mode, ColorThemeMode::Auto);
        assert_eq!(settings.dark_color_theme, ColorTheme::AyuDark);
        assert_eq!(settings.light_color_theme, ColorTheme::AyuDark);
    }

    #[test]
    fn tray_auto_uses_the_inverse_of_the_active_theme() {
        assert_eq!(
            TrayIconStyle::Auto.resolve(WindowAppearance::Light),
            TrayIconStyle::Dark
        );
        assert_eq!(
            TrayIconStyle::Auto.resolve(WindowAppearance::Dark),
            TrayIconStyle::Light
        );
    }

    #[test]
    fn theme_mode_does_not_restrict_theme_choices() {
        let settings = AppSettings {
            color_theme_mode: ColorThemeMode::Light,
            light_color_theme: ColorTheme::AyuDark,
            dark_color_theme: ColorTheme::RosePineDawn,
            ..Default::default()
        };
        assert_eq!(
            settings.active_color_theme(WindowAppearance::Dark),
            ColorTheme::AyuDark
        );
    }

    #[test]
    fn font_family_input_is_trimmed_and_deduplicated_in_order() {
        assert_eq!(
            parse_font_families(" Inter, Noto Sans CJK SC，inter, , Noto Color Emoji "),
            ["Inter", "Noto Sans CJK SC", "Noto Color Emoji"]
        );
    }

    #[test]
    fn persisted_volumes_are_clamped() {
        let settings = AppSettings {
            client_guid: String::new(),
            volume: 2.,
            last_nonzero_volume: -1.,
            color_theme_mode: ColorThemeMode::Dark,
            light_color_theme: ColorTheme::RosePineDawn,
            dark_color_theme: ColorTheme::CatppuccinMocha,
            legacy_color_theme: None,
            playback_revision: None,
            tray_icon_style: TrayIconStyle::Light,
            window_decoration: WindowDecoration::Csd,
            home_entry: HomeEntry::Button,
            ui_font_families: default_ui_font_families(),
            monospace_font_families: default_monospace_font_families(),
            lyric_font_families: default_lyric_font_families(),
            ui_font_scale: UiFontScale {
                title: 0,
                body: 110,
                small: 1000,
            },
            lyric_font_scale: 1000,
            lyric_line_spacing: 0,
            lyric_glow_percent: 150,
            lyric_background_blur_percent: 0,
            lyric_player_bar: LyricPlayerBar::Pinned,
            lyric_player_duration_ms: u32::MAX,
            lyric_player_surface: PlayerSurface {
                material: PlayerMaterial::Acrylic,
                acrylic_opacity: 42,
                ..PlayerSurface::default()
            },
            legacy_translucent_player: false,
            lyric_transition: LyricTransition {
                duration_ms: u32::MAX,
                ..LyricTransition::default()
            },
            audio_cache_limit_gb: 0,
            image_cache_capacity: 0,
            navigation_history_limit: usize::MAX,
            shortcuts: Shortcuts {
                navigate_back_shortcut: Some("alt-left-up".into()),
                navigate_forward_shortcut: Some("Alt-Right".into()),
                ..Shortcuts::default()
            },
            playback_quality: Quality::High,
            sync_playback_history: false,
            shuffle: false,
            repeat_mode: RepeatMode::Off,
            lyric_highlight_frame_rate: FrameRate::Fps30,
            lyric_scroll_frame_rate: FrameRate::Display,
            progress_frame_rate: FrameRate::Fps60,
            last_library_view: None,
            library_preferences: BTreeMap::new(),
            current_playback: None,
            window_size: None,
            sidebar_width: None,
            check_updates_on_startup: true,
        }
        .normalized();
        assert_eq!(settings.volume, 1.);
        assert_eq!(settings.last_nonzero_volume, 0.01);
        assert_eq!(
            settings.ui_font_scale,
            UiFontScale {
                title: MIN_UI_SCALE_PERCENT,
                body: 110,
                small: MAX_UI_SCALE_PERCENT,
            }
        );
        assert_eq!(settings.lyric_font_scale, MAX_LYRIC_SCALE_PERCENT);
        assert_eq!(settings.lyric_line_spacing, MIN_SCALE_PERCENT);
        assert_eq!(settings.lyric_glow_percent, 100);
        assert_eq!(settings.lyric_background_blur_percent, 1);
        assert_eq!(settings.lyric_player_duration_ms, MAX_LYRIC_TRANSITION_MS);
        assert_eq!(
            settings.lyric_transition.duration_ms,
            MAX_LYRIC_TRANSITION_MS
        );
        assert_eq!(settings.audio_cache_limit_gb, 1);
        assert_eq!(settings.image_cache_capacity, 1);
        assert_eq!(
            settings.navigation_history_limit,
            MAX_NAVIGATION_HISTORY_LIMIT
        );
        assert_eq!(settings.shortcuts, Shortcuts::default());
    }

    #[test]
    fn test_shortcut_key_names() {
        for invalid in [
            "",
            "alt+left",
            "ctrl-lefft",
            "ctrl-",
            "bogus--",
            "a b",
            "a->b",
            "f01",
        ] {
            assert_eq!(parse_shortcut(invalid), None, "{invalid:?}");
        }
        for (input, canonical) in [
            (" Alt-Left ", "alt-left"),
            ("Ctrl-[", "ctrl-["),
            ("Ctrl--", "ctrl--"),
            ("F12", "f12"),
        ] {
            assert_eq!(parse_shortcut(input).as_deref(), Some(canonical));
        }
    }

    #[test]
    fn test_shortcut_defaults_preserve_existing_navigation() {
        let settings: AppSettings = serde_json::from_str(
            r#"{"navigate_back_shortcut":"space","navigate_forward_shortcut":" SPACE "}"#,
        )
        .unwrap();
        let shortcuts = settings.normalized().shortcuts;
        assert_eq!(
            shortcuts.binding(ShortcutAction::NavigateBack),
            Some("space")
        );
        assert_eq!(
            shortcuts.binding(ShortcutAction::NavigateForward),
            Some("alt-right")
        );
        assert_eq!(shortcuts.binding(ShortcutAction::TogglePlayback), None);
        assert_eq!(
            shortcuts.binding(ShortcutAction::SeekForward),
            Some("right")
        );
    }

    #[test]
    fn test_library_preferences_migration() {
        let settings: LibraryPreferences =
            serde_json::from_str(r#"{"sort":"type","filter":"albums","recent":["Liked"]}"#)
                .unwrap();
        assert_eq!(settings.sort, LibrarySort::Recent);
        assert!(
            serde_json::to_value(&settings)
                .unwrap()
                .get("filter")
                .is_none()
        );
        assert!(settings.recently_played.is_empty());
    }

    #[test]
    fn test_legacy_background_settings() {
        let settings: AppSettings = serde_json::from_str(
            r#"{"lyric_tint_percent": 0, "lyric_background_contrast_lc": 60, "lyric_background_blur_percent": 12, "lyric_line_spacing": 80}"#,
        )
        .unwrap();
        assert_eq!(settings.lyric_glow_percent, DEFAULT_LYRIC_GLOW_PERCENT);
        assert_eq!(settings.lyric_background_blur_percent, 12);
        assert_eq!(settings.lyric_line_spacing, 80);
    }

    #[test]
    fn settings_round_trip_through_disk() {
        let directory = test_directory("lyrune-settings-test");
        let path = directory.join("settings.json");
        let expected = AppSettings {
            client_guid: "installation-guid".to_owned(),
            volume: 0.37,
            last_nonzero_volume: 0.64,
            color_theme_mode: ColorThemeMode::Auto,
            light_color_theme: ColorTheme::KanagawaWave,
            dark_color_theme: ColorTheme::EverforestDark,
            legacy_color_theme: None,
            playback_revision: None,
            tray_icon_style: TrayIconStyle::Dark,
            window_decoration: WindowDecoration::Ssd,
            home_entry: HomeEntry::Logo,
            ui_font_families: vec!["Inter".to_owned(), "Noto Sans CJK SC".to_owned()],
            monospace_font_families: vec!["JetBrains Mono".to_owned()],
            lyric_font_families: vec!["LXGW WenKai".to_owned(), "Noto Sans JP".to_owned()],
            ui_font_scale: UiFontScale {
                title: 90,
                body: 110,
                small: 125,
            },
            lyric_font_scale: 150,
            lyric_line_spacing: 80,
            lyric_glow_percent: 50,
            lyric_background_blur_percent: 12,
            lyric_player_bar: LyricPlayerBar::AutoHide,
            lyric_player_duration_ms: 175,
            lyric_player_surface: PlayerSurface {
                material: PlayerMaterial::Acrylic,
                acrylic_opacity: 42,
                ..PlayerSurface::default()
            },
            legacy_translucent_player: false,
            lyric_transition: LyricTransition {
                style: LyricTransitionStyle::Slide,
                curve: LyricTransitionCurve::Linear,
                duration_ms: 0,
            },
            audio_cache_limit_gb: 24,
            image_cache_capacity: 72,
            navigation_history_limit: 16,
            shortcuts: Shortcuts {
                navigate_back_shortcut: Some("escape".into()),
                navigate_forward_shortcut: Some("ctrl-]".into()),
                toggle_playback_shortcut: Some("ctrl-space".into()),
                seek_backward_shortcut: None,
                seek_forward_shortcut: Some("shift-right".into()),
                previous_track_shortcut: Some("shift-left".into()),
                next_track_shortcut: Some("ctrl-;".into()),
                open_settings_shortcut: Some("alt-,".into()),
            },
            playback_quality: Quality::HiRes,
            sync_playback_history: false,
            shuffle: true,
            repeat_mode: RepeatMode::All,
            lyric_highlight_frame_rate: FrameRate::Fps120,
            lyric_scroll_frame_rate: FrameRate::Display,
            progress_frame_rate: FrameRate::Fps90,
            last_library_view: Some(PersistedLibraryView {
                account_id: 10001,
                playlist_id: UserPlaylistId::Created { tid: 84, dir_id: 0 },
            }),
            library_preferences: BTreeMap::from([(
                10001,
                LibraryPreferences {
                    sort: LibrarySort::Name,
                    pinned: vec![
                        UserPlaylistId::Artist {
                            mid: "artist".into(),
                        },
                        UserPlaylistId::Liked,
                    ],
                    recently_played: vec![UserPlaylistId::Album {
                        mid: "album".into(),
                    }],
                },
            )]),
            current_playback: Some(PersistedPlayback {
                account_id: 10001,
                playlist_id: UserPlaylistId::Recommendation {
                    kind: lyrune_api::RecommendationKind::Radar,
                },
                track_mid: "restored-track".to_owned(),
                position_ms: 92_345,
                queue_tracks: vec![Arc::new(track("restored-track"))],
                queue_modified: true,
                queue_continuation: Some(PersistedQueueContinuation::Radar {
                    next_page: 4,
                    has_more: true,
                }),
                queue_shuffle_order: None,
            }),
            window_size: Some(PersistedWindowSize {
                width: 1440,
                height: 900,
            }),
            sidebar_width: Some(296),
            check_updates_on_startup: true,
        };

        SettingsStore::save_to(&path, expected.clone()).expect("save settings");
        let restored = SettingsStore::load_from(&path).expect("load settings");

        assert_eq!(restored, expected);
        fs::remove_dir_all(directory).expect("remove test settings directory");
    }

    #[test]
    fn test_client_guid_persisted() -> Result<()> {
        let directory = std::env::temp_dir().join(format!("lyrune-guid-{}", std::process::id()));
        let path = directory.join("settings.json");
        let first = SettingsStore::load_from(&path)?;
        assert!(!first.client_guid.is_empty());
        assert_eq!(
            SettingsStore::load_from(&path)?.client_guid,
            first.client_guid
        );
        fs::write(&path, r#"{"volume":0.37}"#)?;
        let migrated = SettingsStore::load_from(&path)?;
        assert!(!migrated.client_guid.is_empty());
        assert_eq!(migrated.volume, 0.37);
        assert_eq!(
            SettingsStore::load_from(&path)?.client_guid,
            migrated.client_guid
        );
        fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn test_atomic_settings_save() -> Result<()> {
        use std::io::Read as _;

        let directory = test_directory("lyrune-settings-test");
        let path = directory.join("settings.json");
        let temporary_path = path.with_extension("json.tmp");
        let mut settings = AppSettings::default();
        SettingsStore::save_to(&path, settings.clone())?;
        let original = fs::read(&path)?;
        let mut original_file = fs::File::open(&path)?;

        // 模拟写到一半后退出；启动只读取已提交的配置。
        fs::write(&temporary_path, b"{\"volume\":")?;
        assert_eq!(SettingsStore::load_from(&path)?.volume, settings.volume);
        settings.volume = 0.37;
        SettingsStore::save_to(&path, settings.clone())?;
        assert_eq!(SettingsStore::load_from(&path)?.volume, settings.volume);
        assert!(!temporary_path.exists());

        // 已打开的旧文件内容不变，确认保存替换了文件而非截断重写。
        let mut previous = Vec::new();
        original_file.read_to_end(&mut previous)?;
        assert_eq!(previous, original);
        drop(original_file);
        fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn test_failed_settings_save_preserves_config() -> Result<()> {
        let directory = test_directory("lyrune-settings-test");
        let path = directory.join("settings.json");
        let mut settings = AppSettings::default();
        SettingsStore::save_to(&path, settings.clone())?;
        let original = fs::read(&path)?;

        fs::create_dir(path.with_extension("json.tmp"))?;
        settings.volume = 0.37;
        assert!(SettingsStore::save_to(&path, settings).is_err());
        assert_eq!(fs::read(&path)?, original);
        fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn test_progress_checkpoint() -> Result<()> {
        let directory = test_directory("lyrune-progress");
        let path = directory.join("settings.json");
        let settings = AppSettings {
            client_guid: "installation-guid".into(),
            current_playback: Some(PersistedPlayback {
                account_id: 123,
                playlist_id: UserPlaylistId::Liked,
                track_mid: "song".into(),
                position_ms: 100,
                queue_tracks: vec![Arc::new(track("song"))],
                queue_modified: false,
                queue_continuation: None,
                queue_shuffle_order: None,
            }),
            ..Default::default()
        };
        let writer = SettingsWriter::start(path.clone());
        writer.save_position(&settings);
        writer.sender.send(SettingsWrite::Position(5100))?;
        writer.finish();
        let disk: AppSettings = serde_json::from_slice(&fs::read(&path)?)?;
        assert_eq!(disk.current_playback.unwrap().position_ms, 100);
        assert!(fs::metadata(path.with_extension("position.json"))?.len() < 100);
        let restored = SettingsStore::load_from(&path)?.current_playback.unwrap();
        assert_eq!(restored.position_ms, 5100);
        assert_eq!(restored.queue_tracks[0].mid, "song");

        let writer = SettingsWriter::start(path.clone());
        writer.save(&settings);
        writer.finish();
        let restarted = SettingsStore::load_from(&path)?.current_playback.unwrap();
        assert_eq!(restarted.position_ms, 100);
        fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn test_settings_writer_drains_on_shutdown() -> Result<()> {
        let directory = test_directory("lyrune-settings-test");
        let path = directory.join("settings.json");
        let writer = SettingsWriter::start(path.clone());
        let queued_track = Arc::new(track("track-mid"));
        let mut settings = AppSettings {
            current_playback: Some(PersistedPlayback {
                account_id: 10001,
                playlist_id: UserPlaylistId::Liked,
                track_mid: "track-mid".to_owned(),
                position_ms: 0,
                queue_tracks: vec![queued_track; 128],
                queue_modified: false,
                queue_continuation: None,
                queue_shuffle_order: Some((0..128).rev().collect()),
            }),
            ..Default::default()
        };
        for position in 1..=8 {
            settings.current_playback.as_mut().unwrap().position_ms = position * 5000;
            writer.save(&settings);
        }
        settings.current_playback = None;
        settings.volume = 0.37;
        settings.image_cache_capacity = 0;
        writer.save(&settings);
        settings.volume = 0.99;

        writer.finish();
        let restored = SettingsStore::load_from(&path)?;
        assert_eq!(restored.current_playback, None);
        assert_eq!(restored.volume, 0.37);
        assert_eq!(restored.image_cache_capacity, 1);
        assert!(!path.with_extension("json.tmp").exists());
        fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn lyric_frame_rates_map_to_expected_intervals() {
        assert_eq!(
            FrameRate::Fps30.frame_interval(),
            Some(Duration::from_nanos(1_000_000_000 / 30))
        );
        assert_eq!(
            FrameRate::Fps60.frame_interval(),
            Some(Duration::from_nanos(1_000_000_000 / 60))
        );
        assert_eq!(
            FrameRate::Fps90.frame_interval(),
            Some(Duration::from_nanos(1_000_000_000 / 90))
        );
        assert_eq!(
            FrameRate::Fps120.frame_interval(),
            Some(Duration::from_nanos(1_000_000_000 / 120))
        );
        assert_eq!(FrameRate::Display.frame_interval(), None);
    }

    #[test]
    fn legacy_lyric_frame_rate_becomes_the_highlight_rate() {
        let settings = serde_json::from_value::<AppSettings>(serde_json::json!({
            "lyric_frame_rate": "fps120"
        }))
        .expect("deserialize legacy lyric frame rate");

        assert_eq!(settings.lyric_highlight_frame_rate, FrameRate::Fps120);
        assert_eq!(settings.lyric_scroll_frame_rate, FrameRate::Display);
        assert_eq!(settings.progress_frame_rate, FrameRate::Fps30);
    }

    #[test]
    fn playback_resume_position_preserves_progress_but_not_eof() {
        let mut playback = PersistedPlayback {
            account_id: 10001,
            playlist_id: UserPlaylistId::Liked,
            track_mid: "track-mid".to_owned(),
            position_ms: 92_345,
            queue_tracks: vec![Arc::new(track("track-mid"))],
            queue_modified: false,
            queue_continuation: None,
            queue_shuffle_order: None,
        };
        assert_eq!(playback.resume_position(180), Duration::from_millis(92_345));

        playback.position_ms = 180_000;
        assert_eq!(playback.resume_position(180), Duration::ZERO);
        playback.position_ms = 200_000;
        assert_eq!(playback.resume_position(180), Duration::ZERO);
    }

    #[test]
    fn persisted_playback_defaults_old_queues_to_unmodified() {
        let playback: PersistedPlayback = serde_json::from_value(serde_json::json!({
            "account_id": 10001,
            "playlist_id": UserPlaylistId::Liked,
            "track_mid": "track-mid",
            "position_ms": 1234,
            "queue_tracks": [track("track-mid")]
        }))
        .expect("deserialize playback without queue_modified");

        assert!(!playback.queue_modified);
        assert!(playback.queue_shuffle_order.is_none());
    }

    #[test]
    fn playback_from_before_queue_persistence_is_discarded() {
        let settings = serde_json::from_value::<AppSettings>(serde_json::json!({
            "current_playback": {
                "account_id": 10001,
                "playlist_id": UserPlaylistId::Liked,
                "track_mid": "track-mid",
                "position_ms": 1234
            }
        }))
        .expect("deserialize old playback settings")
        .normalized();

        assert_eq!(settings.current_playback, None);
    }

    #[test]
    fn cdn_cache_round_trips_through_disk() {
        let directory = test_directory("lyrune-cdn-cache-test");
        let path = directory.join("cdn.json");
        let expected = CdnCache::default();

        CdnCacheStore::save_to(&path, &expected).expect("save CDN cache");
        let restored = CdnCacheStore::load_from(&path).expect("load CDN cache");

        assert_eq!(restored, expected);
        fs::remove_dir_all(directory).expect("remove test CDN cache directory");
    }

    #[test]
    fn library_directory_uses_ttl_and_tracks_liked_count_changes() {
        let mut cache = LibraryCache::default();
        let profile = UserProfile {
            id: "10001".to_owned(),
            nickname: "tester".to_owned(),
            avatar_url: None,
        };
        let mut liked = UserPlaylist::liked();
        liked.track_count = 2;
        cache.replace_directory(10001, profile, vec![liked], 100);
        assert!(
            cache
                .fresh_directory(10001, 399, Duration::from_secs(300))
                .is_some()
        );
        assert!(
            cache
                .fresh_directory(10001, 400, Duration::from_secs(300))
                .is_none()
        );

        cache.update_liked_track_count(10001, true);
        assert_eq!(cache.directories[0].playlists[0].track_count, 3);
        cache.update_liked_track_count(10001, false);
        assert_eq!(cache.directories[0].playlists[0].track_count, 2);
    }
}
