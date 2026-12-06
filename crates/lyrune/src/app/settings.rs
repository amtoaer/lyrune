//! 设置页面及偏好的即时生效；序列化格式、默认值和磁盘保存由 crate::settings 管理。

use std::borrow::Cow;

use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState, MaskPattern, NumberInput, NumberInputEvent},
    kbd::Kbd,
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    tab::{Tab, TabBar},
    v_flex,
};
use lyrune_api::Quality;

use super::preferences::Preferences;
use super::{LyruneView, bind_shortcuts, home_content_width, page_horizontal_padding};
use crate::cache::audio_cache_limit_bytes;
use crate::design::{self, ColorTheme};
use crate::settings::{
    AppSettings, ColorThemeMode, FrameRate, HomeEntry, Language, MAX_IMAGE_CACHE_CAPACITY,
    MAX_LYRIC_BACKGROUND_BLUR_PERCENT, MAX_LYRIC_BACKGROUND_CONTRAST_LC, MAX_LYRIC_SCALE_PERCENT,
    MAX_NAVIGATION_HISTORY_LIMIT, MIN_SCALE_PERCENT, ShortcutAction, Shortcuts, TrayIconStyle,
    WindowDecoration, default_lyric_font_families, default_monospace_font_families,
    default_ui_font_families, parse_font_families, parse_shortcut,
};

const UI_FONT_EXAMPLE: &str = "Inter, Noto Sans CJK SC";
const MONOSPACE_FONT_EXAMPLE: &str = "JetBrains Mono, Noto Sans Mono";
const LYRIC_FONT_EXAMPLE: &str = "LXGW WenKai, Noto Sans CJK JP";

struct SettingsInputs {
    ui_font: Entity<InputState>,
    monospace_font: Entity<InputState>,
    lyric_font: Entity<InputState>,
    audio_cache_limit: Entity<InputState>,
    image_cache_capacity: Entity<InputState>,
    navigation_history_limit: Entity<InputState>,
    lyric_font_scale: Entity<InputState>,
    lyric_line_spacing: Entity<InputState>,
    lyric_background_max_delta_e: Entity<InputState>,
    lyric_background_chroma: Entity<InputState>,
    lyric_tint: Entity<InputState>,
    lyric_background_contrast_lc: Entity<InputState>,
    lyric_background_blur: Entity<InputState>,
}

