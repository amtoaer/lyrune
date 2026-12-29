//! 设置页面及偏好的即时生效；序列化格式、默认值和磁盘保存由 crate::settings 管理。

mod visuals;

use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState, MaskPattern, NumberInput, NumberInputEvent},
    kbd::Kbd,
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    slider::{Slider, SliderEvent, SliderState},
    switch::Switch,
    tab::{Tab, TabBar},
    v_flex,
};
use lyrune_api::Quality;
use lyrune_audio::audio_cache_limit_bytes;

use super::preferences::Preferences;
use super::{
    LyruneView, bind_shortcuts, home_content_width, page_horizontal_padding, page_top_padding,
    section_header,
};
use crate::design::{self, ButtonLabel as _, ColorTheme, TEXT_BASE, TEXT_SM, TEXT_XS, text_scale};
use crate::icons::{MediaIcon, tinted_media_icon};
use crate::settings::{
    AppSettings, ColorThemeMode, FrameRate, HomeEntry, LyricPlayerBar, LyricTransition,
    LyricTransitionCurve, LyricTransitionStyle, MAX_IMAGE_CACHE_CAPACITY,
    MAX_LYRIC_BACKGROUND_BLUR_PERCENT, MAX_LYRIC_SCALE_PERCENT, MAX_LYRIC_TRANSITION_MS,
    MAX_NAVIGATION_HISTORY_LIMIT, MAX_UI_SCALE_PERCENT, MIN_SCALE_PERCENT, MIN_UI_SCALE_PERCENT,
    PlayerMaterial, PlayerSurface, ShortcutAction, Shortcuts, TrayIconStyle, UiFontScale,
    WindowDecoration, default_lyric_font_families, default_monospace_font_families,
    default_ui_font_families, parse_font_families, parse_shortcut,
};

struct SettingsInputs {
    ui_font: Entity<InputState>,
    monospace_font: Entity<InputState>,
    lyric_font: Entity<InputState>,
    audio_cache_limit: Entity<InputState>,
    image_cache_capacity: Entity<InputState>,
    navigation_history_limit: Entity<InputState>,
    title_scale: Entity<InputState>,
    body_scale: Entity<InputState>,
    small_scale: Entity<InputState>,
    lyric_font_scale: Entity<InputState>,
    lyric_line_spacing: Entity<InputState>,
    lyric_glow: Entity<InputState>,
    lyric_background_blur: Entity<InputState>,
    lyric_transition_duration: Entity<InputState>,
    lyric_player_duration: Entity<InputState>,
    solid_tint: Entity<SliderState>,
    acrylic_opacity: Entity<SliderState>,
    frosted_opacity: Entity<SliderState>,
    frosted_blur: Entity<SliderState>,
}

impl SettingsInputs {
    fn new(settings: &AppSettings, window: &mut Window, cx: &mut App) -> Self {
        let ui_font_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(settings.ui_font_families.join(", "))
                .placeholder("例如：Inter, Noto Sans CJK SC")
        });
        let monospace_font_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(settings.monospace_font_families.join(", "))
                .placeholder("例如：JetBrains Mono, Noto Sans Mono")
        });
        let lyric_font_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(settings.lyric_font_families.join(", "))
                .placeholder("例如：LXGW WenKai, Noto Sans CJK JP")
        });
        let audio_cache_limit_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(settings.audio_cache_limit_gb.to_string())
                .mask_pattern(MaskPattern::Number {
                    separator: None,
                    fraction: None,
                })
                .validate(|value, _| value.parse::<u64>().is_ok_and(|value| value > 0))
                .min(1.)
        });
        let image_cache_capacity_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(settings.image_cache_capacity.to_string())
                .mask_pattern(MaskPattern::Number {
                    separator: None,
                    fraction: None,
                })
                .validate(|value, _| value.parse::<usize>().is_ok_and(|value| value > 0))
                .min(1.)
        });
        let navigation_history_limit_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(settings.navigation_history_limit.to_string())
                .mask_pattern(MaskPattern::Number {
                    separator: None,
                    fraction: None,
                })
                .validate(|value, _| value.parse::<usize>().is_ok_and(|value| value > 0))
                .min(1.)
        });
        let scale_input = |value: u32, window: &mut Window, cx: &mut App| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value.to_string())
                    .mask_pattern(MaskPattern::Number {
                        separator: None,
                        fraction: None,
                    })
                    .validate(|value, _| value.parse::<u32>().is_ok())
                    .min(MIN_SCALE_PERCENT as f64)
            })
        };
        let lyric_font_scale_input = scale_input(settings.lyric_font_scale, window, cx);
        let lyric_line_spacing_input = scale_input(settings.lyric_line_spacing, window, cx);
        let mut bounded_input = |value: u32, min: u32, max: u32| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value.to_string())
                    .mask_pattern(MaskPattern::Number {
                        separator: None,
                        fraction: None,
                    })
                    .validate(|value, _| value.parse::<u32>().is_ok())
                    .min(f64::from(min))
                    .max(f64::from(max))
            })
        };
        let mut ui_scale_input =
            |value| bounded_input(value, MIN_UI_SCALE_PERCENT, MAX_UI_SCALE_PERCENT);
        let surface = settings.lyric_player_surface;
        let slider = |value: u32, min: u32, max: u32, cx: &mut App| {
            cx.new(|_| {
                SliderState::new()
                    .min(min as f32)
                    .max(max as f32)
                    .step(1.)
                    .default_value(value as f32)
            })
        };
        Self {
            ui_font: ui_font_input,
            monospace_font: monospace_font_input,
            lyric_font: lyric_font_input,
            audio_cache_limit: audio_cache_limit_input,
            image_cache_capacity: image_cache_capacity_input,
            navigation_history_limit: navigation_history_limit_input,
            title_scale: ui_scale_input(settings.ui_font_scale.title),
            body_scale: ui_scale_input(settings.ui_font_scale.body),
            small_scale: ui_scale_input(settings.ui_font_scale.small),
            lyric_font_scale: lyric_font_scale_input,
            lyric_line_spacing: lyric_line_spacing_input,
            lyric_glow: bounded_input(settings.lyric_glow_percent, 0, 100),
            lyric_background_blur: bounded_input(
                settings.lyric_background_blur_percent,
                1,
                MAX_LYRIC_BACKGROUND_BLUR_PERCENT,
            ),
            lyric_player_duration: bounded_input(
                settings.lyric_player_duration_ms,
                0,
                MAX_LYRIC_TRANSITION_MS,
            ),
            lyric_transition_duration: bounded_input(
                settings.lyric_transition.duration_ms,
                0,
                MAX_LYRIC_TRANSITION_MS,
            ),
            solid_tint: slider(surface.solid_tint, 0, 100, cx),
            acrylic_opacity: slider(surface.acrylic_opacity, 0, 100, cx),
            frosted_opacity: slider(surface.frosted_opacity, 0, 100, cx),
            frosted_blur: slider(
                surface.frosted_blur,
                1,
                MAX_LYRIC_BACKGROUND_BLUR_PERCENT,
                cx,
            ),
        }
    }

    fn set_fonts(
        &self,
        ui: &[String],
        monospace: &[String],
        lyrics: &[String],
        window: &mut Window,
        cx: &mut App,
    ) {
        for (input, families) in [
            (&self.ui_font, ui),
            (&self.monospace_font, monospace),
            (&self.lyric_font, lyrics),
        ] {
            input.update(cx, |input, cx| {
                input.set_value(families.join(", "), window, cx)
            });
        }
    }
}

#[derive(Clone)]
pub(super) enum SettingsAction {
    ColorTheme {
        theme: ColorTheme,
        light: bool,
    },
    ThemeMode(ColorThemeMode),
    TrayIcon(TrayIconStyle),
    HomeEntry(HomeEntry),
    CheckOnStartup(bool),
    WindowDecoration(WindowDecoration),
    Quality(Quality),
    SyncPlaybackHistory(bool),
    ProgressRate(FrameRate),
    HighlightRate(FrameRate),
    ScrollRate(FrameRate),
    LyricPlayerBar(LyricPlayerBar),
    PlayerSurface(PlayerSurface),
    LyricPlayerDuration(u32),
    LyricTransition(LyricTransition),
    AudioCacheLimit(u64),
    ImageCacheCapacity(usize),
    HistoryLimit(usize),
    Shortcuts(Shortcuts),
    UiFontScale(UiFontScale),
    Scale {
        lyric: u32,
        spacing: u32,
    },
    LyricBackground {
        glow_percent: u32,
        blur_percent: u32,
    },
    Fonts {
        ui: Vec<String>,
        monospace: Vec<String>,
        lyrics: Vec<String>,
    },
    CheckUpdates,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsTab {
    Appearance,
    Playback,
    Lyrics,
    Performance,
    Other,
}

impl SettingsTab {
    const ALL: [Self; 5] = [
        Self::Appearance,
        Self::Playback,
        Self::Lyrics,
        Self::Performance,
        Self::Other,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Appearance => "外观",
            Self::Playback => "播放",
            Self::Lyrics => "歌词",
            Self::Performance => "性能",
            Self::Other => "其他",
        }
    }
}

impl ShortcutAction {
    fn label(self) -> &'static str {
        match self {
            Self::NavigateBack => "历史后退",
            Self::NavigateForward => "历史前进",
            Self::TogglePlayback => "播放／暂停",
            Self::SeekBackward => "快退 5 秒",
            Self::SeekForward => "快进 5 秒",
            Self::PreviousTrack => "上一首",
            Self::NextTrack => "下一首",
            Self::OpenSettings => "打开设置",
        }
    }
}

pub(super) struct SettingsPage {
    preferences: Entity<Preferences>,
    settings_inputs: SettingsInputs,
    pub(super) settings_scroll_handle: ScrollHandle,
    pub(super) tab: SettingsTab,
    show_animation_options: bool,
    shortcut_focus: FocusHandle,
    shortcut_recording: Option<(ShortcutAction, Subscription)>,
    shortcut_error: Option<(ShortcutAction, String)>,
    update_check_in_progress: Entity<bool>,
    _subscriptions: [Subscription; 2],
    _input_subscriptions: Vec<Subscription>,
    #[cfg(test)]
    render_count: usize,
}

impl EventEmitter<SettingsAction> for SettingsPage {}

impl SettingsPage {
    pub(super) fn new(
        preferences: Entity<Preferences>,
        update_check_in_progress: Entity<bool>,
        tab: SettingsTab,
        scroll_offset: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings_inputs = preferences.update(cx, |preferences, cx| {
            SettingsInputs::new(&preferences.settings, window, cx)
        });
        let settings_scroll_handle = ScrollHandle::new();
        settings_scroll_handle.set_offset(point(px(0.), scroll_offset));
        let mut page = Self {
            _subscriptions: [
                cx.observe(&preferences, |_, _, cx| cx.notify()),
                cx.observe(&update_check_in_progress, |_, _, cx| cx.notify()),
            ],
            preferences,
            settings_inputs,
            settings_scroll_handle,
            tab,
            show_animation_options: false,
            shortcut_focus: cx.focus_handle(),
            shortcut_recording: None,
            shortcut_error: None,
            update_check_in_progress,
            _input_subscriptions: Vec::new(),
            #[cfg(test)]
            render_count: 0,
        };
        page.attach_window(window, cx);
        page
    }

    pub(super) fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._input_subscriptions.clear();
        self.shortcut_recording = None;
        self._input_subscriptions
            .push(cx.on_blur(&self.shortcut_focus, window, |this, _, cx| {
                if this.shortcut_recording.take().is_some() {
                    cx.notify();
                }
            }));
        for input in [
            &self.settings_inputs.ui_font,
            &self.settings_inputs.monospace_font,
            &self.settings_inputs.lyric_font,
            &self.settings_inputs.audio_cache_limit,
            &self.settings_inputs.image_cache_capacity,
            &self.settings_inputs.navigation_history_limit,
            &self.settings_inputs.title_scale,
            &self.settings_inputs.body_scale,
            &self.settings_inputs.small_scale,
            &self.settings_inputs.lyric_font_scale,
            &self.settings_inputs.lyric_line_spacing,
            &self.settings_inputs.lyric_glow,
            &self.settings_inputs.lyric_background_blur,
            &self.settings_inputs.lyric_transition_duration,
            &self.settings_inputs.lyric_player_duration,
        ] {
            input.update(cx, |input, cx| input.attach_window(window, cx));
        }
        for slider in [
            &self.settings_inputs.solid_tint,
            &self.settings_inputs.acrylic_opacity,
            &self.settings_inputs.frosted_opacity,
            &self.settings_inputs.frosted_blur,
        ] {
            self._input_subscriptions.push(cx.subscribe(
                slider,
                |this, _, event: &SliderEvent, cx| {
                    if matches!(event, SliderEvent::Release(_)) {
                        cx.emit(SettingsAction::PlayerSurface(this.player_surface(cx)));
                    }
                    cx.notify();
                },
            ));
        }
        type ApplyNumberSetting = fn(&mut SettingsPage, &mut Window, &mut Context<SettingsPage>);
        let numeric_inputs: [(_, _, _, ApplyNumberSetting); _] = [
            (
                &self.settings_inputs.audio_cache_limit,
                1.,
                1.,
                Self::apply_audio_cache_limit,
            ),
            (
                &self.settings_inputs.image_cache_capacity,
                1.,
                1.,
                Self::apply_image_cache_capacity,
            ),
            (
                &self.settings_inputs.navigation_history_limit,
                1.,
                1.,
                Self::apply_navigation_history_limit,
            ),
            (
                &self.settings_inputs.title_scale,
                10.,
                f64::from(MIN_UI_SCALE_PERCENT),
                Self::apply_ui_font_scale,
            ),
            (
                &self.settings_inputs.body_scale,
                10.,
                f64::from(MIN_UI_SCALE_PERCENT),
                Self::apply_ui_font_scale,
            ),
            (
                &self.settings_inputs.small_scale,
                10.,
                f64::from(MIN_UI_SCALE_PERCENT),
                Self::apply_ui_font_scale,
            ),
            (
                &self.settings_inputs.lyric_font_scale,
                10.,
                MIN_SCALE_PERCENT as f64,
                Self::apply_scale_settings,
            ),
            (
                &self.settings_inputs.lyric_line_spacing,
                10.,
                MIN_SCALE_PERCENT as f64,
                Self::apply_scale_settings,
            ),
            (
                &self.settings_inputs.lyric_glow,
                5.,
                0.,
                Self::apply_lyric_background_settings,
            ),
            (
                &self.settings_inputs.lyric_background_blur,
                1.,
                1.,
                Self::apply_lyric_background_settings,
            ),
            (
                &self.settings_inputs.lyric_player_duration,
                10.,
                0.,
                Self::apply_player_duration,
            ),
            (
                &self.settings_inputs.lyric_transition_duration,
                20.,
                0.,
                Self::apply_lyric_transition_duration,
            ),
        ];
        for (input, step, min, apply) in numeric_inputs {
            // 内建 step 只发 Change，无法区别于输入草稿；接管 Step 后立即提交。
            input.update(cx, |input, cx| input.set_step(None, window, cx));
            self._input_subscriptions.push(cx.subscribe_in(
                input,
                window,
                move |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                        apply(this, window, cx);
                    }
                },
            ));
            self._input_subscriptions.push(cx.subscribe_in(
                input,
                window,
                move |this, input, event: &NumberInputEvent, window, cx| {
                    let NumberInputEvent::Step(action) = event;
                    if let Some(value) = gpui_base::step_value(
                        input.read(cx).value().as_ref(),
                        *action,
                        step,
                        Some(min),
                        None,
                    ) {
                        input.update(cx, |input, cx| input.set_value(value, window, cx));
                        apply(this, window, cx);
                    }
                },
            ));
        }
    }

    fn apply_audio_cache_limit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.preferences.read(cx).settings.audio_cache_limit_gb;
        let value = self
            .settings_inputs
            .audio_cache_limit
            .read(cx)
            .value()
            .parse::<u64>()
            .ok()
            .filter(|value| *value > 0)
            .unwrap_or(current);
        self.settings_inputs
            .audio_cache_limit
            .update(cx, |input, cx| {
                input.set_value(value.to_string(), window, cx)
            });
        cx.emit(SettingsAction::AudioCacheLimit(value));
    }

    fn apply_image_cache_capacity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.preferences.read(cx).settings.image_cache_capacity;
        let value = self
            .settings_inputs
            .image_cache_capacity
            .read(cx)
            .value()
            .parse::<usize>()
            .ok()
            .filter(|value| *value > 0)
            .unwrap_or(current)
            .min(MAX_IMAGE_CACHE_CAPACITY);
        self.settings_inputs
            .image_cache_capacity
            .update(cx, |input, cx| {
                input.set_value(value.to_string(), window, cx)
            });
        cx.emit(SettingsAction::ImageCacheCapacity(value));
    }

    fn toggle_shortcut_recording(
        &mut self,
        action: ShortcutAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shortcut_error = None;
        if self
            .shortcut_recording
            .take()
            .is_some_and(|(recording, _)| recording == action)
        {
            window.blur(cx);
            cx.notify();
            return;
        }
        self.shortcut_focus.focus(window, cx);
        let focus = self.shortcut_focus.clone();
        let page = cx.weak_entity();
        let subscription = cx.intercept_keystrokes(move |event, window, cx| {
            if !focus.is_focused(window) {
                return;
            }
            cx.stop_propagation();
            let key = &event.keystroke;
            if matches!(
                key.key.as_str(),
                "shift" | "control" | "alt" | "platform" | "function"
            ) {
                return;
            }
            window.blur(cx);
            let _ = page.update(cx, |this, cx| {
                this.shortcut_recording = None;
                if let Some(binding) = parse_shortcut(&key.unparse(cx.platform_info().os)) {
                    let mut shortcuts = this.preferences.read(cx).settings.shortcuts.clone();
                    if let Some(conflict) = ShortcutAction::ALL.into_iter().find(|&other| {
                        other != action && shortcuts.binding(other) == Some(binding.as_str())
                    }) {
                        this.shortcut_error =
                            Some((action, format!("此按键已用于「{}」", conflict.label())));
                    } else {
                        shortcuts.set_binding(action, Some(binding));
                        cx.emit(SettingsAction::Shortcuts(shortcuts));
                    }
                } else {
                    this.shortcut_error = Some((action, "不支持这个按键".into()));
                }
                cx.notify();
            });
        });
        self.shortcut_recording = Some((action, subscription));
        cx.notify();
    }

    fn apply_navigation_history_limit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.preferences.read(cx).settings.navigation_history_limit;
        let value = self
            .settings_inputs
            .navigation_history_limit
            .read(cx)
            .value()
            .parse::<usize>()
            .ok()
            .filter(|value| *value > 0)
            .unwrap_or(current)
            .min(MAX_NAVIGATION_HISTORY_LIMIT);
        self.settings_inputs
            .navigation_history_limit
            .update(cx, |input, cx| {
                input.set_value(value.to_string(), window, cx)
            });
        cx.emit(SettingsAction::HistoryLimit(value));
    }

    fn apply_ui_font_scale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.preferences.read(cx).settings.ui_font_scale;
        let inputs = &self.settings_inputs;
        let read =
            |input: &Entity<InputState>, value| input.read(cx).value().parse().unwrap_or(value);
        let scale = UiFontScale {
            title: read(&inputs.title_scale, current.title),
            body: read(&inputs.body_scale, current.body),
            small: read(&inputs.small_scale, current.small),
        }
        .normalized();
        self.set_ui_font_scale(scale, window, cx);
    }

    fn set_ui_font_scale(&self, scale: UiFontScale, window: &mut Window, cx: &mut Context<Self>) {
        for (input, value) in [
            (&self.settings_inputs.title_scale, scale.title),
            (&self.settings_inputs.body_scale, scale.body),
            (&self.settings_inputs.small_scale, scale.small),
        ] {
            input.update(cx, |input, cx| {
                input.set_value(value.to_string(), window, cx)
            });
        }
        cx.emit(SettingsAction::UiFontScale(scale));
    }

    fn apply_scale_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read = |input: &Entity<InputState>, current: u32, max: u32, cx: &mut Context<Self>| {
            input
                .read(cx)
                .value()
                .parse::<u32>()
                .map_or(current, |value| value.clamp(MIN_SCALE_PERCENT, max))
        };
        let lyric = read(
            &self.settings_inputs.lyric_font_scale,
            self.preferences.read(cx).settings.lyric_font_scale,
            MAX_LYRIC_SCALE_PERCENT,
            cx,
        );
        let spacing = read(
            &self.settings_inputs.lyric_line_spacing,
            self.preferences.read(cx).settings.lyric_line_spacing,
            MAX_LYRIC_SCALE_PERCENT,
            cx,
        );
        for (input, value) in [
            (&self.settings_inputs.lyric_font_scale, lyric),
            (&self.settings_inputs.lyric_line_spacing, spacing),
        ] {
            input.update(cx, |input, cx| {
                input.set_value(value.to_string(), window, cx)
            });
        }
        cx.emit(SettingsAction::Scale { lyric, spacing });
    }

    fn apply_lyric_background_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = &self.preferences.read(cx).settings;
        let glow_percent = self
            .settings_inputs
            .lyric_glow
            .read(cx)
            .value()
            .parse::<u32>()
            .unwrap_or(settings.lyric_glow_percent)
            .min(100);
        let blur_percent = self
            .settings_inputs
            .lyric_background_blur
            .read(cx)
            .value()
            .parse::<u32>()
            .unwrap_or(settings.lyric_background_blur_percent)
            .clamp(1, MAX_LYRIC_BACKGROUND_BLUR_PERCENT);
        for (input, value) in [
            (&self.settings_inputs.lyric_glow, glow_percent.to_string()),
            (
                &self.settings_inputs.lyric_background_blur,
                blur_percent.to_string(),
            ),
        ] {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        cx.emit(SettingsAction::LyricBackground {
            glow_percent,
            blur_percent,
        });
    }

    fn read_duration(
        input: &Entity<InputState>,
        current: u32,
        window: &mut Window,
        cx: &mut App,
    ) -> u32 {
        let duration = input
            .read(cx)
            .value()
            .parse::<u32>()
            .unwrap_or(current)
            .min(MAX_LYRIC_TRANSITION_MS);
        input.update(cx, |input, cx| {
            input.set_value(duration.to_string(), window, cx)
        });
        duration
    }

    fn apply_player_duration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.preferences.read(cx).settings.lyric_player_duration_ms;
        let duration = Self::read_duration(
            &self.settings_inputs.lyric_player_duration,
            current,
            window,
            cx,
        );
        if current != duration {
            cx.emit(SettingsAction::LyricPlayerDuration(duration));
        }
    }

    fn apply_lyric_transition_duration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut transition = self.preferences.read(cx).settings.lyric_transition;
        transition.duration_ms = Self::read_duration(
            &self.settings_inputs.lyric_transition_duration,
            transition.duration_ms,
            window,
            cx,
        );
        cx.emit(SettingsAction::LyricTransition(transition));
    }

    fn apply_font_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ui = parse_font_families(self.settings_inputs.ui_font.read(cx).value().as_ref());
        let monospace = parse_font_families(
            self.settings_inputs
                .monospace_font
                .read(cx)
                .value()
                .as_ref(),
        );
        let lyrics = parse_font_families(self.settings_inputs.lyric_font.read(cx).value().as_ref());
        let ui = if ui.is_empty() {
            default_ui_font_families()
        } else {
            ui
        };
        let monospace = if monospace.is_empty() {
            default_monospace_font_families()
        } else {
            monospace
        };
        let lyrics = if lyrics.is_empty() {
            default_lyric_font_families()
        } else {
            lyrics
        };
        self.settings_inputs
            .set_fonts(&ui, &monospace, &lyrics, window, cx);
        cx.emit(SettingsAction::Fonts {
            ui,
            monospace,
            lyrics,
        });
    }

    fn reset_font_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 重置按钮只回填输入框；应用/保存仍由用户点击应用字体触发。
        let ui = default_ui_font_families();
        let monospace = default_monospace_font_families();
        let lyrics = default_lyric_font_families();
        self.settings_inputs
            .set_fonts(&ui, &monospace, &lyrics, window, cx);
    }
}