impl SettingsInputs {
    fn new(settings: &AppSettings, window: &mut Window, cx: &mut App) -> Self {
        let ui_font_input = cx.new(|cx| {
            InputState::new(window, cx).default_value(settings.ui_font_families.join(", "))
        });
        let monospace_font_input = cx.new(|cx| {
            InputState::new(window, cx).default_value(settings.monospace_font_families.join(", "))
        });
        let lyric_font_input = cx.new(|cx| {
            InputState::new(window, cx).default_value(settings.lyric_font_families.join(", "))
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
        let lyric_background_max_delta_e_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(settings.lyric_background_max_delta_e.to_string())
                .mask_pattern(MaskPattern::Number {
                    separator: None,
                    fraction: Some(2),
                })
                .validate(|value, _| value.parse::<f32>().is_ok_and(f32::is_finite))
                .min(0.)
                .max(1.)
        });
        let lyric_background_chroma_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(settings.lyric_background_chroma.to_string())
                .mask_pattern(MaskPattern::Number {
                    separator: None,
                    fraction: Some(2),
                })
                .validate(|value, _| value.parse::<f32>().is_ok_and(f32::is_finite))
                .min(0.)
                .max(0.4)
        });
        let lyric_tint_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(settings.lyric_tint_percent.to_string())
                .mask_pattern(MaskPattern::Number {
                    separator: None,
                    fraction: None,
                })
                .validate(|value, _| value.parse::<u32>().is_ok())
                .min(0.)
                .max(100.)
        });
        let lyric_background_contrast_lc_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(settings.lyric_background_contrast_lc.to_string())
                .mask_pattern(MaskPattern::Number {
                    separator: None,
                    fraction: Some(1),
                })
                .validate(|value, _| value.parse::<f32>().is_ok_and(f32::is_finite))
                .min(0.)
                .max(f64::from(MAX_LYRIC_BACKGROUND_CONTRAST_LC))
        });
        let lyric_background_blur_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(settings.lyric_background_blur_percent.to_string())
                .mask_pattern(MaskPattern::Number {
                    separator: None,
                    fraction: None,
                })
                .validate(|value, _| value.parse::<u32>().is_ok())
                .min(1.)
                .max(MAX_LYRIC_BACKGROUND_BLUR_PERCENT as f64)
        });
        let inputs = Self {
            ui_font: ui_font_input,
            monospace_font: monospace_font_input,
            lyric_font: lyric_font_input,
            audio_cache_limit: audio_cache_limit_input,
            image_cache_capacity: image_cache_capacity_input,
            navigation_history_limit: navigation_history_limit_input,
            lyric_font_scale: lyric_font_scale_input,
            lyric_line_spacing: lyric_line_spacing_input,
            lyric_background_max_delta_e: lyric_background_max_delta_e_input,
            lyric_background_chroma: lyric_background_chroma_input,
            lyric_tint: lyric_tint_input,
            lyric_background_contrast_lc: lyric_background_contrast_lc_input,
            lyric_background_blur: lyric_background_blur_input,
        };
        inputs.refresh_placeholders(window, cx);
        inputs
    }

    fn refresh_placeholders(&self, window: &mut Window, cx: &mut App) {
        for (input, example) in [
            (&self.ui_font, UI_FONT_EXAMPLE),
            (&self.monospace_font, MONOSPACE_FONT_EXAMPLE),
            (&self.lyric_font, LYRIC_FONT_EXAMPLE),
        ] {
            input.update(cx, |input, cx| {
                input.set_placeholder(t!("settings.font_example", fonts = example), window, cx)
            });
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

pub(super) enum SettingsAction {
    ColorTheme {
        theme: ColorTheme,
        light: bool,
    },
    ThemeMode(ColorThemeMode),
    TrayIcon(TrayIconStyle),
    Language(Language),
    HomeEntry(HomeEntry),
    CheckOnStartup(bool),
    WindowDecoration(WindowDecoration),
    Quality(Quality),
    ProgressRate(FrameRate),
    HighlightRate(FrameRate),
    ScrollRate(FrameRate),
    AudioCacheLimit(u64),
    ImageCacheCapacity(usize),
    HistoryLimit(usize),
    Shortcuts(Shortcuts),
    Scale {
        lyric: u32,
        spacing: u32,
    },
    LyricBackground {
        max_delta_e: f32,
        chroma: f32,
        tint_percent: u32,
        contrast: f32,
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
enum SettingsTab {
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

    fn label(self) -> Cow<'static, str> {
        match self {
            Self::Appearance => t!("settings.tab_appearance"),
            Self::Playback => t!("settings.tab_playback"),
            Self::Lyrics => t!("settings.tab_lyrics"),
            Self::Performance => t!("settings.tab_performance"),
            Self::Other => t!("settings.tab_other"),
        }
    }
}

impl ShortcutAction {
    fn id(self) -> &'static str {
        match self {
            Self::NavigateBack => "shortcut-navigate-back",
            Self::NavigateForward => "shortcut-navigate-forward",
            Self::TogglePlayback => "shortcut-toggle-playback",
            Self::SeekBackward => "shortcut-seek-backward",
            Self::SeekForward => "shortcut-seek-forward",
            Self::PreviousTrack => "shortcut-previous-track",
            Self::NextTrack => "shortcut-next-track",
        }
    }

    fn label(self) -> Cow<'static, str> {
        match self {
            Self::NavigateBack => t!("shortcut.navigate_back"),
            Self::NavigateForward => t!("shortcut.navigate_forward"),
            Self::TogglePlayback => t!("shortcut.toggle_playback"),
            Self::SeekBackward => t!("shortcut.seek_backward"),
            Self::SeekForward => t!("shortcut.seek_forward"),
            Self::PreviousTrack => t!("player.previous"),
            Self::NextTrack => t!("player.next"),
        }
    }
}

pub(super) struct SettingsPage {
    preferences: Entity<Preferences>,
    settings_inputs: SettingsInputs,
    settings_scroll_handle: ScrollHandle,
    tab: SettingsTab,
    shortcut_focus: FocusHandle,
    shortcut_recording: Option<(ShortcutAction, Subscription)>,
    shortcut_error: Option<(ShortcutAction, String)>,
    pub(super) update_check_in_progress: bool,
    _preferences_subscription: Subscription,
    _input_subscriptions: Vec<Subscription>,
    #[cfg(test)]
    render_count: usize,
}

impl EventEmitter<SettingsAction> for SettingsPage {}

impl SettingsPage {
    pub(super) fn new(
        preferences: Entity<Preferences>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings_inputs = preferences.update(cx, |preferences, cx| {
            SettingsInputs::new(&preferences.settings, window, cx)
        });
        let subscription = cx.observe(&preferences, |_, _, cx| cx.notify());
        Self {
            preferences,
            settings_inputs,
            settings_scroll_handle: ScrollHandle::new(),
            tab: SettingsTab::Appearance,
            shortcut_focus: cx.focus_handle(),
            shortcut_recording: None,
            shortcut_error: None,
            update_check_in_progress: false,
            _preferences_subscription: subscription,
            _input_subscriptions: Vec::new(),
            #[cfg(test)]
            render_count: 0,
        }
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
            &self.settings_inputs.lyric_font_scale,
            &self.settings_inputs.lyric_line_spacing,
            &self.settings_inputs.lyric_background_max_delta_e,
            &self.settings_inputs.lyric_background_chroma,
            &self.settings_inputs.lyric_tint,
            &self.settings_inputs.lyric_background_contrast_lc,
            &self.settings_inputs.lyric_background_blur,
        ] {
            input.update(cx, |input, cx| input.attach_window(window, cx));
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
                &self.settings_inputs.lyric_background_max_delta_e,
                0.01,
                0.,
                Self::apply_lyric_background_settings,
            ),
            (
                &self.settings_inputs.lyric_background_chroma,
                0.01,
                0.,
                Self::apply_lyric_background_settings,
            ),
            (
                &self.settings_inputs.lyric_tint,
                5.,
                0.,
                Self::apply_lyric_background_settings,
            ),
            (
                &self.settings_inputs.lyric_background_contrast_lc,
                1.,
                0.,
                Self::apply_lyric_background_settings,
            ),
            (
                &self.settings_inputs.lyric_background_blur,
                1.,
                1.,
                Self::apply_lyric_background_settings,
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
                if let Some(binding) = parse_shortcut(&key.unparse()) {
                    let mut shortcuts = this.preferences.read(cx).settings.shortcuts.clone();
                    if let Some(conflict) = ShortcutAction::ALL.into_iter().find(|&other| {
                        other != action && shortcuts.binding(other) == Some(binding.as_str())
                    }) {
                        this.shortcut_error = Some((
                            action,
                            t!("shortcut.in_use", action = conflict.label()).into_owned(),
                        ));
                    } else {
                        shortcuts.set_binding(action, Some(binding));
                        cx.emit(SettingsAction::Shortcuts(shortcuts));
                    }
                } else {
                    this.shortcut_error = Some((action, t!("shortcut.unsupported").into_owned()));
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
        let max_delta_e = self
            .settings_inputs
            .lyric_background_max_delta_e
            .read(cx)
            .value()
            .parse::<f32>()
            .ok()
            .filter(|value| value.is_finite())
            .unwrap_or(settings.lyric_background_max_delta_e)
            .clamp(0., 1.);
        let chroma = self
            .settings_inputs
            .lyric_background_chroma
            .read(cx)
            .value()
            .parse::<f32>()
            .ok()
            .filter(|value| value.is_finite())
            .unwrap_or(settings.lyric_background_chroma)
            .clamp(0., 0.4);
        let tint_percent = self
            .settings_inputs
            .lyric_tint
            .read(cx)
            .value()
            .parse::<u32>()
            .unwrap_or(settings.lyric_tint_percent)
            .min(100);
        let contrast = self
            .settings_inputs
            .lyric_background_contrast_lc
            .read(cx)
            .value()
            .parse::<f32>()
            .ok()
            .filter(|value| value.is_finite())
            .unwrap_or(settings.lyric_background_contrast_lc)
            .clamp(0., MAX_LYRIC_BACKGROUND_CONTRAST_LC);
        let blur_percent = self
            .settings_inputs
            .lyric_background_blur
            .read(cx)
            .value()
            .parse::<u32>()
            .unwrap_or(settings.lyric_background_blur_percent)
            .clamp(1, MAX_LYRIC_BACKGROUND_BLUR_PERCENT);
        for (input, value) in [
            (
                &self.settings_inputs.lyric_background_max_delta_e,
                max_delta_e.to_string(),
            ),
            (
                &self.settings_inputs.lyric_background_chroma,
                chroma.to_string(),
            ),
            (&self.settings_inputs.lyric_tint, tint_percent.to_string()),
            (
                &self.settings_inputs.lyric_background_contrast_lc,
                contrast.to_string(),
            ),
            (
                &self.settings_inputs.lyric_background_blur,
                blur_percent.to_string(),
            ),
        ] {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        cx.emit(SettingsAction::LyricBackground {
            max_delta_e,
            chroma,
            tint_percent,
            contrast,
            blur_percent,
        });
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

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.render_count += 1;
        }
        let compact = window.viewport_size().width < px(1120.);
        let narrow = window.viewport_size().width < px(900.);
        let theme = cx.theme().clone();
        let tab = self.tab;
        let settings = &self.preferences.read(cx).settings;
        let font_field =
            |label: Cow<'static, str>, detail: Cow<'static, str>, input: &Entity<InputState>| {
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_baseline()
                            .gap_2()
                            .child(div().text_sm().font_medium().child(label.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(detail),
                            ),
                    )
                    .child(Input::new(input).w_full().h(px(40.)).aria_label(label))
            };
        let number_setting = |label: Cow<'static, str>,
                              detail: Cow<'static, str>,
                              input: &Entity<InputState>,
                              suffix: Cow<'static, str>,
                              divided: bool,
                              grouped: bool| {
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_6()
                .when(divided, |this| {
                    this.pt_4().border_t_1().border_color(theme.border)
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .when(grouped, |this| this.text_sm())
                                .font_medium()
                                .child(label),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(detail),
                        ),
                )
                .child(
                    NumberInput::new(input)
                        .flex_none()
                        .w(px(140.))
                        .h(px(40.))
                        .suffix(
                            div()
                                .pr_2()
                                .text_sm()
                                .text_color(theme.secondary_foreground)
                                .child(suffix),
                        ),
                )
        };
        let setting_heading = |label: Cow<'static, str>, detail: Cow<'static, str>| {
            v_flex()
                .gap_1()
                .child(div().font_medium().child(label))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(detail),
                )
        };
        let shortcut_group = |title: Cow<'static, str>, actions: &[ShortcutAction]| {
            v_flex()
                .flex_1()
                .flex_basis(px(256.))
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_medium()
                        .text_color(theme.muted_foreground)
                        .child(title),
                )
                .children(actions.iter().copied().map(|action| {
                    let recording = self
                        .shortcut_recording
                        .as_ref()
                        .is_some_and(|(current, _)| *current == action);
                    let label = if recording {
                        t!("shortcut.recording").into()
                    } else {
                        settings
                            .shortcuts
                            .binding(action)
                            .and_then(|key| Keystroke::parse(key).ok())
                            .map_or_else(|| t!("shortcut.unbound").into(), |key| Kbd::format(&key))
                    };
                    let error = self
                        .shortcut_error
                        .as_ref()
                        .filter(|(current, _)| *current == action)
                        .map(|(_, error)| error.clone());
                    h_flex()
                        .h(px(36.))
                        .gap_3()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().text_sm().line_height(px(18.)).child(action.label()))
                                .when_some(error, |this, error| {
                                    this.child(
                                        div()
                                            .text_xs()
                                            .line_height(px(15.))
                                            .text_color(theme.danger)
                                            .child(error),
                                    )
                                }),
                        )
                        .child(
                            Button::new(action.id())
                                .debug_selector(move || action.id().to_owned())
                                .accessibility_label(t!(
                                    "shortcut.accessibility_label",
                                    action = action.label(),
                                    key = label
                                ))
                                .tooltip(if recording {
                                    t!("shortcut.cancel_hint").into()
                                } else {
                                    label.clone()
                                })
                                .label(label)
                                .w(px(144.))
                                .h(px(30.))
                                .flex_none()
                                .outline()
                                .selected(recording)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.toggle_shortcut_recording(action, window, cx);
                                })),
                        )
                }))
        };
        let setting_group = || {
            v_flex()
                .gap_4()
                .p_4()
                .rounded(theme.radius_lg)
                .border_1()
                .border_color(theme.border)
        };
        let frame_rate_setting = |label: Cow<'static, str>, buttons: Vec<Button>| {
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_6()
                .child(div().flex_1().min_w_0().text_sm().child(label))
                .child(h_flex().flex_none().w(px(320.)).gap_1().children(buttons))
        };
        let theme_picker = |prefix: &'static str, selected: ColorTheme, light: bool| {
            let view = cx.entity().clone();
            Button::new(format!("settings-{prefix}-{}", selected.id()))
                .label(selected.label())
                .outline()
                .w_full()
                .h(px(38.))
                .dropdown_menu(move |menu, window, _| {
                    ColorTheme::ALL.into_iter().fold(menu, |menu, color_theme| {
                        menu.item(
                            PopupMenuItem::new(color_theme.label())
                                .checked(selected == color_theme)
                                .on_click(window.listener_for(&view, move |_, _, _, cx| {
                                    cx.emit(SettingsAction::ColorTheme {
                                        theme: color_theme,
                                        light,
                                    })
                                })),
                        )
                    })
                })
        };
        let light_theme_picker = theme_picker("light", settings.light_color_theme, true);
        let dark_theme_picker = theme_picker("dark", settings.dark_color_theme, false);
        let selected_theme_mode = settings.color_theme_mode;
        let theme_mode_buttons = ColorThemeMode::ALL
            .into_iter()
            .map(|mode| {
                Button::new(mode.id())
                    .label(mode.label())
                    .ghost()
                    .flex_1()
                    .h(px(38.))
                    .selected(selected_theme_mode == mode)
                    .on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(SettingsAction::ThemeMode(mode))),
                    )
            })
            .collect::<Vec<_>>();
        let selected_tray_icon_style = settings.tray_icon_style;
        let tray_icon_buttons = TrayIconStyle::ALL
            .into_iter()
            .map(|style| {
                Button::new(style.id())
                    .label(style.label())
                    .ghost()
                    .flex_1()
                    .h(px(38.))
                    .selected(selected_tray_icon_style == style)
                    .on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(SettingsAction::TrayIcon(style))),
                    )
            })
            .collect::<Vec<_>>();
        let check_updates_on_startup = settings.check_updates_on_startup;
        let selected_language = settings.language;
        let language_buttons = Language::ALL
            .into_iter()
            .map(|language| {
                Button::new(language.id())
                    .label(language.label())
                    .ghost()
                    .flex_1()
                    .h(px(38.))
                    .selected(selected_language == language)
                    .on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(SettingsAction::Language(language))),
                    )
            })
            .collect::<Vec<_>>();
        let selected_home_entry = settings.home_entry;
        let home_entry_buttons = HomeEntry::ALL
            .into_iter()
            .map(|entry| {
                Button::new(entry.id())
                    .label(entry.label())
                    .ghost()
                    .flex_1()
                    .h(px(38.))
                    .selected(selected_home_entry == entry)
                    .on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(SettingsAction::HomeEntry(entry))),
                    )
            })
            .collect::<Vec<_>>();
        let selected_window_decoration = settings.window_decoration;
        let window_decoration_buttons = WindowDecoration::ALL
            .into_iter()
            .map(|decoration| {
                Button::new(decoration.id())
                    .label(decoration.label())
                    .ghost()
                    .flex_1()
                    .h(px(38.))
                    .selected(selected_window_decoration == decoration)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(SettingsAction::WindowDecoration(decoration))
                    }))
            })
            .collect::<Vec<_>>();
        let preferred_quality = settings.playback_quality;
        let quality_rows = Quality::ALL
            .chunks(2)
            .map(|row| {
                h_flex()
                    .w_full()
                    .gap_1()
                    .children(row.iter().copied().map(|quality| {
                        Button::new(format!("settings-quality-{}", quality.cache_id()))
                            .label(quality.label())
                            .ghost()
                            .flex_1()
                            .h(px(38.))
                            .selected(preferred_quality == quality)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(SettingsAction::Quality(quality))
                            }))
                    }))
            })
            .collect::<Vec<_>>();
        let selected_progress_frame_rate = settings.progress_frame_rate;
        let progress_frame_rate_buttons = FrameRate::ALL
            .into_iter()
            .map(|frame_rate| {
                Button::new(format!("progress-{}", frame_rate.id()))
                    .label(frame_rate.label())
                    .ghost()
                    .flex_1()
                    .h(px(36.))
                    .selected(selected_progress_frame_rate == frame_rate)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(SettingsAction::ProgressRate(frame_rate))
                    }))
            })
            .collect::<Vec<_>>();
        let selected_highlight_frame_rate = self
            .preferences
            .read(cx)
            .settings
            .lyric_highlight_frame_rate;
        let highlight_frame_rate_buttons = FrameRate::ALL
            .into_iter()
            .map(|frame_rate| {
                Button::new(format!("lyrics-highlight-{}", frame_rate.id()))
                    .label(frame_rate.label())
                    .ghost()
                    .flex_1()
                    .h(px(36.))
                    .selected(selected_highlight_frame_rate == frame_rate)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(SettingsAction::HighlightRate(frame_rate))
                    }))
            })
            .collect::<Vec<_>>();
        let selected_scroll_frame_rate = settings.lyric_scroll_frame_rate;
        let scroll_frame_rate_buttons = FrameRate::ALL
            .into_iter()
            .map(|frame_rate| {
                Button::new(format!("lyrics-scroll-{}", frame_rate.id()))
                    .label(frame_rate.label())
                    .ghost()
                    .flex_1()
                    .h(px(36.))
                    .selected(selected_scroll_frame_rate == frame_rate)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(SettingsAction::ScrollRate(frame_rate))
                    }))
            })
            .collect::<Vec<_>>();
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .w_full()
                    .justify_center()
                    .px(page_horizontal_padding(narrow))
                    .pt(if narrow { px(22.) } else { px(32.) })
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(home_content_width(compact, narrow))
                            .gap_6()
                            .px_2()
                            .child(
                                div()
                                    .text_size(if narrow { px(22.) } else { px(24.) })
                                    .font_semibold()
                                    .child(t!("settings.title")),
                            )
                            .child(
                                TabBar::new("settings-tabs")
                                    .underline()
                                    .selected_index(tab as usize)
                                    .on_click(cx.listener(|this, index: &usize, _, cx| {
                                        this.tab = SettingsTab::ALL[*index];
                                        this.settings_scroll_handle.set_offset(point(px(0.), px(0.)));
                                        cx.notify();
                                    }))
                                    .children(SettingsTab::ALL.map(|tab| Tab::new().label(tab.label()))),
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
                    .child(h_flex()
                        .w_full()
                        .items_start()
                        .justify_center()
                        .px(page_horizontal_padding(narrow))
                        .pt_6()
                        .pb_8()
                        .child(
                        v_flex()
                        .w_full()
                        .max_w(home_content_width(compact, narrow))
                        .px_2()
                        .child(
                            v_flex()
                                .gap_4()
                                .when(tab == SettingsTab::Appearance, |this| this.child(
                                    v_flex()
                                        .gap_2()
                                        .child(setting_heading(t!("settings.language"), t!("settings.language_detail")))
                                        .child(h_flex().w_full().gap_1().children(language_buttons)),
                                ))
                                .when(tab == SettingsTab::Appearance, |this| this.child(
                                    v_flex()
                                        .gap_2()
                                        .pt_4()
                                        .border_t_1()
                                        .border_color(theme.border)
                                        .child(setting_heading(t!("settings.theme_mode"), t!("settings.theme_mode_detail")))
                                        .child(h_flex().w_full().gap_1().children(theme_mode_buttons))
                                        .child(setting_heading(t!("settings.color_theme"), t!("settings.color_theme_detail")))
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .gap_2()
                                                .child(
                                                    v_flex()
                                                        .flex_1()
                                                        .gap_1()
                                                        .pl_4()
                                                        .child(div().child(t!("option.light")))
                                                        .child(light_theme_picker),
                                                )
                                                .child(
                                                    v_flex()
                                                        .flex_1()
                                                        .gap_1()
                                                        .pl_4()
                                                        .child(div().child(t!("option.dark")))
                                                        .child(dark_theme_picker),
                                                ),
                                        )
                                ))
                                .when(tab == SettingsTab::Appearance, |this| this.child(
                                    v_flex()
                                        .gap_2()
                                        .pt_4()
                                        .border_t_1()
                                        .border_color(theme.border)
                                        .child(setting_heading(t!("settings.tray_icon"), t!("settings.tray_icon_detail")))
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .gap_1()
                                                .children(tray_icon_buttons),
                                        ),
                                ))
                                .when(tab == SettingsTab::Appearance, |this| this.child(
                                    v_flex()
                                        .gap_2()
                                        .pt_4()
                                        .border_t_1()
                                        .border_color(theme.border)
                                        .child(setting_heading(t!("settings.window_decoration"), t!("settings.window_decoration_detail")))
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .gap_1()
                                                .children(window_decoration_buttons),
                                        ),
                                ))
                                .when(tab == SettingsTab::Appearance, |this| this.child(
                                    v_flex()
                                        .gap_2()
                                        .pt_4()
                                        .border_t_1()
                                        .border_color(theme.border)
                                        .child(setting_heading(t!("settings.home_entry"), t!("settings.home_entry_detail")))
                                        .child(h_flex().w_full().gap_1().children(home_entry_buttons)),
                                ))
                                .when(tab == SettingsTab::Appearance, |this| this.child(
                                    v_flex()
                                        .gap_3()
                                        .pt_4()
                                        .border_t_1()
                                        .border_color(theme.border)
                                        .child(setting_heading(t!("settings.fonts"), t!("settings.fonts_detail")))
                                        .child(font_field(
                                            t!("settings.ui_font"),
                                            t!("settings.ui_font_detail"),
                                            &self.settings_inputs.ui_font,
                                        ))
                                        .child(font_field(
                                            t!("settings.monospace_font"),
                                            t!("settings.monospace_font_detail"),
                                            &self.settings_inputs.monospace_font,
                                        ))
                                        .child(font_field(
                                            t!("settings.lyric_font"),
                                            t!("settings.lyric_font_detail"),
                                            &self.settings_inputs.lyric_font,
                                        ))
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .justify_end()
                                                .gap_2()
                                                .child(
                                                    Button::new("reset-font-settings")
                                                        .label(t!("settings.reset_fonts"))
                                                        .outline()
                                                        .on_click(cx.listener(
                                                            |this, _, window, cx| {
                                                                this.reset_font_inputs(window, cx)
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    Button::new("apply-font-settings")
                                                        .label(t!("settings.apply_fonts"))
                                                        .primary()
                                                        .on_click(cx.listener(
                                                            |this, _, window, cx| {
                                                                this.apply_font_settings(window, cx)
                                                            },
                                                        )),
                                                ),
                                        ),
                                ))
                                .when(tab == SettingsTab::Playback, |this| this.child(number_setting(
                                    t!("settings.audio_cache_limit"),
                                    t!("settings.audio_cache_limit_detail"),
                                    &self.settings_inputs.audio_cache_limit,
                                    "GB".into(),
                                    false,
                                    false,
                                )))
                                .when(tab == SettingsTab::Playback, |this| this.child(
                                    v_flex()
                                        .gap_2()
                                        .pt_4()
                                        .border_t_1()
                                        .border_color(theme.border)
                                        .child(setting_heading(t!("settings.quality"), t!("settings.quality_detail")))
                                        .children(quality_rows),
                                ))
                                .when(tab == SettingsTab::Lyrics, |this| this.child(
                                    v_flex()
                                        .gap_3()
                                        .child(setting_heading(t!("settings.lyric_text"), t!("settings.lyric_text_detail")))
                                        .child(
                                            setting_group()
                                                .child(number_setting(
                                                    t!("settings.font_scale"),
                                                    t!("settings.font_scale_detail"),
                                                    &self.settings_inputs.lyric_font_scale,
                                                    "%".into(),
                                                    false,
                                                    true,
                                                ))
                                                .child(number_setting(
                                                    t!("settings.line_spacing"),
                                                    t!("settings.line_spacing_detail"),
                                                    &self.settings_inputs.lyric_line_spacing,
                                                    "%".into(),
                                                    false,
                                                    true,
                                                )),
                                        ),
                                ))
                                .when(tab == SettingsTab::Lyrics, |this| this.child(
                                    v_flex()
                                        .gap_3()
                                        .pt_4()
                                        .border_t_1()
                                        .border_color(theme.border)
                                        .child(setting_heading(t!("settings.lyric_colors"), t!("settings.lyric_colors_detail")))
                                        .child(
                                            setting_group()
                                                .child(number_setting(
                                                    t!("settings.background_blur"),
                                                    t!("settings.background_blur_detail"),
                                                    &self.settings_inputs.lyric_background_blur,
                                                    "%".into(),
                                                    false,
                                                    true,
                                                ))
                                                .child(number_setting(
                                                    t!("settings.background_chroma"),
                                                    t!("settings.background_chroma_detail"),
                                                    &self.settings_inputs.lyric_background_chroma,
                                                    "".into(),
                                                    false,
                                                    true,
                                                ))
                                                .child(number_setting(
                                                    t!("settings.background_delta_e"),
                                                    t!("settings.background_delta_e_detail"),
                                                    &self.settings_inputs.lyric_background_max_delta_e,
                                                    "ΔE".into(),
                                                    false,
                                                    true,
                                                ))
                                                .child(number_setting(
                                                    t!("settings.lyric_tint"),
                                                    t!("settings.lyric_tint_detail"),
                                                    &self.settings_inputs.lyric_tint,
                                                    "%".into(),
                                                    false,
                                                    true,
                                                ))
                                                .child(number_setting(
                                                    t!("settings.text_contrast"),
                                                    t!("settings.text_contrast_detail"),
                                                    &self.settings_inputs.lyric_background_contrast_lc,
                                                    "Lc".into(),
                                                    false,
                                                    true,
                                                )),
                                        ),
                                ))
                                .when(tab == SettingsTab::Performance, |this| this.child(
                                    v_flex()
                                        .gap_4()
                                        .child(number_setting(
                                            t!("settings.image_cache"),
                                            t!("settings.image_cache_detail"),
                                            &self.settings_inputs.image_cache_capacity,
                                            t!("settings.image_cache_unit"),
                                            false,
                                            false,
                                        ))
                                        .child(number_setting(
                                            t!("settings.history_limit"),
                                            t!("settings.history_limit_detail"),
                                            &self.settings_inputs.navigation_history_limit,
                                            t!("settings.history_limit_unit"),
                                            true,
                                            false,
                                        )),
                                ))
                                .when(tab == SettingsTab::Performance, |this| this.child(
                                    v_flex()
                                        .gap_4()
                                        .pt_4()
                                        .border_t_1()
                                        .border_color(theme.border)
                                        .child(setting_heading(
                                            t!("settings.frame_rate"),
                                            t!("settings.frame_rate_detail"),
                                        ))
                                        .child(frame_rate_setting(t!("settings.highlight_frame_rate"), highlight_frame_rate_buttons))
                                        .child(frame_rate_setting(t!("settings.scroll_frame_rate"), scroll_frame_rate_buttons))
                                        .child(frame_rate_setting(t!("settings.progress_frame_rate"), progress_frame_rate_buttons)),
                                ))
                                .when(tab == SettingsTab::Other, |this| this.child(
                                    v_flex()
                                        .gap_3()
                                        .track_focus(&self.shortcut_focus)
                                        .key_context("ShortcutRecorder")
                                        .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                                            if this.shortcut_focus.is_focused(window) {
                                                window.blur(cx);
                                            }
                                        }))
                                        .child(setting_heading(t!("settings.shortcuts"), t!("settings.shortcuts_detail")))
                                        .child(setting_group().child(
                                            h_flex()
                                                .w_full()
                                                .items_start()
                                                .flex_wrap()
                                                .gap_x_10()
                                                .gap_y_6()
                                                .child(shortcut_group(t!("shortcut.group_playback"), &[
                                                    ShortcutAction::TogglePlayback,
                                                    ShortcutAction::PreviousTrack,
                                                    ShortcutAction::NextTrack,
                                                    ShortcutAction::SeekBackward,
                                                    ShortcutAction::SeekForward,
                                                ]))
                                                .child(shortcut_group(t!("shortcut.group_navigation"), &[
                                                    ShortcutAction::NavigateBack,
                                                    ShortcutAction::NavigateForward,
                                                ]))
                                        )),
                                ))
                                .when(tab == SettingsTab::Other, |this| this.child(
                                    v_flex()
                                        .gap_2()
                                        .pt_4()
                                        .border_t_1()
                                        .border_color(theme.border)
                                        .child(setting_heading(t!("settings.updates"), t!("settings.updates_detail")))
                                        .child(
                                            Button::new("check-updates-on-startup")
                                                .label(if check_updates_on_startup {
                                                    t!("settings.check_on_startup_on")
                                                } else {
                                                    t!("settings.check_on_startup_off")
                                                })
                                                .ghost()
                                                .selected(check_updates_on_startup)
                                                .w_full()
                                                .h(px(38.))
                                                .on_click(cx.listener(move |_, _, _, cx| {
                                                    cx.emit(SettingsAction::CheckOnStartup(!check_updates_on_startup))
                                                })),
                                        )
                                        .child(
                                            Button::new("check-updates-now")
                                            .label(if self.update_check_in_progress {
                                                t!("settings.checking_updates")
                                            } else {
                                                t!("settings.check_updates_now")
                                            })
                                            .outline()
                                            .w_full()
                                            .h(px(38.))
                                            .disabled(self.update_check_in_progress)
                                            .on_click(cx.listener(|_, _, _, cx| {
                                                cx.emit(SettingsAction::CheckUpdates)
                                            })),
                                        ),
                                )),
                        ),
                    )),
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
            SettingsAction::Language(language) => self.set_language(*language, window, cx),
            SettingsAction::HomeEntry(entry) => self.set_home_entry(*entry, cx),
            SettingsAction::CheckOnStartup(enabled) => {
                self.set_check_updates_on_startup(*enabled, cx)
            }
            SettingsAction::WindowDecoration(decoration) => {
                self.set_window_decoration(*decoration, window, cx)
            }
            SettingsAction::Quality(quality) => self.set_preferred_playback_quality(*quality, cx),
            SettingsAction::ProgressRate(rate) => self.set_progress_frame_rate(*rate, window, cx),
            SettingsAction::HighlightRate(rate) => {
                self.set_lyric_highlight_frame_rate(*rate, window, cx)
            }
            SettingsAction::ScrollRate(rate) => self.set_lyric_scroll_frame_rate(*rate, window, cx),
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
            SettingsAction::Scale { lyric, spacing } => {
                self.set_scale_settings(*lyric, *spacing, cx)
            }
            SettingsAction::LyricBackground {
                max_delta_e,
                chroma,
                tint_percent,
                contrast,
                blur_percent,
            } => {
                let settings = &self.preferences.read(cx).settings;
                if settings.lyric_background_max_delta_e == *max_delta_e
                    && settings.lyric_background_chroma == *chroma
                    && settings.lyric_tint_percent == *tint_percent
                    && settings.lyric_background_contrast_lc == *contrast
                    && settings.lyric_background_blur_percent == *blur_percent
                {
                    return;
                }
                self.preferences.update(cx, |preferences, cx| {
                    preferences.settings.lyric_background_max_delta_e = *max_delta_e;
                    preferences.settings.lyric_background_chroma = *chroma;
                    preferences.settings.lyric_tint_percent = *tint_percent;
                    preferences.settings.lyric_background_contrast_lc = *contrast;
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

    fn set_language(&mut self, language: Language, window: &mut Window, cx: &mut Context<Self>) {
        if self.preferences.read(cx).settings.language == language {
            return;
        }
        rust_i18n::set_locale(language.locale());
        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.language = language;
            cx.notify();
        });
        // Text held by inputs, table columns, and the tray is not rebuilt on render.
        self.settings_page.update(cx, |page, cx| {
            page.settings_inputs.refresh_placeholders(window, cx)
        });
        self.browser
            .update(cx, |browser, cx| browser.refresh_locale(window, cx));
        crate::refresh_tray_labels(cx);
        self.preferences.read(cx).save();
        // Cached views only re-render when refreshed.
        window.refresh();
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
    use crate::settings::{AppSettings, ShortcutAction, Shortcuts};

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
                page: cx.new(|cx| {
                    let mut page = SettingsPage::new(preferences, window, cx);
                    page.attach_window(window, cx);
                    page.tab = SettingsTab::Other;
                    page
                }),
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
        let action = ShortcutAction::NextTrack;
        let bounds = cx.debug_bounds(action.id()).unwrap();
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
        assert_eq!(cx.debug_bounds(action.id()), Some(bounds));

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
        let (page, cx) = cx.add_window_view(|window, cx| {
            let mut page = SettingsPage::new(preferences, window, cx);
            page.attach_window(window, cx);
            page
        });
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
                    page.settings_inputs.audio_cache_limit.clone(),
                    1,
                    SettingsTab::Playback,
                ),
                (
                    page.settings_inputs.image_cache_capacity.clone(),
                    1,
                    SettingsTab::Performance,
                ),
                (
                    page.settings_inputs.navigation_history_limit.clone(),
                    1,
                    SettingsTab::Performance,
                ),
                (
                    page.settings_inputs.lyric_font_scale.clone(),
                    10,
                    SettingsTab::Lyrics,
                ),
                (
                    page.settings_inputs.lyric_line_spacing.clone(),
                    10,
                    SettingsTab::Lyrics,
                ),
            ]
        });
        for (input, step, tab) in inputs {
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
            let bounds = input.read_with(cx, |input, _| input.input_bounds());
            let increment = gpui::point(bounds.origin.x + px(92.), bounds.center().y);
            cx.simulate_click(increment, gpui::Modifiers::none());
            cx.run_until_parked();
            assert_eq!(
                input.read_with(cx, |input, _| input.value().to_string()),
                (initial + step).to_string()
            );
            assert_eq!(*actions.borrow(), vec![initial + step]);
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.simulate_click(
                gpui::point(bounds.origin.x - px(16.), bounds.center().y),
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
        let (page, cx) = cx.add_window_view(|window, cx| {
            let mut page = SettingsPage::new(preferences, window, cx);
            page.attach_window(window, cx);
            page
        });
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
                    max_delta_e,
                    chroma,
                    tint_percent,
                    contrast,
                    blur_percent,
                } = event
                {
                    received.borrow_mut().push((
                        *blur_percent,
                        *max_delta_e,
                        *chroma,
                        *tint_percent,
                        *contrast,
                    ));
                }
            })
        });
        let inputs = page.read_with(cx, |page, _| {
            let inputs = &page.settings_inputs;
            [
                (
                    inputs.lyric_background_blur.clone(),
                    (11, 0.25, 0.12, 50, 45.),
                ),
                (
                    inputs.lyric_background_chroma.clone(),
                    (11, 0.25, 0.13, 50, 45.),
                ),
                (
                    inputs.lyric_background_max_delta_e.clone(),
                    (11, 0.26, 0.13, 50, 45.),
                ),
                (inputs.lyric_tint.clone(), (11, 0.26, 0.13, 55, 45.)),
                (
                    inputs.lyric_background_contrast_lc.clone(),
                    (11, 0.26, 0.13, 55, 46.),
                ),
            ]
        });
        let mut previous_y = None;
        for (input, expected) in inputs {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let bounds = input.read_with(cx, |input, _| input.input_bounds());
            assert!(previous_y.is_none_or(|y| y < bounds.origin.y));
            previous_y = Some(bounds.origin.y);
            cx.simulate_click(
                gpui::point(bounds.origin.x + px(92.), bounds.center().y),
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
        assert_eq!(actions.borrow().last(), Some(&(3, 0.26, 0.13, 55, 46.)));
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("6");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let chroma = page.read_with(cx, |page, cx| {
            assert_eq!(
                page.settings_inputs.lyric_background_blur.read(cx).value(),
                "6"
            );
            page.settings_inputs.lyric_background_chroma.clone()
        });
        cx.update(|window, cx| chroma.update(cx, |input, cx| input.focus(window, cx)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        assert_eq!(actions.borrow().last(), Some(&(6, 0.26, 0.13, 55, 46.)));
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("0");
        cx.simulate_keystrokes("enter");
        assert_eq!(actions.borrow().last(), Some(&(6, 0.26, 0., 55, 46.)));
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
            page: cx.new(|cx| SettingsPage::new(preferences.clone(), window, cx)),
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
        let _subscription = cx.update(|_, cx| {
            cx.subscribe(&page, move |_, event: &SettingsAction, _| {
                if matches!(event, SettingsAction::AudioCacheLimit(12)) {
                    received.set(received.get() + 1);
                }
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
    }
}