fn heading(icon: MediaIcon, title: &'static str, cx: &App) -> Div {
    h_flex()
        .text_size(TEXT_BASE * text_scale(cx).title)
        .gap_2()
        .font_semibold()
        .child(tinted_media_icon(
            icon,
            cx.theme().secondary_foreground,
            px(17.),
        ))
        .child(title)
}

fn hint(text: impl IntoElement, cx: &App) -> Div {
    div()
        .text_size(TEXT_XS * text_scale(cx).small)
        .text_color(cx.theme().secondary_foreground)
        .child(text)
}

fn field(label: &'static str, control: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .min_w_0()
        .gap_2()
        .child(hint(label, cx))
        .child(control)
}

fn section(cx: &App) -> Div {
    v_flex()
        .gap_3()
        .border_t_1()
        .border_color(cx.theme().border)
        .pt_5()
}

fn grid(columns: u16) -> Div {
    div().grid().grid_cols(columns).w_full().gap_4()
}

fn number_setting(
    label: &'static str,
    input: &Entity<InputState>,
    unit: &'static str,
    cx: &App,
) -> Div {
    let scale = text_scale(cx);
    let control = NumberInput::new(input)
        .accessibility_label(label)
        .size_full()
        .suffix(
            div()
                .pr_2()
                .text_size(TEXT_SM * scale.body)
                .text_color(cx.theme().secondary_foreground)
                .child(unit),
        );
    h_flex()
        .min_w_0()
        .justify_between()
        .gap_2()
        .text_size(TEXT_SM * scale.body)
        .child(label)
        .child(
            div()
                .debug_selector(move || label.into())
                .flex_none()
                .w(px(140.))
                .h(px(38.))
                .child(control),
        )
}

fn choice_card(id: impl Into<ElementId>, label: &'static str, selected: bool, cx: &App) -> Button {
    let theme = cx.theme();
    Button::new(id)
        .ghost()
        .accessibility_label(label)
        .selected(selected)
        .toggled(selected)
        .w_full()
        .min_w_0()
        .rounded(px(10.))
        .border_1()
        .p_2()
        .bg(theme.foreground.opacity(0.04))
        .border_color(theme.border)
        .when(selected, |button| {
            button
                .bg(theme.primary.opacity(0.08))
                .border_color(theme.primary.opacity(0.65))
                .text_color(theme.primary)
        })
}

fn segments(cx: &App) -> Div {
    h_flex()
        .w_full()
        .gap(px(3.))
        .p(px(3.))
        .rounded(px(9.))
        .bg(cx.theme().foreground.opacity(0.055))
}

fn segment(id: impl Into<ElementId>, selected: bool, cx: &App) -> Button {
    Button::new(id)
        .ghost()
        .flex_1()
        .min_w_0()
        .px_1()
        .h(px(31.))
        .selected(selected)
        .toggled(selected)
        .when(selected, |button| {
            button
                .bg(cx.theme().foreground.opacity(0.12))
                .text_color(cx.theme().foreground)
        })
}

impl SettingsPage {
    fn render_appearance(&self, compact: bool, cx: &Context<Self>) -> Div {
        let scale = text_scale(cx);
        let settings = &self.preferences.read(cx).settings;
        let modes = ColorThemeMode::ALL.map(|mode| {
            let selected = settings.color_theme_mode == mode;
            let icon = match mode {
                ColorThemeMode::Light => MediaIcon::Sun,
                ColorThemeMode::Dark => MediaIcon::Moon,
                ColorThemeMode::Auto => MediaIcon::Monitor,
            };
            let label = if mode == ColorThemeMode::Auto {
                "跟随系统"
            } else {
                mode.label()
            };
            let tint = if selected {
                cx.theme().primary
            } else {
                cx.theme().foreground
            };
            choice_card(mode.id(), label, selected, cx)
                .h(px(112.))
                .p(px(11.))
                .child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .child(
                            div()
                                .overflow_hidden()
                                .rounded(px(6.))
                                .child(visuals::thumbnail(mode, settings)),
                        )
                        .child(
                            h_flex()
                                .text_size(TEXT_SM * scale.body)
                                .gap_1p5()
                                .child(tinted_media_icon(icon, tint, px(15.)))
                                .child(label),
                        ),
                )
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(SettingsAction::ThemeMode(mode))))
        });
        let picker = |title: &'static str, selected: ColorTheme, light: bool| {
            let view = cx.entity().clone();
            let prefix = if light { "light" } else { "dark" };
            let button = Button::new(format!("settings-{prefix}-{}", selected.id()))
                .outline()
                .w_full()
                .h(px(38.))
                .dropdown_caret(true)
                .accessibility_label(format!("{title}：{}", selected.label()))
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_2()
                        .child(visuals::swatches(selected))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(TEXT_SM * scale.body)
                                .text_ellipsis()
                                .child(selected.label()),
                        ),
                )
                .dropdown_menu(move |menu, window, _| {
                    ColorTheme::ALL.into_iter().fold(menu, |menu, theme| {
                        menu.item(
                            PopupMenuItem::new(theme.label())
                                .checked(theme == selected)
                                .on_click(window.listener_for(&view, move |_, _, _, cx| {
                                    cx.emit(SettingsAction::ColorTheme { theme, light })
                                })),
                        )
                    })
                });
            field(title, button, cx)
        };
        let tray = segments(cx).children(TrayIconStyle::ALL.map(|style| {
            segment(style.id(), settings.tray_icon_style == style, cx)
                .sized_label(style.label(), TEXT_SM * scale.body)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(SettingsAction::TrayIcon(style))))
        }));
        let frame =
            segments(cx).children(WindowDecoration::ALL.map(|decoration| {
                segment(
                    decoration.id(),
                    settings.window_decoration == decoration,
                    cx,
                )
                .sized_label(decoration.label(), TEXT_SM * scale.body)
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(SettingsAction::WindowDecoration(decoration))
                }))
            }));
        let home = segments(cx).children(HomeEntry::ALL.map(|entry| {
            segment(entry.id(), settings.home_entry == entry, cx)
                .sized_label(entry.label(), TEXT_SM * scale.body)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(SettingsAction::HomeEntry(entry))))
        }));
        let inputs = &self.settings_inputs;
        let fonts = [
            ("界面字体", &inputs.ui_font),
            ("等宽字体", &inputs.monospace_font),
            ("歌词字体", &inputs.lyric_font),
        ]
        .map(|(label, input)| {
            let input = Input::new(input)
                .text_size(TEXT_SM * scale.body)
                .w_full()
                .h(px(38.))
                .aria_label(label);
            if compact {
                h_flex()
                    .gap_3()
                    .child(hint(label, cx).w(px(72.)).flex_none())
                    .child(div().flex_1().min_w_0().child(input))
            } else {
                field(label, input, cx)
            }
        });
        v_flex()
            .gap_5()
            .child(
                v_flex()
                    .gap_3()
                    .child(heading(MediaIcon::Palette, "主题配色", cx))
                    .child(grid(3).gap_2().children(modes))
                    .child(
                        grid(2)
                            .child(picker("亮色配色", settings.light_color_theme, true))
                            .child(picker("暗色配色", settings.dark_color_theme, false)),
                    ),
            )
            .child(
                section(cx)
                    .child(heading(MediaIcon::Monitor, "桌面与窗口", cx))
                    .child(
                        grid(if compact { 2 } else { 3 })
                            .child(
                                field("托盘图标", tray, cx)
                                    .when(compact, |this| this.col_span_full()),
                            )
                            .child(field("窗口装饰", frame, cx))
                            .child(field("主页入口", home, cx)),
                    ),
            )
            .child(
                section(cx)
                    .child(
                        h_flex()
                            .justify_between()
                            .child(heading(MediaIcon::Typography, "界面字号", cx))
                            .child(
                                Button::new("reset-ui-font-scale")
                                    .debug_selector(|| "reset-ui-font-scale".into())
                                    .ghost()
                                    .sized_label("恢复默认字号", TEXT_SM * scale.body)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.set_ui_font_scale(UiFontScale::default(), window, cx)
                                    })),
                            ),
                    )
                    .child(
                        grid(if compact { 1 } else { 3 })
                            .gap_y_2()
                            .child(number_setting("标题", &inputs.title_scale, "%", cx))
                            .child(number_setting("正文", &inputs.body_scale, "%", cx))
                            .child(number_setting("小字", &inputs.small_scale, "%", cx)),
                    ),
            )
            .child(
                section(cx)
                    .child(
                        h_flex()
                            .justify_between()
                            .child(heading(MediaIcon::Typography, "字体", cx))
                            .child(hint("多个字体用英文逗号分隔，按顺序匹配", cx)),
                    )
                    .child(grid(if compact { 1 } else { 3 }).gap_y_2().children(fonts))
                    .child(
                        h_flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("reset-font-settings")
                                    .sized_label("恢复默认", TEXT_SM * scale.body)
                                    .outline()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.reset_font_inputs(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("apply-font-settings")
                                    .sized_label("应用字体", TEXT_SM * scale.body)
                                    .primary()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.apply_font_settings(window, cx)
                                    })),
                            ),
                    ),
            )
    }

    fn render_playback(&self, narrow: bool, cx: &Context<Self>) -> Div {
        let scale = text_scale(cx);
        let settings = &self.preferences.read(cx).settings;
        let choices = Quality::ALL.map(|quality| {
            let selected = quality == settings.playback_quality;
            let tint = if selected {
                cx.theme().primary
            } else {
                cx.theme().secondary_foreground
            };
            let content = if narrow {
                h_flex()
            } else {
                v_flex().items_center()
            };
            choice_card(
                format!("settings-quality-{}", quality.cache_id()),
                quality.label(),
                selected,
                cx,
            )
            .h(if narrow { px(56.) } else { px(88.) })
            .when(quality == Quality::Master, |this| this.col_span(2))
            .child(
                content
                    .gap_2()
                    .text_size(TEXT_SM * scale.body)
                    .child(visuals::waveform(quality, tint))
                    .child(quality.label()),
            )
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(SettingsAction::Quality(quality))))
        });
        let history = Switch::new("sync-playback-history")
            .accessibility_label("同步听歌记录")
            .checked(settings.sync_playback_history)
            .on_change(cx.listener(|_, enabled: &bool, _, cx| {
                cx.emit(SettingsAction::SyncPlaybackHistory(*enabled))
            }));
        let cache = v_flex()
            .gap_3()
            .child(heading(MediaIcon::Storage, "歌曲缓存", cx))
            .child(number_setting(
                "缓存上限",
                &self.settings_inputs.audio_cache_limit,
                "GB",
                cx,
            ))
            .child(hint("超过上限时，优先清理最久没听的歌曲。", cx));
        let sync = v_flex()
            .gap_3()
            .child(heading(MediaIcon::Cloud, "听歌记录", cx))
            .child(
                h_flex()
                    .justify_between()
                    .h(px(38.))
                    .text_size(TEXT_SM * scale.body)
                    .child("同步至 QQ 音乐")
                    .child(
                        div()
                            .flex_none()
                            .debug_selector(|| "sync-playback-history".into())
                            .child(history),
                    ),
            )
            .child(hint("同步最近播放和实际听歌时长，用于听歌报告。", cx));
        v_flex()
            .gap_5()
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        h_flex()
                            .justify_between()
                            .child(heading(MediaIcon::Waveform, "首选播放音质", cx))
                            .child(hint("应用于后续加载的歌曲", cx)),
                    )
                    .child(
                        grid(if narrow { 2 } else { 4 })
                            .gap(px(10.))
                            .children(choices),
                    ),
            )
            .child(
                section(cx).child(
                    grid(if narrow { 1 } else { 2 })
                        .gap_6()
                        .child(cache)
                        .child(sync),
                ),
            )
    }

    fn player_surface(&self, cx: &App) -> PlayerSurface {
        let inputs = &self.settings_inputs;
        let value = |slider: &Entity<SliderState>| slider.read(cx).value().end().round() as u32;
        PlayerSurface {
            material: self
                .preferences
                .read(cx)
                .settings
                .lyric_player_surface
                .material,
            solid_tint: value(&inputs.solid_tint),
            acrylic_opacity: value(&inputs.acrylic_opacity),
            frosted_opacity: value(&inputs.frosted_opacity),
            frosted_blur: value(&inputs.frosted_blur),
        }
    }

    fn render_player_options(&self, cx: &Context<Self>) -> Div {
        let settings = &self.preferences.read(cx).settings;
        let scale = text_scale(cx);
        let inputs = &self.settings_inputs;
        let surface = self.player_surface(cx);
        let modes = [
            (LyricPlayerBar::Fixed, "始终显示"),
            (LyricPlayerBar::Pinned, "固定（带箭头）"),
            (LyricPlayerBar::AutoHide, "自动收起"),
        ]
        .map(|(mode, label)| {
            choice_card(label, label, settings.lyric_player_bar == mode, cx)
                .h(px(40.))
                .text_size(TEXT_SM * scale.body)
                .child(label)
                .on_click(
                    cx.listener(move |_, _, _, cx| cx.emit(SettingsAction::LyricPlayerBar(mode))),
                )
        });
        let materials = [
            (PlayerMaterial::Solid, "纯色"),
            (PlayerMaterial::Acrylic, "亚克力"),
            (PlayerMaterial::Frosted, "磨砂玻璃"),
        ]
        .map(|(material, label)| {
            choice_card(label, label, surface.material == material, cx)
                .h(px(40.))
                .text_size(TEXT_SM * scale.body)
                .debug_selector(move || label.into())
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.emit(SettingsAction::PlayerSurface(PlayerSurface {
                        material,
                        ..this.player_surface(cx)
                    }));
                }))
        });
        let slider = |label: &'static str, state: &Entity<SliderState>| {
            h_flex()
                .gap_3()
                .text_size(TEXT_SM * scale.body)
                .child(div().w(px(104.)).child(label))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .child(Slider::new(state).w_full().accessibility_label(label)),
                )
                .child(
                    div()
                        .w(px(48.))
                        .text_right()
                        .child(format!("{:.0}%", state.read(cx).value().end())),
                )
        };
        let (description, controls) = match surface.material {
            PlayerMaterial::Solid => (
                "纯色底板遮住封面。调高浓度，底色会更接近主题色。",
                v_flex().child(slider("主题色浓度", &inputs.solid_tint)),
            ),
            PlayerMaterial::Acrylic => (
                "在歌词背景上叠加淡淡的主题色渐变。降低不透明度，可以透出更多封面色彩。",
                v_flex().child(slider("不透明度", &inputs.acrylic_opacity)),
            ),
            PlayerMaterial::Frosted => (
                "单独模糊播放栏下方的封面。模糊越强，颜色之间的过渡越柔和。",
                v_flex()
                    .gap_3()
                    .child(slider("不透明度", &inputs.frosted_opacity))
                    .child(slider("封面模糊", &inputs.frosted_blur)),
            ),
        };
        v_flex()
            .gap_3()
            .child(grid(3).gap(px(10.)).children(modes))
            .child(hint(
                "用箭头切换固定和自动收起。移到窗口底部可唤出播放栏。",
                cx,
            ))
            .when(
                settings.lyric_player_bar != LyricPlayerBar::Fixed,
                |options| {
                    options.child(
                        h_flex()
                            .gap_3()
                            .text_size(TEXT_SM * scale.body)
                            .child("收起与唤出时长")
                            .child(
                                NumberInput::new(&inputs.lyric_player_duration)
                                    .accessibility_label("播放栏动画时长（毫秒）")
                                    .stepper(false)
                                    .flex_none()
                                    .w(px(88.))
                                    .h(px(36.))
                                    .suffix(hint("ms", cx).pr_2()),
                            )
                            .child(hint("默认 100 ms，设为 0 可关闭动画。", cx)),
                    )
                },
            )
            .child(grid(3).gap(px(10.)).children(materials))
            .child(hint(description, cx))
            .child(controls)
    }

    fn render_lyrics(&self, cx: &Context<Self>) -> Div {
        let scale = text_scale(cx);
        let inputs = &self.settings_inputs;
        let settings = &self.preferences.read(cx).settings;
        let selected = settings.lyric_transition;
        let styles = [
            (LyricTransitionStyle::Reveal, "揭幕式", "内容原地显现"),
            (LyricTransitionStyle::Slide, "吸附式", "整页向上滑入"),
        ]
        .map(|(style, label, detail)| {
            let active = selected.style == style;
            let tint = if active {
                cx.theme().primary
            } else {
                cx.theme().secondary_foreground
            };
            choice_card(label, label, active, cx)
                .h(px(76.))
                .px_4()
                .child(
                    h_flex()
                        .w_full()
                        .gap_3()
                        .child(visuals::motion(style, tint))
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(TEXT_SM * scale.body)
                                        .font_medium()
                                        .child(label),
                                )
                                .child(hint(detail, cx)),
                        ),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mut transition = this.preferences.read(cx).settings.lyric_transition;
                    transition.style = style;
                    cx.emit(SettingsAction::LyricTransition(transition));
                }))
        });
        let curves = [
            (LyricTransitionCurve::Linear, "匀速"),
            (LyricTransitionCurve::EaseOutQuad, "二次缓出"),
            (LyricTransitionCurve::EaseOutCubic, "三次缓出"),
            (LyricTransitionCurve::EaseOutQuart, "四次缓出"),
        ]
        .map(|(curve, label)| {
            let active = selected.curve == curve;
            let tint = if active {
                cx.theme().primary
            } else {
                cx.theme().secondary_foreground
            };
            choice_card(label, label, active, cx)
                .h(px(48.))
                .px_1()
                .debug_selector(move || label.into())
                .child(visuals::curve(curve, tint))
                .child(div().text_size(TEXT_SM * scale.body).child(label))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mut transition = this.preferences.read(cx).settings.lyric_transition;
                    transition.curve = curve;
                    cx.emit(SettingsAction::LyricTransition(transition));
                }))
        });
        v_flex()
            .gap_5()
            .child(
                v_flex()
                    .gap_3()
                    .child(heading(MediaIcon::Typography, "歌词排版", cx))
                    .child(
                        grid(2)
                            .child(number_setting("字号", &inputs.lyric_font_scale, "%", cx))
                            .child(number_setting("行距", &inputs.lyric_line_spacing, "%", cx)),
                    ),
            )
            .child(
                section(cx)
                    .child(heading(MediaIcon::Landscape, "封面氛围", cx))
                    .child(
                        grid(2)
                            .child(number_setting("浓度", &inputs.lyric_glow, "%", cx))
                            .child(number_setting(
                                "模糊",
                                &inputs.lyric_background_blur,
                                "%",
                                cx,
                            )),
                    ),
            )
            .child(
                section(cx)
                    .child(
                        h_flex()
                            .justify_between()
                            .child(heading(MediaIcon::Motion, "展开与收起", cx))
                            .child(
                                Button::new("animation-options")
                                    .ghost()
                                    .debug_selector(|| "animation-options".into())
                                    .sized_label(
                                        if self.show_animation_options {
                                            "收起选项"
                                        } else {
                                            "高级选项"
                                        },
                                        TEXT_SM * scale.body,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_animation_options = !this.show_animation_options;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .text_size(TEXT_SM * scale.body)
                            .child("时长")
                            .child(
                                NumberInput::new(&inputs.lyric_transition_duration)
                                    .accessibility_label("动画时长（毫秒）")
                                    .stepper(false)
                                    .flex_none()
                                    .w(px(88.))
                                    .h(px(36.))
                                    .suffix(hint("ms", cx).pr_2()),
                            )
                            .child(hint("推荐 100 ms，设为 0 可关闭动画。", cx)),
                    )
                    .when(self.show_animation_options, |section| {
                        section
                            .child(grid(2).gap(px(10.)).children(styles))
                            .child(grid(4).gap(px(10.)).children(curves))
                    }),
            )
            .child(
                section(cx)
                    .child(heading(MediaIcon::Waveform, "歌词页播放栏", cx))
                    .child(self.render_player_options(cx)),
            )
    }

    fn render_performance(&self, cx: &Context<Self>) -> Div {
        let scale = text_scale(cx);
        let settings = &self.preferences.read(cx).settings;
        let rate_row = |icon,
                        label: &'static str,
                        prefix: &'static str,
                        selected: FrameRate,
                        action: fn(FrameRate) -> SettingsAction| {
            let choices = FrameRate::ALL.map(|rate| {
                let active = rate == selected;
                let tint = if active {
                    cx.theme().primary
                } else {
                    cx.theme().secondary_foreground
                };
                segment(format!("{prefix}-{}", rate.id()), active, cx)
                    .h(px(46.))
                    .p_0()
                    .accessibility_label(format!("{label}：{}", rate.label()))
                    .when(active, |button| {
                        button
                            .border_1()
                            .border_color(tint.opacity(0.65))
                            .bg(tint.opacity(0.08))
                            .text_color(tint)
                    })
                    .child(
                        v_flex()
                            .items_center()
                            .gap_0p5()
                            .text_size(TEXT_XS * scale.small)
                            .child(visuals::cadence(rate, tint))
                            .child(rate.label()),
                    )
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(action(rate))))
            });
            h_flex()
                .justify_between()
                .gap_4()
                .child(
                    h_flex()
                        .gap_2()
                        .text_size(TEXT_SM * scale.body)
                        .child(tinted_media_icon(
                            icon,
                            cx.theme().secondary_foreground,
                            px(16.),
                        ))
                        .child(label),
                )
                .child(
                    segments(cx)
                        .w(relative(0.56))
                        .min_w(px(268.))
                        .flex_none()
                        .children(choices),
                )
        };
        v_flex()
            .gap_5()
            .child(
                v_flex()
                    .gap_3()
                    .child(heading(MediaIcon::Storage, "缓存与历史", cx))
                    .child(
                        grid(2)
                            .child(number_setting(
                                "图片缓存",
                                &self.settings_inputs.image_cache_capacity,
                                "张",
                                cx,
                            ))
                            .child(number_setting(
                                "历史页面",
                                &self.settings_inputs.navigation_history_limit,
                                "页",
                                cx,
                            )),
                    )
                    .child(hint(
                        "降低上限可减少内存占用。图片缓存过小，可能导致部分图片无法显示。",
                        cx,
                    )),
            )
            .child(
                section(cx)
                    .child(
                        h_flex()
                            .justify_between()
                            .child(heading(MediaIcon::Gauge, "动画帧率", cx))
                            .child(hint("默认跟随显示器刷新率", cx)),
                    )
                    .child(rate_row(
                        MediaIcon::Waveform,
                        "逐字高亮与跟随",
                        "lyrics-highlight",
                        settings.lyric_highlight_frame_rate,
                        SettingsAction::HighlightRate,
                    ))
                    .child(rate_row(
                        MediaIcon::Queue,
                        "歌词平滑滚动",
                        "lyrics-scroll",
                        settings.lyric_scroll_frame_rate,
                        SettingsAction::ScrollRate,
                    ))
                    .child(rate_row(
                        MediaIcon::Clock,
                        "播放进度条",
                        "progress",
                        settings.progress_frame_rate,
                        SettingsAction::ProgressRate,
                    )),
            )
    }

    fn render_other(&self, cx: &Context<Self>) -> Div {
        let scale = text_scale(cx);
        let settings = &self.preferences.read(cx).settings;
        let checking = *self.update_check_in_progress.read(cx);
        let shortcut_group = |title: &'static str, actions: &[ShortcutAction]| {
            v_flex()
                .flex_1()
                .flex_basis(px(248.))
                .min_w_0()
                .gap_1()
                .child(hint(title, cx))
                .children(actions.iter().copied().map(|action| {
                    let icon = match action {
                        ShortcutAction::NavigateBack | ShortcutAction::SeekBackward => {
                            MediaIcon::Back
                        }
                        ShortcutAction::NavigateForward | ShortcutAction::SeekForward => {
                            MediaIcon::Forward
                        }
                        ShortcutAction::TogglePlayback => MediaIcon::Play,
                        ShortcutAction::PreviousTrack => MediaIcon::SkipBack,
                        ShortcutAction::NextTrack => MediaIcon::SkipForward,
                        ShortcutAction::OpenSettings => MediaIcon::Settings,
                    };
                    let recording = self
                        .shortcut_recording
                        .as_ref()
                        .is_some_and(|(current, _)| *current == action);
                    let label = if recording {
                        "按下按键…".into()
                    } else {
                        settings
                            .shortcuts
                            .binding(action)
                            .and_then(|key| {
                                Keystroke::parse_with_os(key, cx.platform_info().os).ok()
                            })
                            .map_or_else(|| "未绑定".into(), |key| Kbd::format(&key))
                    };
                    let error = self
                        .shortcut_error
                        .as_ref()
                        .filter(|(target, _)| *target == action)
                        .map(|(_, error)| error.clone());
                    let keycap = Button::new(action.label())
                        .ghost()
                        .flex_none()
                        .h(px(30.))
                        .px_2()
                        .rounded(px(6.))
                        .border_1()
                        .border_b_2()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().foreground.opacity(0.05))
                        .selected(recording)
                        .when(recording, |button| {
                            button
                                .border_color(cx.theme().primary)
                                .text_color(cx.theme().primary)
                        })
                        .debug_selector(move || action.label().to_owned())
                        .accessibility_label(format!("{}：{}", action.label(), label))
                        .child(
                            div()
                                .truncate()
                                .text_size(TEXT_SM * scale.body)
                                .child(label),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.toggle_shortcut_recording(action, window, cx)
                        }));
                    h_flex()
                        .h(px(44.))
                        .px_1()
                        .gap_2()
                        .child(tinted_media_icon(
                            icon,
                            cx.theme().secondary_foreground,
                            px(14.),
                        ))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(move || {
                                    format!("shortcut-description-{}", action.label())
                                })
                                .child(
                                    div()
                                        .text_size(TEXT_SM * scale.body)
                                        .line_height(px(18.))
                                        .child(action.label()),
                                )
                                .when_some(error, |this, error| {
                                    this.child(
                                        div()
                                            .text_size(TEXT_XS * scale.small)
                                            .line_height(px(15.))
                                            .text_color(cx.theme().danger)
                                            .child(error),
                                    )
                                }),
                        )
                        .child(keycap)
                }))
        };
        v_flex()
            .gap_5()
            .child(
                v_flex()
                    .gap_3()
                    .track_focus(&self.shortcut_focus)
                    .key_context("ShortcutRecorder")
                    .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                        if this.shortcut_focus.is_focused(window) {
                            window.blur(cx);
                        }
                    }))
                    .child(
                        h_flex()
                            .justify_between()
                            .child(heading(MediaIcon::Keyboard, "快捷键", cx))
                            .child(hint("点击按键即可录制，再次点击取消", cx)),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .items_start()
                            .flex_wrap()
                            .gap_x_8()
                            .gap_y_5()
                            .child(shortcut_group(
                                "播放控制",
                                &[
                                    ShortcutAction::TogglePlayback,
                                    ShortcutAction::SeekBackward,
                                    ShortcutAction::SeekForward,
                                    ShortcutAction::PreviousTrack,
                                    ShortcutAction::NextTrack,
                                ],
                            ))
                            .child(shortcut_group(
                                "页面导航",
                                &[
                                    ShortcutAction::NavigateBack,
                                    ShortcutAction::NavigateForward,
                                    ShortcutAction::OpenSettings,
                                ],
                            )),
                    ),
            )
            .child(
                section(cx)
                    .child(heading(MediaIcon::Loading, "软件更新", cx))
                    .child(
                        h_flex()
                            .justify_between()
                            .gap_4()
                            .child(
                                h_flex()
                                    .gap_3()
                                    .text_size(TEXT_SM * scale.body)
                                    .child("启动时自动检查更新")
                                    .child(
                                        Switch::new("check-updates-on-startup")
                                            .accessibility_label("启动时自动检查更新")
                                            .checked(settings.check_updates_on_startup)
                                            .on_change(cx.listener(|_, enabled: &bool, _, cx| {
                                                cx.emit(SettingsAction::CheckOnStartup(*enabled))
                                            })),
                                    ),
                            )
                            .child(
                                Button::new("check-updates-now")
                                    .outline()
                                    .sized_label(
                                        if checking {
                                            "正在检查更新…"
                                        } else {
                                            "立即检查更新"
                                        },
                                        TEXT_SM * scale.body,
                                    )
                                    .disabled(checking)
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(SettingsAction::CheckUpdates)
                                    })),
                            ),
                    ),
            )
    }
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.render_count += 1;
        }
        let compact = window.viewport_size().width < px(1120.);
        let narrow = window.viewport_size().width < px(900.);
        let scale = text_scale(cx);
        let tab = self.tab;
        let content = match tab {
            SettingsTab::Appearance => self.render_appearance(compact, cx),
            SettingsTab::Playback => self.render_playback(narrow, cx),
            SettingsTab::Lyrics => self.render_lyrics(cx),
            SettingsTab::Performance => self.render_performance(cx),
            SettingsTab::Other => self.render_other(cx),
        };
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .w_full()
                    .justify_center()
                    .px(page_horizontal_padding(narrow))
                    .pt(page_top_padding(narrow))
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(home_content_width(compact, narrow))
                            .gap_6()
                            .px_2()
                            .child(section_header("设置", narrow, cx))
                            .child(
                                TabBar::new("settings-tabs")
                                    .underline()
                                    .selected_index(tab as usize)
                                    .children(SettingsTab::ALL.map(|tab| {
                                        Tab::new()
                                            .aria_label(tab.label())
                                            .child(
                                                div()
                                                    .text_size(TEXT_SM * scale.body)
                                                    .child(tab.label()),
                                            )
                                            .debug_selector(move || tab.label().into())
                                            .on_click(cx.listener(
                                                move |this, event: &ClickEvent, window, cx| {
                                                    if !matches!(event, ClickEvent::Keyboard(_)) {
                                                        window.blur(cx);
                                                    }
                                                    this.tab = tab;
                                                    this.settings_scroll_handle
                                                        .set_offset(point(px(0.), px(0.)));
                                                    cx.notify();
                                                },
                                            ))
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("settings-scroll")
                            .size_full()
                            .track_scroll(&self.settings_scroll_handle)
                            .overflow_y_scroll()
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_start()
                                    .justify_center()
                                    .px(page_horizontal_padding(narrow))
                                    .pt_6()
                                    .child(
                                        v_flex()
                                            .w_full()
                                            .max_w(home_content_width(compact, narrow))
                                            .px_2()
                                            .child(content),
                                    ),
                            )
                            .map(|area| {
                                gpui_base::ScrollBounce::new(
                                    ("settings-wheel", tab as usize),
                                    &self.settings_scroll_handle,
                                    area,
                                )
                                .enabled(false)
                            }),
                    )
                    .vertical_scrollbar(&self.settings_scroll_handle),
            )
            .into_any_element()
    }
}

impl LyruneView {
    pub(super) fn handle_settings_action(
        &mut self,
        action: &SettingsAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SettingsAction::ColorTheme { theme, light } => {
                self.set_color_theme(*theme, *light, window, cx)
            }
            SettingsAction::ThemeMode(mode) => self.set_color_theme_mode(*mode, window, cx),
            SettingsAction::TrayIcon(style) => self.set_tray_icon_style(*style, cx),
            SettingsAction::HomeEntry(entry) => self.set_home_entry(*entry, cx),
            SettingsAction::CheckOnStartup(enabled) => {
                self.set_check_updates_on_startup(*enabled, cx)
            }
            SettingsAction::WindowDecoration(decoration) => {
                self.set_window_decoration(*decoration, window, cx)
            }
            SettingsAction::Quality(quality) => self.set_preferred_playback_quality(*quality, cx),
            SettingsAction::SyncPlaybackHistory(enabled) => {
                if self.preferences.read(cx).settings.sync_playback_history == *enabled {
                    return;
                }
                self.preferences.update(cx, |preferences, cx| {
                    preferences.settings.sync_playback_history = *enabled;
                    cx.notify();
                });
                if !enabled {
                    self.playback
                        .update(cx, |playback, _| playback.cancel_history_sync());
                }
                self.preferences.read(cx).save();
            }
            SettingsAction::ProgressRate(rate) => self.set_progress_frame_rate(*rate, window, cx),
            SettingsAction::HighlightRate(rate) => {
                self.set_lyric_highlight_frame_rate(*rate, window, cx)
            }
            SettingsAction::ScrollRate(rate) => self.set_lyric_scroll_frame_rate(*rate, window, cx),
            SettingsAction::LyricPlayerBar(mode) => self.set_lyric_player_bar(*mode, cx),
            SettingsAction::LyricPlayerDuration(duration) => {
                self.preferences.update(cx, |preferences, cx| {
                    preferences.settings.lyric_player_duration_ms = *duration;
                    cx.notify();
                });
                self.preferences.read(cx).save();
            }
            SettingsAction::PlayerSurface(surface) => {
                self.preferences.update(cx, |preferences, cx| {
                    preferences.settings.lyric_player_surface = *surface;
                    cx.notify();
                });
                self.preferences.read(cx).save();
            }
            SettingsAction::LyricTransition(transition) => {
                if self.preferences.read(cx).settings.lyric_transition == *transition {
                    return;
                }
                self.preferences.update(cx, |preferences, cx| {
                    preferences.settings.lyric_transition = *transition;
                    cx.notify();
                });
                self.preferences.read(cx).save();
            }
            SettingsAction::AudioCacheLimit(value) => self.set_audio_cache_limit(*value, cx),
            SettingsAction::ImageCacheCapacity(value) => self.set_image_cache_capacity(*value, cx),
            SettingsAction::HistoryLimit(value) => self.set_navigation_history_limit(*value, cx),
            SettingsAction::Shortcuts(shortcuts) => {
                let previous = &self.preferences.read(cx).settings.shortcuts;
                if previous != shortcuts {
                    let previous = previous.clone();
                    bind_shortcuts(shortcuts, Some(&previous), cx);
                    self.preferences.update(cx, |preferences, cx| {
                        preferences.settings.shortcuts = shortcuts.clone();
                        cx.notify();
                    });
                    self.preferences.read(cx).save();
                }
            }
            SettingsAction::UiFontScale(scale) => self.preferences.update(cx, |preferences, cx| {
                preferences.set_ui_font_scale(*scale, window, cx)
            }),
            SettingsAction::Scale { lyric, spacing } => {
                self.set_scale_settings(*lyric, *spacing, cx)
            }
            SettingsAction::LyricBackground {
                glow_percent,
                blur_percent,
            } => {
                let settings = &self.preferences.read(cx).settings;
                if settings.lyric_glow_percent == *glow_percent
                    && settings.lyric_background_blur_percent == *blur_percent
                {
                    return;
                }
                self.preferences.update(cx, |preferences, cx| {
                    preferences.settings.lyric_glow_percent = *glow_percent;
                    preferences.settings.lyric_background_blur_percent = *blur_percent;
                    cx.notify();
                });
                self.preferences.read(cx).save();
            }
            SettingsAction::Fonts {
                ui,
                monospace,
                lyrics,
            } => self.set_font_settings(ui.clone(), monospace.clone(), lyrics.clone(), window, cx),
            SettingsAction::CheckUpdates => self.check_updates(true, cx),
        }
    }

    fn set_color_theme(
        &mut self,
        color_theme: ColorTheme,
        light: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = self.preferences.update(cx, |preferences, cx| {
            let selected = if light {
                &mut preferences.settings.light_color_theme
            } else {
                &mut preferences.settings.dark_color_theme
            };
            if *selected == color_theme {
                return false;
            }
            *selected = color_theme;
            cx.notify();
            true
        });
        if !changed {
            return;
        }
        self.preferences
            .update(cx, |preferences, cx| preferences.apply_theme(window, cx));
        self.preferences.read(cx).save();
    }

    fn set_color_theme_mode(
        &mut self,
        mode: ColorThemeMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.preferences.read(cx).settings.color_theme_mode == mode {
            return;
        }
        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.color_theme_mode = mode;
            cx.notify();
        });
        self.preferences
            .update(cx, |preferences, cx| preferences.apply_theme(window, cx));
        self.preferences.read(cx).save();
    }

    fn set_tray_icon_style(&mut self, style: TrayIconStyle, cx: &mut Context<Self>) {
        if self.preferences.read(cx).settings.tray_icon_style == style {
            return;
        }
        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.tray_icon_style = style;
            cx.notify();
        });
        crate::set_tray_icon_style(style.resolve(cx.window_appearance()), cx);
        self.preferences.read(cx).save();
        cx.notify();
    }

    fn set_home_entry(&mut self, entry: HomeEntry, cx: &mut Context<Self>) {
        if self.preferences.read(cx).settings.home_entry == entry {
            return;
        }
        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.home_entry = entry;
            cx.notify();
        });
        self.preferences.read(cx).save();
        cx.notify();
    }

    fn set_check_updates_on_startup(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.preferences.read(cx).settings.check_updates_on_startup == enabled {
            return;
        }
        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.check_updates_on_startup = enabled;
            cx.notify();
        });
        self.preferences.read(cx).save();
        cx.notify();
    }

    fn set_window_decoration(
        &mut self,
        decoration: WindowDecoration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.preferences.read(cx).settings.window_decoration == decoration {
            return;
        }
        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.window_decoration = decoration;
            cx.notify();
        });
        window.request_decorations(match decoration {
            WindowDecoration::Ssd => WindowDecorations::Server,
            WindowDecoration::Csd => WindowDecorations::Client,
        });
        self.preferences.read(cx).save();
        window.set_background_appearance(match window.window_decorations() {
            Decorations::Client { .. } => WindowBackgroundAppearance::Transparent,
            Decorations::Server => WindowBackgroundAppearance::Opaque,
        });
        window.refresh();
        cx.notify();
    }

    fn set_preferred_playback_quality(&mut self, quality: Quality, cx: &mut Context<Self>) {
        if self.preferences.read(cx).settings.playback_quality == quality {
            return;
        }
        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.playback_quality = quality;
            cx.notify();
        });
        self.preferences.read(cx).save();
        cx.notify();
    }

    fn set_audio_cache_limit(&mut self, value: u64, cx: &mut Context<Self>) {
        let current = self.preferences.read(cx).settings.audio_cache_limit_gb;
        if value == current {
            return;
        }

        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.audio_cache_limit_gb = value;
            cx.notify();
        });
        if let Some(cache) = &self.playback.read(cx).audio_cache {
            cache.set_max_size_bytes(audio_cache_limit_bytes(value));
        }
        self.preferences.read(cx).save();
        self.playback
            .update(cx, |playback, _| playback.start_audio_cache_maintenance());
        cx.notify();
    }

    fn set_image_cache_capacity(&mut self, value: usize, cx: &mut Context<Self>) {
        let current = self.preferences.read(cx).settings.image_cache_capacity;
        if value == current {
            return;
        }

        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.image_cache_capacity = value;
            cx.notify();
        });
        self.image_cache
            .update(cx, |cache, _| cache.set_capacity(value));
        self.preferences.read(cx).save();
        cx.notify();
    }

    fn set_navigation_history_limit(&mut self, value: usize, cx: &mut Context<Self>) {
        let current = self.preferences.read(cx).settings.navigation_history_limit;
        if value == current {
            return;
        }

        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.navigation_history_limit = value;
            cx.notify();
        });
        self.browser.update(cx, |browser, cx| {
            browser.navigation_history.set_limit(value);
            browser.page_resource_cache.prune();
            cx.notify();
        });
        self.preferences.read(cx).save();
        cx.notify();
    }

    fn set_scale_settings(&mut self, lyric: u32, spacing: u32, cx: &mut Context<Self>) {
        if lyric == self.preferences.read(cx).settings.lyric_font_scale
            && spacing == self.preferences.read(cx).settings.lyric_line_spacing
        {
            return;
        }

        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.lyric_font_scale = lyric;
            cx.notify();
        });
        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.lyric_line_spacing = spacing;
            cx.notify();
        });
        self.preferences.read(cx).save();
        cx.notify();
    }

    fn set_font_settings(
        &mut self,
        ui: Vec<String>,
        monospace: Vec<String>,
        lyrics: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.ui_font_families = ui;
            preferences.settings.monospace_font_families = monospace;
            preferences.settings.lyric_font_families = lyrics;
            preferences.fonts = design::resolve_fonts(
                &preferences.settings.ui_font_families,
                &preferences.settings.monospace_font_families,
                &preferences.settings.lyric_font_families,
                cx,
            );
            cx.notify();
        });
        self.preferences
            .update(cx, |preferences, cx| preferences.apply_theme(window, cx));
        self.lyrics_view
            .update(cx, |view, cx| view.reset_layout(cx));
        self.preferences.read(cx).save();
        cx.notify();
    }

    fn set_progress_frame_rate(
        &mut self,
        frame_rate: FrameRate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.preferences.read(cx).settings.progress_frame_rate == frame_rate {
            return;
        }
        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.progress_frame_rate = frame_rate;
            cx.notify();
        });
        window.set_inactive_frame_interval(self.inactive_window_frame_interval(cx));
        self.preferences.read(cx).save();
        cx.notify();
    }

    fn set_lyric_highlight_frame_rate(
        &mut self,
        frame_rate: FrameRate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .preferences
            .read(cx)
            .settings
            .lyric_highlight_frame_rate
            == frame_rate
        {
            return;
        }
        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.lyric_highlight_frame_rate = frame_rate;
            cx.notify();
        });
        self.lyrics_view
            .update(cx, |view, _| view.reset_lyric_animation_frames());
        window.set_inactive_frame_interval(self.inactive_window_frame_interval(cx));
        self.preferences.read(cx).save();
        cx.notify();
    }

    fn set_lyric_scroll_frame_rate(
        &mut self,
        frame_rate: FrameRate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.preferences.read(cx).settings.lyric_scroll_frame_rate == frame_rate {
            return;
        }
        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.lyric_scroll_frame_rate = frame_rate;
            cx.notify();
        });
        self.lyrics_view
            .update(cx, |view, _| view.reset_lyric_animation_frames());
        window.set_inactive_frame_interval(self.inactive_window_frame_interval(cx));
        self.preferences.read(cx).save();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{
        AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
        ParentElement as _, Render, StyleRefinement, Styled as _, TestAppContext, Window, div,
        font, prelude::FluentBuilder as _, px,
    };
    use gpui_component::{
        input::{InputEvent, InputState},
        v_flex,
    };

    use super::{Preferences, SettingsAction, SettingsPage, SettingsTab};
    use crate::app::{
        RunShortcut, account::Account, bind_shortcuts, navigation_view::NavigationView,
    };
    use crate::design::{AppFonts, ColorTheme};
    use crate::settings::{
        AppSettings, LyricTransitionCurve, ShortcutAction, Shortcuts, UiFontScale,
    };

    fn new_settings_page(
        preferences: Entity<Preferences>,
        window: &mut Window,
        cx: &mut Context<SettingsPage>,
    ) -> SettingsPage {
        SettingsPage::new(
            preferences,
            cx.new(|_| false),
            SettingsTab::Appearance,
            px(0.),
            window,
            cx,
        )
    }

    struct TestSettingsPage {
        page: Entity<SettingsPage>,
        navigation: Option<Entity<NavigationView>>,
        window_focus: Option<FocusHandle>,
    }

    impl Render for TestSettingsPage {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            v_flex()
                .size_full()
                .when_some(self.window_focus.as_ref(), |this, focus| {
                    this.track_focus(focus)
                        .key_context("LyruneShortcuts Browsing")
                })
                .child(self.navigation.clone().map_or_else(
                    || div().h(px(72.)).flex_shrink_0().into_any_element(),
                    IntoElement::into_any_element,
                ))
                .child(
                    self.page
                        .clone()
                        .cached(StyleRefinement::default().flex_1().w_full().min_h_0()),
                )
                .child(div().h(px(112.)).flex_shrink_0())
        }
    }

    #[gpui::test]
    fn test_record_shortcut(cx: &mut TestAppContext) {
        let defaults = Shortcuts::default();
        let dispatched = Rc::new(Cell::new(None));
        let pressed = dispatched.clone();
        cx.update(|cx| {
            gpui_component::init(cx);
            bind_shortcuts(&defaults, None, cx);
            cx.on_action(move |action: &RunShortcut, _| pressed.set(Some(action.0)));
        });
        let preferences = cx.new(|_| Preferences {
            settings: AppSettings::default(),
            fonts: AppFonts {
                ui: font(".SystemUIFont"),
                monospace: font(".SystemUIFont"),
                lyrics: font(".SystemUIFont"),
            },
            color_theme: ColorTheme::default(),
            writer: None,
        });
        let account = cx.new(|_| Account::new(None, String::new()));
        let (host, cx) = cx.add_window_view(|window, cx| {
            let search = cx.new(|cx| InputState::new(window, cx));
            let window_focus = cx.focus_handle();
            window_focus.focus(window, cx);
            let focus = window_focus.clone();
            cx.on_focus_lost(window, move |_, window, cx| focus.focus(window, cx))
                .detach();
            TestSettingsPage {
                window_focus: Some(window_focus),
                navigation: Some(cx.new(|cx| NavigationView::new(account, search, cx))),
                page: cx.new(|cx| new_settings_page(preferences, window, cx)),
            }
        });
        let page = host.read_with(cx, |host, _| host.page.clone());
        let changes = Rc::new(std::cell::RefCell::new(Vec::new()));
        let received = changes.clone();
        let previous = defaults.clone();
        let _subscription = cx.update(|_, cx| {
            cx.subscribe(&page, move |_, event: &SettingsAction, cx| {
                if let SettingsAction::Shortcuts(shortcuts) = event {
                    bind_shortcuts(shortcuts, Some(&previous), cx);
                    received.borrow_mut().push(shortcuts.clone());
                }
            })
        });
        cx.simulate_resize(gpui::size(px(1080.), px(2400.)));
        let appearance = cx.debug_bounds("外观").unwrap().center();
        cx.simulate_mouse_down(appearance, gpui::MouseButton::Left, gpui::Modifiers::none());
        let tab_focus = cx.update(|window, cx| window.focused(cx).unwrap());
        cx.simulate_mouse_up(appearance, gpui::MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_keystrokes("ctrl-,");
        assert_eq!(dispatched.take(), Some(ShortcutAction::OpenSettings));
        cx.simulate_keystrokes("space");
        assert_eq!(dispatched.take(), Some(ShortcutAction::TogglePlayback));
        assert!(!cx.update(|window, _| tab_focus.is_focused(window)));

        cx.update(|window, cx| tab_focus.focus(window, cx));
        cx.simulate_keystrokes("end enter");
        let other_focus = cx.update(|window, cx| window.focused(cx).unwrap());
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        assert!(cx.update(|window, _| other_focus.is_focused(window)));
        let action = ShortcutAction::NextTrack;
        let description = cx.debug_bounds("shortcut-description-下一首").unwrap();
        cx.simulate_click(
            gpui::point(description.left() + px(8.), description.center().y),
            gpui::Modifiers::none(),
        );
        assert!(page.read_with(cx, |page, _| page.shortcut_recording.is_none()));
        let bounds = cx.debug_bounds(action.label()).unwrap();
        let recorder = page.read_with(cx, |page, _| page.shortcut_focus.clone());
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        assert!(page.read_with(cx, |page, _| page.shortcut_recording.is_some()));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_mouse_down(
            bounds.center(),
            gpui::MouseButton::Left,
            gpui::Modifiers::none(),
        );
        assert!(cx.update(|window, _| recorder.is_focused(window)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_mouse_up(
            bounds.center(),
            gpui::MouseButton::Left,
            gpui::Modifiers::none(),
        );
        assert!(page.read_with(cx, |page, _| page.shortcut_recording.is_none()));
        assert!(!cx.update(|window, _| recorder.is_focused(window)));
        cx.simulate_keystrokes(defaults.binding(action).unwrap());
        assert_eq!(dispatched.take(), Some(action));
        assert!(changes.borrow().is_empty());

        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.simulate_keystrokes("left");
        assert!(changes.borrow().is_empty());
        assert!(page.read_with(cx, |page, _| {
            page.shortcut_error
                .as_ref()
                .is_some_and(|(target, _)| *target == action)
        }));
        assert_eq!(cx.debug_bounds(action.label()), Some(bounds));

        let button = bounds.center();
        cx.simulate_click(button, gpui::Modifiers::none());
        cx.simulate_keystrokes("ctrl-k");
        assert_eq!(dispatched.get(), None);
        assert_eq!(changes.borrow().len(), 1);
        assert_eq!(changes.borrow()[0].binding(action), Some("ctrl-k"));

        cx.simulate_keystrokes("ctrl-k");
        assert_eq!(dispatched.get(), Some(action));
        assert_eq!(changes.borrow().len(), 1);
    }

    #[gpui::test]
    fn test_number_settings_commit_on_step(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let preferences = cx.new(|_| Preferences {
            settings: AppSettings::default(),
            fonts: AppFonts {
                ui: font(".SystemUIFont"),
                monospace: font(".SystemUIFont"),
                lyrics: font(".SystemUIFont"),
            },
            color_theme: ColorTheme::default(),
            writer: None,
        });
        let (page, cx) =
            cx.add_window_view(|window, cx| new_settings_page(preferences, window, cx));
        cx.simulate_resize(gpui::size(px(1080.), px(2400.)));
        let actions = Rc::new(std::cell::RefCell::new(Vec::new()));
        let received = actions.clone();
        let _subscription = cx.update(|_, cx| {
            cx.subscribe(&page, move |_, event: &SettingsAction, _| {
                let value = match event {
                    SettingsAction::AudioCacheLimit(value) => *value,
                    SettingsAction::ImageCacheCapacity(value)
                    | SettingsAction::HistoryLimit(value) => *value as u64,
                    SettingsAction::Scale { lyric, spacing } => u64::from((*lyric).max(*spacing)),
                    _ => return,
                };
                received.borrow_mut().push(value);
            })
        });
        let inputs = page.read_with(cx, |page, _| {
            vec![
                (
                    "缓存上限",
                    page.settings_inputs.audio_cache_limit.clone(),
                    1,
                    SettingsTab::Playback,
                ),
                (
                    "图片缓存",
                    page.settings_inputs.image_cache_capacity.clone(),
                    1,
                    SettingsTab::Performance,
                ),
                (
                    "历史页面",
                    page.settings_inputs.navigation_history_limit.clone(),
                    1,
                    SettingsTab::Performance,
                ),
                (
                    "字号",
                    page.settings_inputs.lyric_font_scale.clone(),
                    10,
                    SettingsTab::Lyrics,
                ),
                (
                    "行距",
                    page.settings_inputs.lyric_line_spacing.clone(),
                    10,
                    SettingsTab::Lyrics,
                ),
            ]
        });
        for (label, input, step, tab) in inputs {
            let initial = if step == 10 { 100 } else { 90 };
            page.update(cx, |page, cx| {
                page.tab = tab;
                cx.notify();
            });
            cx.update(|window, cx| {
                input.update(cx, |input, cx| {
                    input.set_value(initial.to_string(), window, cx)
                })
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            actions.borrow_mut().clear();
            let bounds = cx.debug_bounds(label).unwrap();
            let increment = gpui::point(bounds.right() - px(16.), bounds.center().y);
            cx.simulate_click(increment, gpui::Modifiers::none());
            cx.run_until_parked();
            assert_eq!(
                input.read_with(cx, |input, _| input.value().to_string()),
                (initial + step).to_string()
            );
            assert_eq!(*actions.borrow(), vec![initial + step]);
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.simulate_click(
                gpui::point(bounds.left() + px(16.), bounds.center().y),
                gpui::Modifiers::none(),
            );
            cx.run_until_parked();
            assert_eq!(*actions.borrow(), vec![initial + step, initial]);
        }
        actions.borrow_mut().clear();
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("150");
        assert!(actions.borrow().is_empty());
        cx.simulate_keystrokes("enter");
        assert_eq!(*actions.borrow(), vec![150]);
    }

    #[gpui::test]
    fn test_ui_font_scale(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let preferences = cx.new(|_| Preferences {
            settings: AppSettings::default(),
            fonts: AppFonts {
                ui: font(".SystemUIFont"),
                monospace: font(".SystemUIFont"),
                lyrics: font(".SystemUIFont"),
            },
            color_theme: ColorTheme::default(),
            writer: None,
        });
        let (host, cx) = cx.add_window_view(|window, cx| TestSettingsPage {
            page: cx.new(|cx| new_settings_page(preferences.clone(), window, cx)),
            navigation: None,
            window_focus: None,
        });
        let page = host.read_with(cx, |host, _| host.page.clone());
        let _subscription = cx.update(|window, cx| {
            preferences.update(cx, |_, cx| {
                cx.subscribe_in(
                    &page,
                    window,
                    |prefs, _, action: &SettingsAction, window, cx| {
                        if let SettingsAction::UiFontScale(scale) = action {
                            prefs.set_ui_font_scale(*scale, window, cx);
                        }
                    },
                )
            })
        });
        cx.simulate_resize(gpui::size(px(1280.), px(1500.)));
        let rem = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.rem_size()
        });
        let tab = cx.debug_bounds("外观").unwrap();
        let control = cx.debug_bounds("标题").unwrap();
        for (label, expected) in [
            ("标题", (130, 100, 100)),
            ("正文", (130, 130, 100)),
            ("小字", (130, 130, 130)),
        ] {
            for _ in 0..3 {
                let bounds = cx.debug_bounds(label).unwrap();
                cx.simulate_click(
                    gpui::point(bounds.right() - px(16.), bounds.center().y),
                    gpui::Modifiers::none(),
                );
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
            }
            let scale = preferences.read_with(cx, |p, _| p.settings.ui_font_scale);
            assert_eq!((scale.title, scale.body, scale.small), expected);
            assert_eq!(cx.debug_bounds(label).unwrap().size, control.size);
        }
        let enlarged = cx.debug_bounds("外观").unwrap();
        assert!(enlarged.top() > tab.top());
        assert!(enlarged.size.width > tab.size.width);
        assert_eq!(cx.update(|window, _| window.rem_size()), rem);
        let reset = cx.debug_bounds("reset-ui-font-scale").unwrap();
        cx.simulate_click(reset.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(cx.debug_bounds("外观"), Some(tab));
        preferences.read_with(cx, |p, _| {
            assert_eq!(p.settings.ui_font_scale, UiFontScale::default());
            assert_eq!(p.settings.lyric_font_scale, 100);
        });
    }

    #[gpui::test]
    fn test_player_surface_controls(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let preferences = cx.new(|_| Preferences {
            settings: AppSettings::default(),
            fonts: AppFonts {
                ui: font(".SystemUIFont"),
                monospace: font(".SystemUIFont"),
                lyrics: font(".SystemUIFont"),
            },
            color_theme: ColorTheme::default(),
            writer: None,
        });
        let (page, cx) =
            cx.add_window_view(|window, cx| new_settings_page(preferences.clone(), window, cx));
        let slider = page.update(cx, |page, cx| {
            page.tab = SettingsTab::Lyrics;
            cx.notify();
            page.settings_inputs.acrylic_opacity.clone()
        });
        let saved = preferences.clone();
        let _subscription = cx.update(|_, cx| {
            cx.subscribe(&page, move |_, event: &SettingsAction, cx| {
                if let SettingsAction::PlayerSurface(surface) = event {
                    saved.update(cx, |prefs, cx| {
                        prefs.settings.lyric_player_surface = *surface;
                        cx.notify();
                    });
                }
            })
        });
        cx.simulate_resize(gpui::size(px(800.), px(1200.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let acrylic = cx.debug_bounds("亚克力").unwrap();
        cx.simulate_click(acrylic.center(), gpui::Modifiers::none());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| {
            slider.update(cx, |state, cx| {
                state.set_value(68., window, cx);
                cx.emit(gpui_component::slider::SliderEvent::Release(68_f32.into()));
            })
        });
        let surface = preferences.read_with(cx, |prefs, _| prefs.settings.lyric_player_surface);
        assert_eq!(surface.acrylic_opacity, 68);
        for label in ["磨砂玻璃", "纯色", "亚克力"] {
            let bounds = cx.debug_bounds(label).unwrap();
            cx.simulate_click(bounds.center(), gpui::Modifiers::none());
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        let surface = preferences.read_with(cx, |prefs, _| prefs.settings.lyric_player_surface);
        assert_eq!(surface.material, crate::settings::PlayerMaterial::Acrylic);
        assert_eq!(surface.acrylic_opacity, 68);
        assert_eq!(surface.frosted_opacity, 50);
    }

    #[gpui::test]
    fn test_lyric_transition_controls(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let preferences = cx.new(|_| Preferences {
            settings: serde_json::from_str(r#"{"lyric_player_bar":"auto-hide"}"#).unwrap(),
            fonts: AppFonts {
                ui: font(".SystemUIFont"),
                monospace: font(".SystemUIFont"),
                lyrics: font(".SystemUIFont"),
            },
            color_theme: ColorTheme::default(),
            writer: None,
        });
        let (page, cx) =
            cx.add_window_view(|window, cx| new_settings_page(preferences.clone(), window, cx));
        let input = page.update(cx, |page, cx| {
            page.tab = SettingsTab::Lyrics;
            cx.notify();
            page.settings_inputs.lyric_transition_duration.clone()
        });
        let saved = preferences.clone();
        let _subscription = cx.update(|_, cx| {
            cx.subscribe(&page, move |_, event: &SettingsAction, cx| {
                if let SettingsAction::LyricPlayerDuration(value) = event {
                    saved.update(cx, |prefs, _| {
                        prefs.settings.lyric_player_duration_ms = *value
                    });
                }
                if let SettingsAction::LyricTransition(value) = event {
                    saved.update(cx, |prefs, cx| {
                        prefs.settings.lyric_transition = *value;
                        cx.notify();
                    });
                }
            })
        });
        cx.simulate_resize(gpui::size(px(800.), px(1000.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("二次缓出").is_none());
        let bar_input = page.read_with(cx, |page, _| {
            page.settings_inputs.lyric_player_duration.clone()
        });
        cx.update(|window, cx| {
            bar_input.update(cx, |input, cx| {
                input.set_value("175", window, cx);
                cx.emit(InputEvent::Blur);
            })
        });
        assert_eq!(
            preferences.read_with(cx, |p, _| p.settings.lyric_transition.duration_ms),
            480
        );
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.set_value("100", window, cx);
                cx.emit(InputEvent::Blur);
            })
        });
        let options = cx.debug_bounds("animation-options").unwrap();
        cx.simulate_click(options.center(), gpui::Modifiers::none());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let curve = cx.debug_bounds("二次缓出").unwrap();
        cx.simulate_click(curve.center(), gpui::Modifiers::none());
        let transition = preferences.read_with(cx, |p, _| p.settings.lyric_transition);
        assert_eq!(transition.curve, LyricTransitionCurve::EaseOutQuad);
        assert_eq!(transition.duration_ms, 100);
        assert_eq!(
            preferences.read_with(cx, |p, _| p.settings.lyric_player_duration_ms),
            175
        );
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.set_value("0", window, cx);
                cx.emit(InputEvent::Blur);
            })
        });
        assert_eq!(
            preferences.read_with(cx, |p, _| p.settings.lyric_transition.duration_ms),
            0
        );
    }

    #[gpui::test]
    fn test_lyric_background_settings(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let preferences = cx.new(|_| Preferences {
            settings: AppSettings::default(),
            fonts: AppFonts {
                ui: font(".SystemUIFont"),
                monospace: font(".SystemUIFont"),
                lyrics: font(".SystemUIFont"),
            },
            color_theme: ColorTheme::default(),
            writer: None,
        });
        let (page, cx) =
            cx.add_window_view(|window, cx| new_settings_page(preferences, window, cx));
        cx.simulate_resize(gpui::size(px(1080.), px(3000.)));
        cx.update(|window, _| window.activate_window());
        page.update(cx, |page, cx| {
            page.tab = SettingsTab::Lyrics;
            cx.notify();
        });
        let actions = Rc::new(std::cell::RefCell::new(Vec::new()));
        let received = actions.clone();
        let _subscription = cx.update(|_, cx| {
            cx.subscribe(&page, move |_, event: &SettingsAction, _| {
                if let SettingsAction::LyricBackground {
                    glow_percent,
                    blur_percent,
                } = event
                {
                    received.borrow_mut().push((*blur_percent, *glow_percent));
                }
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let glow_bounds = cx.debug_bounds("浓度").unwrap();
        let blur_bounds = cx.debug_bounds("模糊").unwrap();
        assert_eq!(glow_bounds.top(), blur_bounds.top());
        assert!(glow_bounds.right() < blur_bounds.left());
        for (bounds, expected) in [(glow_bounds, (15, 70)), (blur_bounds, (16, 70))] {
            cx.simulate_click(
                gpui::point(bounds.right() - px(16.), bounds.center().y),
                gpui::Modifiers::none(),
            );
            cx.run_until_parked();
            assert_eq!(actions.borrow().last(), Some(&expected));
        }
        let blur = page.read_with(cx, |page, _| {
            page.settings_inputs.lyric_background_blur.clone()
        });
        cx.update(|window, cx| blur.update(cx, |input, cx| input.focus(window, cx)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        actions.borrow_mut().clear();
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("3");
        assert!(actions.borrow().is_empty());
        cx.simulate_keystrokes("enter");
        assert_eq!(actions.borrow().last(), Some(&(3, 70)));
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("6");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let glow = page.read_with(cx, |page, cx| {
            assert_eq!(
                page.settings_inputs.lyric_background_blur.read(cx).value(),
                "6"
            );
            page.settings_inputs.lyric_glow.clone()
        });
        cx.update(|window, cx| glow.update(cx, |input, cx| input.focus(window, cx)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        assert_eq!(actions.borrow().last(), Some(&(6, 70)));
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("0");
        cx.simulate_keystrokes("enter");
        assert_eq!(actions.borrow().last(), Some(&(6, 0)));
    }

    #[gpui::test]
    fn test_settings_cache_and_window_binding(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let preferences = cx.new(|_| Preferences {
            settings: AppSettings::default(),
            fonts: AppFonts {
                ui: font(".SystemUIFont"),
                monospace: font(".SystemUIFont"),
                lyrics: font(".SystemUIFont"),
            },
            color_theme: ColorTheme::default(),
            writer: None,
        });
        let (host, cx) = cx.add_window_view(|window, cx| TestSettingsPage {
            page: cx.new(|cx| new_settings_page(preferences.clone(), window, cx)),
            navigation: None,
            window_focus: None,
        });
        let page = host.read_with(cx, |host, _| host.page.clone());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let before = page.read_with(cx, |page, _| page.render_count);
        let expected_bottom = cx.update(|window, _| window.viewport_size().height - px(112.));
        page.read_with(cx, |page, _| {
            assert_eq!(
                page.settings_scroll_handle.bounds().bottom(),
                expected_bottom
            )
        });
        for _ in 0..3 {
            host.update(cx, |_, cx| cx.notify());
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        assert_eq!(page.read_with(cx, |page, _| page.render_count), before);
        preferences.update(cx, |preferences, cx| {
            preferences.settings.progress_frame_rate = crate::settings::FrameRate::Fps90;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(page.read_with(cx, |page, _| page.render_count) > before);

        page.update(cx, |page, cx| {
            page.settings_scroll_handle
                .set_offset(gpui::point(px(0.), px(-650.)));
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let scrolled = page.read_with(cx, |page, _| page.render_count);
        for _ in 0..3 {
            host.update(cx, |_, cx| cx.notify());
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        assert_eq!(page.read_with(cx, |page, _| page.render_count), scrolled);

        let events = Rc::new(Cell::new(0));
        let received = events.clone();
        let sync = Rc::new(Cell::new(None));
        let requested = sync.clone();
        let _subscription = cx.update(|_, cx| {
            cx.subscribe(&page, move |_, event: &SettingsAction, _| match event {
                SettingsAction::AudioCacheLimit(12) => received.set(received.get() + 1),
                SettingsAction::SyncPlaybackHistory(enabled) => requested.set(Some(*enabled)),
                _ => {}
            })
        });
        cx.update(|window, cx| {
            page.update(cx, |page, cx| {
                page.attach_window(window, cx);
                page.attach_window(window, cx);
                page.settings_inputs
                    .audio_cache_limit
                    .update(cx, |input, cx| {
                        input.set_value("12", window, cx);
                        cx.emit(InputEvent::Blur);
                    });
            })
        });
        cx.run_until_parked();
        assert_eq!(events.get(), 1);
        // 页面只发出提交意图，草稿输入不会自行覆盖共享配置。
        assert_ne!(
            preferences.read_with(cx, |preferences, _| preferences
                .settings
                .audio_cache_limit_gb),
            12
        );

        let previous = cx.update(|window, cx| {
            page.update(cx, |page, cx| {
                page.settings_inputs.ui_font.update(cx, |input, cx| {
                    input.set_value("Draft Font, ", window, cx);
                });
                page.settings_inputs.ui_font.downgrade()
            })
        });
        cx.update(|window, _| window.remove_window());
        let (_, cx) = cx.cx.add_window_view(|window, cx| {
            page.update(cx, |page, cx| page.attach_window(window, cx));
            window.activate_window();
            TestSettingsPage {
                page: page.clone(),
                navigation: None,
                window_focus: None,
            }
        });
        cx.simulate_resize(gpui::size(px(1080.), px(2400.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        page.update(cx, |page, cx| {
            page.tab = SettingsTab::Playback;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let input = page.read_with(cx, |page, cx| {
            assert_eq!(
                page.settings_inputs.ui_font.read(cx).value(),
                "Draft Font, "
            );
            assert_eq!(
                page.settings_inputs.audio_cache_limit.read(cx).value(),
                "12"
            );
            page.settings_inputs.audio_cache_limit.clone()
        });
        assert_eq!(
            previous.upgrade(),
            Some(page.read_with(cx, |page, _| page.settings_inputs.ui_font.clone()))
        );
        let bounds = input.read_with(cx, |input, _| input.input_bounds());
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();
        assert_eq!(events.get(), 2);

        let switch = cx.debug_bounds("sync-playback-history").unwrap().center();
        cx.simulate_click(switch, gpui::Modifiers::none());
        assert_eq!(sync.take(), Some(false));
        preferences.update(cx, |preferences, cx| {
            preferences.settings.sync_playback_history = false;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_click(switch, gpui::Modifiers::none());
        assert_eq!(sync.take(), Some(true));
    }
}
