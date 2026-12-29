//! 主窗口组合与跨域操作顺序。页面、歌词、播放控制和进度分别由独立实体持有。
//! 阅读顺序和跨模块约束见 docs/architecture.md。

mod account;
mod animation;
mod artist;
mod browser;
mod charts;
mod home;
mod lyrics_loading;
mod lyrics_view;
mod navigation;
mod navigation_view;
mod playback;
mod playback_sync;
mod player_view;
mod playlists;
mod preferences;
mod progress_view;
mod queue;
mod search;
mod settings;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{prelude::*, *};
use gpui_base::motion::{Transition, transition};
use gpui_component::{
    ActiveTheme as _, StyledExt as _, Theme,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    notification::{Notification, NotificationList},
    v_flex,
};
use lyrune_api::{ProtocolClient, Track};
use lyrune_audio::{AudioCache, AudioPlayer, audio_cache_limit_bytes};

use self::{
    account::{Account, AccountEvent, AccountState},
    browser::{BrowserEvent, BrowserView},
    lyrics_loading::LyricsCache,
    lyrics_view::{
        CollapseLyrics, LyricsContent, LyricsInput, LyricsView, combined_lyric_frame_interval,
        lyrics_cover_size,
    },
    playback::{Playback, PlaybackEvent, PlaybackState},
    player_view::{PlayerAction, PlayerControlsView, player_cover_size},
    preferences::Preferences,
    progress_view::{EDGE_TIME_LABEL_OFFSET, PlaybackProgressView, SeekTo},
    settings::SettingsAction,
};
use crate::design::{AppFonts, TEXT_BASE, text_scale};
use crate::http::CachedImageCache;
use crate::icons::{MediaIcon, tinted_media_icon};
use crate::lyrics_cache::LyricDiskCache;
use crate::runtime::RUNTIME;
use crate::settings::{
    AppSettings, CdnCacheStore, LyricPlayerBar, LyricTransitionStyle, PersistedWindowSize,
    PlayerMaterial, PlayerSurface, ShortcutAction, Shortcuts, WindowDecoration,
};
use crate::singleflight::SingleFlight;
use crate::update::AvailableUpdate;

const PAGE_SIZE: u64 = 100;
const ARTIST_PAGE_SIZE: u64 = 5;
const ARTIST_ALBUM_PAGE_SIZE: u64 = 10;
const SEARCH_PAGE_SIZE: usize = 20;
const LIBRARY_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const PLAYER_BAR_HEIGHT: f32 = 112.;
const WINDOW_CONTROL_TOP: f32 = 18.;
const WINDOW_CONTROL_SIZE: f32 = 36.;
#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = lyrune, no_json)]
struct RunShortcut(ShortcutAction);

fn player_background(surface: PlayerSurface, progress: f32, cx: &App) -> Background {
    let tint = cx.theme().group_box;
    if progress == 0. {
        return tint.into();
    }
    match surface.material {
        PlayerMaterial::Solid => {
            let strength = surface.solid_tint as f32 * 0.002 * progress;
            tint.blend(cx.theme().primary.opacity(strength)).into()
        }
        PlayerMaterial::Acrylic => {
            let opacity = surface.acrylic_opacity as f32 / 100.;
            let base = tint.blend(cx.theme().primary.opacity(0.12 * progress));
            linear_gradient(
                125.,
                linear_color_stop(base.opacity(1. - (1. - opacity) * progress), 0.),
                linear_color_stop(tint.opacity(1. - (1. - opacity) * progress), 1.),
            )
        }
        PlayerMaterial::Frosted => {
            let opacity = surface.frosted_opacity as f32 / 100.;
            let base = 1. - (1. - opacity) * progress;
            let variation = opacity.min(1. - opacity) * 0.2 * progress;
            linear_gradient(
                180.,
                linear_color_stop(tint.opacity(base + variation), 0.),
                linear_color_stop(tint.opacity(base - variation), 1.),
            )
        }
    }
}

fn bind_shortcuts(shortcuts: &Shortcuts, previous: Option<&Shortcuts>, cx: &mut App) {
    let mut unbind = Vec::new();
    let mut bind = Vec::new();
    for action in ShortcutAction::ALL {
        let previous = previous.and_then(|shortcuts| shortcuts.binding(action));
        let binding = shortcuts.binding(action);
        if binding == previous {
            continue;
        }
        let key_binding = |key: &str, target: Box<dyn Action>| {
            let scope = if key == "escape"
                || matches!(
                    action,
                    ShortcutAction::NavigateBack | ShortcutAction::NavigateForward
                ) {
                "(LyruneShortcuts && Browsing)"
            } else {
                "LyruneShortcuts"
            };
            // GPUI 的 ! 检查整条焦点路径。!! 要求路径包含 scope，同时让绑定在焦点处匹配，优先于控件默认键。
            let context = format!("!!{scope} && !Input && !ShortcutRecorder && !PopupMenu");
            let predicate =
                KeyBindingContextPredicate::parse(&context).expect("static shortcut context");
            KeyBinding::load(key, target, Some(predicate.into()), false, None, cx)
                .expect("normalized shortcut")
        };
        let action = RunShortcut(action);
        if let Some(previous) = previous {
            unbind.push(key_binding(
                previous,
                Box::new(Unbind(action.name().into())),
            ));
        }
        if let Some(binding) = binding {
            bind.push(key_binding(binding, Box::new(action)));
        }
    }
    cx.bind_keys(unbind.into_iter().chain(bind));
}

fn backdrop_coverage(backdrop_top: Pixels, top: Pixels, height: Pixels) -> f32 {
    ((top + height - backdrop_top) / height).clamp(0., 1.)
}

fn page_horizontal_padding(narrow: bool) -> Pixels {
    if narrow { px(20.) } else { px(24.) }
}

fn page_top_padding(narrow: bool) -> Pixels {
    if narrow { px(22.) } else { px(26.) }
}

fn section_header(title: impl IntoElement, narrow: bool, cx: &App) -> Div {
    h_flex().w_full().min_h_8().justify_between().child(
        div()
            .text_size(if narrow { px(22.) } else { px(24.) } * text_scale(cx).title)
            .font_semibold()
            .child(title),
    )
}

const SECTION_GAP: Pixels = px(24.);
const SECTION_CONTENT_GAP: Pixels = px(12.);
const CARD_INSET: Pixels = px(8.);

fn overview_header(title: &'static str, narrow: bool, content_inset: Pixels, cx: &App) -> Div {
    section_header(title, narrow, cx)
        .debug_selector(|| title.into())
        .min_h(px(32.))
        .px(CARD_INSET)
        .mb(SECTION_CONTENT_GAP - content_inset)
}

fn detail_title_size(compact: bool, narrow: bool, long: bool, scale: f32) -> (Pixels, Pixels) {
    let (normal, reduced, height) = if narrow {
        (28., 22., 36.)
    } else if compact {
        (34., 28., 44.)
    } else {
        (44., 36., 56.)
    };
    (
        px(if long { reduced } else { normal }) * scale,
        px(height) * scale,
    )
}

fn detail_page_header(narrow: bool) -> Div {
    v_flex()
        .w_full()
        .flex_shrink_0()
        .px(page_horizontal_padding(narrow))
        .pt(page_top_padding(narrow))
        .pb_3()
}

fn home_content_width(compact: bool, narrow: bool) -> Pixels {
    if narrow {
        px(640.)
    } else if compact {
        px(704.)
    } else {
        px(784.)
    }
}

fn progress_fraction(position: Duration, duration: Duration) -> f32 {
    if duration.is_zero() {
        0.
    } else {
        (position.as_secs_f32() / duration.as_secs_f32()).clamp(0., 1.)
    }
}

fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub struct LyruneView {
    account: Entity<Account>,
    account_menu_open: bool,
    browser: Entity<BrowserView>,

    progress: Entity<PlaybackProgressView>,
    player_controls: Entity<PlayerControlsView>,
    image_cache: Entity<CachedImageCache>,
    notifications: Entity<NotificationList>,

    pub(crate) playback: Entity<Playback>,
    protocol_client: Option<ProtocolClient>,
    quality_menu_open: bool,
    // expanded 是用户目标，visible 包含过渡动画，fully_expanded 用于跳过被遮挡的主页面渲染。
    lyric_player_revealed: bool,
    cover_backdrop_expanded: bool,
    cover_backdrop_visible: bool,
    cover_backdrop_fully_expanded: bool,
    displayed_track: Option<Arc<Track>>,
    lyrics: Entity<LyricsCache>,
    lyrics_view: Entity<LyricsView>,
    preferences: Entity<Preferences>,
    update_check_in_progress: Entity<bool>,

    window_handle: AnyWindowHandle,
    window_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
    // 窗口关闭不销毁应用实体；所有 subscribe_in 订阅都在重开时重新绑定。
    _window_subscriptions: Vec<Subscription>,
}

impl LyruneView {
    pub(crate) fn new(
        window: &mut Window,
        settings: AppSettings,
        fonts: AppFonts,
        cx: &mut Context<Self>,
    ) -> Self {
        bind_shortcuts(&settings.shortcuts, None, cx);
        let mut initial_errors = Vec::new();
        let audio = match AudioPlayer::new() {
            Ok(player) => {
                player.set_volume(settings.volume);
                Some(Arc::new(player))
            }
            Err(error) => {
                initial_errors.push(format!(
                    "音频设备初始化失败：{error:#}；仍可浏览 QQ 音乐歌单"
                ));
                None
            }
        };
        let audio_cache =
            match AudioCache::new(audio_cache_limit_bytes(settings.audio_cache_limit_gb)) {
                Ok(cache) => Some(cache),
                Err(error) => {
                    initial_errors.push(format!("音频缓存初始化失败：{error:#}"));
                    None
                }
            };
        let lyric_disk_cache = LyricDiskCache::new().ok();
        let cdn_cache = match CdnCacheStore::load() {
            Ok(cache) => cache,
            Err(error) => {
                initial_errors.push(format!("CDN 缓存读取失败：{error:#}"));
                Default::default()
            }
        };
        let protocol_client = match ProtocolClient::new_with_cdn_cache(cdn_cache) {
            Ok(client) => Some(client),
            Err(error) => {
                initial_errors.push(format!("QQ 音乐客户端初始化失败：{error:#}"));
                None
            }
        };
        let account =
            cx.new(|_| Account::new(protocol_client.clone(), settings.client_guid.clone()));

        let progress =
            cx.new(|cx| PlaybackProgressView::new(audio.clone(), fonts.monospace.clone(), cx));
        let lyrics_view = cx.new(|_| LyricsView::new(audio.clone(), fonts.lyrics.clone()));
        let player_controls = cx.new(|cx| {
            PlayerControlsView::new(
                settings.volume,
                settings.active_color_theme(cx.window_appearance()),
                settings.playback_quality,
                cx,
            )
        });
        let image_cache = CachedImageCache::new(settings.image_cache_capacity, cx);
        let preferences = cx.new(|cx| Preferences::new(settings, fonts, cx));
        let update_check_in_progress = cx.new(|_| false);
        let lyrics = cx.new(|_| LyricsCache::new(lyric_disk_cache));
        let playlist_page_requests = SingleFlight::default();
        let playback = cx.new(|cx| {
            Playback::new(
                PlaybackState::new(audio, &preferences.read(cx).settings),
                account.clone(),
                preferences.clone(),
                lyrics.clone(),
                audio_cache.clone(),
                protocol_client.clone(),
                playlist_page_requests.clone(),
            )
        });
        let browser = cx.new(|cx| {
            BrowserView::new(
                window,
                account.clone(),
                preferences.clone(),
                playback.clone(),
                update_check_in_progress.clone(),
                cx,
            )
        });
        let view = cx.weak_entity();
        let subscriptions = vec![
            cx.on_window_closed(move |cx, window_id| {
                let _ = view.update(cx, |this, cx| {
                    if this.window_handle.window_id() == window_id {
                        this.playback.update(cx, |playback, _| {
                            if let Some((generation, _)) =
                                playback.state.load.pending_presentation()
                            {
                                playback.state.load.present(generation);
                            }
                        });
                    }
                });
            }),
            cx.observe(&browser, |_, _, cx| cx.notify()),
            cx.subscribe(&browser, |this, _, event: &BrowserEvent, cx| {
                match event {
                    BrowserEvent::ToggleAccountMenu => {
                        this.account_menu_open = !this.account_menu_open;
                        this.quality_menu_open = false;
                    }
                    BrowserEvent::CloseAccountMenu => this.account_menu_open = false,
                    BrowserEvent::Logout => this.logout(cx),
                    BrowserEvent::Error(message) => this.notify_error(message.clone(), cx),
                }
                cx.notify();
            }),
            cx.observe(&playback, |_, _, cx| cx.notify()),
            cx.observe(&lyrics, |_, _, cx| cx.notify()),
            cx.subscribe(&playback, |this, _, event: &PlaybackEvent, cx| {
                this.handle_playback_event(event, cx)
            }),
            cx.observe(&preferences, |_, _, cx| cx.notify()),
            cx.observe(&account, |_, _, cx| cx.notify()),
            cx.subscribe(&account, |this, _, event: &AccountEvent, cx| {
                this.handle_account_event(event, cx)
            }),
            cx.subscribe(&progress, |this, _, event: &SeekTo, cx| {
                this.playback
                    .update(cx, |playback, cx| playback.seek_to(event.0, cx));
            }),
        ];

        let mut view = Self {
            account,
            account_menu_open: false,
            browser,
            progress,
            player_controls,
            image_cache,
            notifications: cx.new(|cx| NotificationList::new(window, cx)),
            playback,
            protocol_client,
            quality_menu_open: false,
            lyric_player_revealed: false,
            cover_backdrop_expanded: false,
            cover_backdrop_visible: false,
            cover_backdrop_fully_expanded: false,
            displayed_track: None,
            lyrics,
            lyrics_view,
            preferences,
            update_check_in_progress,
            window_handle: window.window_handle(),
            window_focus: cx.focus_handle(),
            _subscriptions: subscriptions,
            _window_subscriptions: Vec::new(),
        };
        view.attach_window(window, cx);
        if !initial_errors.is_empty() {
            view.notify_error(initial_errors.join("；"), cx);
        }
        view.playback.update(cx, |playback, _| {
            playback.start_audio_cache_maintenance();
            playback.start_cdn_maintenance();
        });
        view.account
            .update(cx, |account, cx| account.restore_credential(cx));
        if view.preferences.read(cx).settings.check_updates_on_startup {
            view.schedule_update_check(cx);
        }
        // release 仍可读取账号实体；Rust Drop 阶段已没有 GPUI App 可供生成最后的快照。
        cx.on_release(|this, cx| this.shutdown(cx)).detach();
        cx.on_app_quit(|this, cx| {
            // GPUI 只等待退出 future 200ms，macOS 终止后也不保证返回 main。
            // 在回调返回前排空写入；后台任务不访问 GPUI，退出时同步等待不会形成互相等待。
            this.shutdown(cx);
            async {}
        })
        .detach();
        view
    }

    pub(crate) fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.set_window_title("Lyrune");
        if self.window_handle != window.window_handle() {
            self.notifications = cx.new(|cx| NotificationList::new(window, cx));
        }
        self.window_handle = window.window_handle();
        self.browser
            .update(cx, |browser, cx| browser.attach_window(window, cx));
        Theme::global_mut(cx).notification.margins.bottom = px(PLAYER_BAR_HEIGHT + 16.);
        self.lyrics_view
            .update(cx, |view, cx| view.attach_window(cx));
        window.set_inactive_frame_interval(self.inactive_window_frame_interval(cx));
        self.window_focus.focus(window, cx);
        self._window_subscriptions = vec![
            cx.on_focus_lost(window, |this, window, cx| {
                this.window_focus.focus(window, cx)
            }),
            cx.subscribe_in(
                &self.lyrics_view,
                window,
                |this, _, _: &CollapseLyrics, window, cx| {
                    this.set_cover_backdrop_expanded(false, window, cx);
                },
            ),
            cx.observe_keystrokes(|this, event, window, cx| {
                if event.keystroke.key == "escape"
                    && !event.keystroke.modifiers.modified()
                    && event.action.is_none()
                {
                    if this.account_menu_open || this.quality_menu_open {
                        this.dismiss_popovers(cx);
                    } else if this.cover_backdrop_expanded {
                        this.set_cover_backdrop_expanded(false, window, cx);
                    }
                }
            }),
            cx.observe_window_appearance(window, |this, window, cx| {
                this.preferences
                    .update(cx, |preferences, cx| preferences.apply_theme(window, cx))
            }),
            cx.observe_window_visibility(window, |this, visibility, _, cx| {
                let visible = visibility.is_visible();
                this.lyrics_view
                    .update(cx, |view, cx| view.set_window_visible(visible, cx));
                if !visible {
                    this.playback.update(cx, |playback, _| {
                        if let Some((generation, _)) = playback.state.load.pending_presentation() {
                            playback.state.load.present(generation);
                        }
                    });
                }
                cx.notify();
            }),
            cx.observe_window_bounds(window, |this, window, cx| {
                let size = window.window_bounds().get_bounds().size;
                let width = f32::from(size.width).round() as u32;
                let height = f32::from(size.height).round() as u32;
                let size = Some(PersistedWindowSize { width, height });
                if width > 0 && height > 0 && this.window_size(cx) != size {
                    this.preferences
                        .update(cx, |preferences, _| preferences.settings.window_size = size);
                }
            }),
            cx.subscribe_in(
                &self.player_controls,
                window,
                |this, _, action: &PlayerAction, window, cx| {
                    this.handle_player_action(action, window, cx)
                },
            ),
            cx.subscribe_in(
                &self.browser,
                window,
                |this, _, action: &SettingsAction, window, cx| {
                    this.handle_settings_action(action, window, cx)
                },
            ),
        ];
        self.progress
            .update(cx, |view, cx| view.attach_window(window, cx));
    }

    fn release_track_presentation(
        &mut self,
        generation: u64,
        position: Duration,
        duration: Duration,
        cx: &mut Context<Self>,
    ) -> bool {
        let still_pending = self
            .playback
            .read(cx)
            .state
            .load
            .pending_presentation()
            .is_some_and(|(current, _)| current == generation);

        if !still_pending {
            return false;
        }

        self.progress
            .update(cx, |view, cx| view.start_track(position, duration, cx));

        self.playback.update(cx, |playback, _| {
            playback.state.load.present(generation);
        });

        true
    }

    fn handle_playback_event(&mut self, event: &PlaybackEvent, cx: &mut Context<Self>) {
        match event {
            PlaybackEvent::TrackStarted {
                mid,
                duration,
                position,
                generation,
            } => {
                let Some((pending, deadline)) =
                    self.playback.read(cx).state.load.pending_presentation()
                else {
                    return;
                };
                if pending != *generation {
                    return;
                }
                let visible = self
                    .window_handle
                    .update(cx, |_, window, _| window.is_visible())
                    .unwrap_or(false);
                let already_displayed = self
                    .displayed_track
                    .as_ref()
                    .is_some_and(|track| track.mid == *mid);
                if !visible || already_displayed {
                    self.release_track_presentation(pending, *position, *duration, cx);
                } else {
                    let position = *position;
                    let duration = *duration;
                    cx.spawn(async move |this, cx| {
                        let executor = cx.background_executor();
                        executor
                            .timer(deadline.saturating_duration_since(executor.now()))
                            .await;
                        let _ = this.update(cx, |this, cx| {
                            if this.release_track_presentation(pending, position, duration, cx) {
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
            }
            #[cfg(target_os = "linux")]
            PlaybackEvent::Stopped => self.progress.update(cx, |view, cx| view.stop(cx)),
            PlaybackEvent::CloseQualityMenu => self.quality_menu_open = false,
            PlaybackEvent::QualityOptionsLoaded(result) => {
                if !self.quality_menu_open {
                    return;
                }
                if let Err(message) = result {
                    self.quality_menu_open = false;
                    self.notify_error(message.clone(), cx);
                }
            }
            #[cfg(target_os = "linux")]
            PlaybackEvent::VolumeChanged(volume) => self
                .player_controls
                .update(cx, |view, cx| view.reset_volume(*volume, cx)),
            PlaybackEvent::Error(message) => self.notify_error(message.clone(), cx),
            PlaybackEvent::PlaylistPlayed(_) => return,
            PlaybackEvent::PlayBrowsedTrack | PlaybackEvent::PlaylistLoaded(_) => {}
        }
        cx.notify();
    }

    fn notify_error(&self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.notify_status(
            Notification::new().message(message.into()),
            cx.theme().danger,
            cx.theme().danger_foreground,
            cx,
        );
    }

    fn schedule_update_check(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            if this
                .read_with(cx, |this, cx| {
                    this.preferences.read(cx).settings.check_updates_on_startup
                        && !*this.update_check_in_progress.read(cx)
                })
                .unwrap_or(false)
            {
                this.update(cx, |this, cx| this.check_updates(false, cx))?;
            }
            anyhow::Ok(())
        })
        .detach();
    }

    fn check_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        if *self.update_check_in_progress.read(cx) {
            return;
        }
        self.update_check_in_progress.write(cx, true);
        let task = RUNTIME.spawn(crate::update::check());
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .map_err(anyhow::Error::from)
                .and_then(|result| result);
            this.update(cx, |this, cx| {
                this.update_check_in_progress.write(cx, false);
                match result {
                    Ok(Some(update)) => this.notify_update(update, cx),
                    Ok(None) if manual => this.notify_success("当前已是最新版本", cx),
                    Err(error) => this.notify_error(format!("检查更新失败：{error:#}"), cx),
                    _ => {}
                }
                cx.notify();
            })
        })
        .detach();
    }

    fn notify_update(&self, update: AvailableUpdate, cx: &mut Context<Self>) {
        let url = format!(
            "https://github.com/amtoaer/lyrune/releases/tag/v{}",
            update.version
        );
        self.notify_status(
            Notification::new()
                .message(format!("发现 Lyrune 新版本 v{}", update.version))
                .w(px(320.))
                .mx_auto()
                .action(move |_, _, cx| {
                    let url = url.clone();
                    let foreground = cx.theme().info_foreground;
                    Button::new("open-update-release")
                        .label("前往更新")
                        .custom(
                            ButtonCustomVariant::new(cx)
                                .foreground(foreground)
                                .hover(foreground.opacity(0.12))
                                .active(foreground.opacity(0.18)),
                        )
                        .role(Role::Link)
                        .cursor_pointer()
                        .underline()
                        .on_click(move |_, _, cx| cx.open_url(&url))
                })
                .autohide(true),
            cx.theme().info,
            cx.theme().info_foreground,
            cx,
        );
    }

    fn notify_success(&self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.notify_status(
            Notification::new().message(message.into()),
            cx.theme().success,
            cx.theme().success_foreground,
            cx,
        );
    }

    fn notify_status(
        &self,
        notification: Notification,
        background: Hsla,
        foreground: Hsla,
        cx: &mut Context<Self>,
    ) {
        let notification = notification
            .bg(background)
            .text_color(foreground)
            .text_center()
            .border_0()
            .rounded(px(9.))
            .px_8()
            .py_3();
        let window_handle = self.window_handle;
        let notifications = self.notifications.clone();
        cx.defer(move |cx| {
            let _ = window_handle.update(cx, |_, window, cx| {
                notifications.update(cx, |list, cx| list.push(notification, window, cx));
            });
        });
    }

    pub(crate) fn window_size(&self, cx: &App) -> Option<PersistedWindowSize> {
        self.preferences.read(cx).settings.window_size
    }

    pub(crate) fn window_decoration(&self, cx: &App) -> WindowDecoration {
        self.preferences.read(cx).settings.window_decoration
    }

    fn dismiss_popovers(&mut self, cx: &mut Context<Self>) {
        if self.account_menu_open || self.quality_menu_open {
            self.account_menu_open = false;
            self.quality_menu_open = false;
            cx.notify();
        }
    }

    fn shutdown(&mut self, cx: &mut App) {
        if self.preferences.read(cx).writer.is_some() {
            self.playback
                .update(cx, |playback, cx| playback.persist_current_playback(cx));
        }
        self.playback.update(cx, |playback, _| playback.shutdown());
        self.preferences
            .update(cx, |preferences, _| preferences.finish());
        self.playback
            .update(cx, |playback, _| playback.finish_background_tasks());
    }

    pub(super) fn inactive_window_frame_interval(&self, cx: &App) -> Option<Duration> {
        let lyrics = if self.cover_backdrop_visible {
            combined_lyric_frame_interval(
                self.preferences
                    .read(cx)
                    .settings
                    .lyric_highlight_frame_rate,
                self.preferences.read(cx).settings.lyric_scroll_frame_rate,
            )
        } else {
            Some(crate::INACTIVE_WINDOW_FRAME_INTERVAL)
        };
        match (
            lyrics,
            self.preferences
                .read(cx)
                .settings
                .progress_frame_rate
                .frame_interval(),
        ) {
            (Some(lyrics), Some(progress)) => Some(lyrics.min(progress)),
            _ => None,
        }
    }

    pub(super) fn set_cover_backdrop_expanded(
        &mut self,
        expanded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cover_backdrop_expanded = expanded;
        if !expanded {
            self.lyric_player_revealed = false;
            self.cover_backdrop_fully_expanded = false;
        }
        if expanded && !self.cover_backdrop_visible {
            self.cover_backdrop_visible = true;
            self.lyrics_view
                .update(cx, |view, _| view.reset_lyric_animation_frames());
        }
        window.set_inactive_frame_interval(self.inactive_window_frame_interval(cx));
        self.playback
            .update(cx, |playback, _| playback.wake_playback_tick());
        cx.notify();
    }

    fn lyrics_expansion_progress(&mut self, window: &mut Window, cx: &mut Context<Self>) -> f32 {
        // 裁剪与 CSD、时长颜色取同一条动画；子视图中的同名 transition 会形成独立状态。
        let animation = self.preferences.read(cx).settings.lyric_transition;
        let duration = Duration::from_millis(u64::from(animation.duration_ms));
        let progress = transition(
            ("cover-backdrop", "expansion-progress"),
            if self.cover_backdrop_expanded { 1. } else { 0. },
            Transition::new(duration).ease(move |t| animation.curve.sample(t)),
            window,
            cx,
        );
        if self.cover_backdrop_expanded && progress >= 1. {
            self.cover_backdrop_fully_expanded = true;
        }
        let visible = self.cover_backdrop_expanded || progress > 0.;
        if self.cover_backdrop_visible != visible {
            self.cover_backdrop_visible = visible;
            window.set_inactive_frame_interval(self.inactive_window_frame_interval(cx));
        }
        progress
    }

    fn sync_track_presentation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (bool, Option<Arc<RenderImage>>) {
        let state = &self.playback.read(cx).state;
        let track = state.track_arc().cloned();
        let pending = state.load.pending_presentation();
        let position = state.position;
        let duration = state.duration();
        let show_lyrics = window.is_visible() && self.cover_backdrop_visible;
        let small_size = player_cover_size(window);
        let large_size = show_lyrics.then(|| lyrics_cover_size(window)).flatten();
        let load_covers = |track: Option<&Track>, window: &mut Window, cx: &mut Context<Self>| {
            let Some(url) = window
                .is_visible()
                .then_some(track)
                .flatten()
                .and_then(|track| track.cover_url.as_deref())
            else {
                return (Some(None), Some(None));
            };
            self.image_cache.update(cx, |cache, cx| {
                let small = cache.cover(url, small_size, window, cx).map(Result::ok);
                let large = match large_size {
                    Some(size) => cache.cover(url, size, window, cx).map(Result::ok),
                    None => Some(None),
                };
                (small, large)
            })
        };
        let (small, large) = load_covers(track.as_deref(), window, cx);
        if let Some((generation, deadline)) = pending {
            let lyrics_waiting = show_lyrics
                && track.as_ref().is_some_and(|track| {
                    let lyrics = self.lyrics.read(cx);
                    lyrics.loading.contains(&track.mid) && !lyrics.adopted.contains(&track.mid)
                });
            let like_waiting = track.as_ref().is_some_and(|track| {
                let browser = self.browser.read(cx);
                browser.liked_state_loading.contains(&track.mid)
                    && !browser.liked_tracks.contains_key(&track.mid)
            });
            if window.is_visible()
                && cx.background_executor().now() < deadline
                && (small.is_none() || large.is_none() || lyrics_waiting || like_waiting)
            {
                let (old_small, old_large) = window
                    .with_element_namespace("displayed-track", |window| {
                        load_covers(self.displayed_track.as_deref(), window, cx)
                    });
                self.sync_lyrics_view(
                    true,
                    old_large.flatten(),
                    track.and_then(|track| track.cover_url.clone()),
                    cx,
                );
                return (true, old_small.flatten());
            }
            if let Some(duration) = duration {
                self.progress
                    .update(cx, |view, cx| view.start_track(position, duration, cx));
            }
            let playback = self.playback.clone();
            cx.defer(move |cx| {
                playback.update(cx, |playback, _| playback.state.load.present(generation))
            });
        }
        self.displayed_track = track;
        self.sync_lyrics_view(false, large.flatten(), None, cx);
        (false, small.flatten())
    }

    fn sync_lyrics_view(
        &mut self,
        waiting: bool,
        cover_image: Option<Arc<RenderImage>>,
        preload_cover_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let track = self.displayed_track.as_deref();
        let mid = track.map(|track| track.mid.clone()).unwrap_or_default();
        let cache = self.lyrics.read(cx);
        let content = if let Some(lyrics) = cache.adopted.peek(&mid) {
            LyricsContent::Ready(lyrics.parsed.clone())
        } else if cache.loading.contains(&mid) {
            LyricsContent::Loading
        } else if let Some(error) = cache.errors.peek(&mid) {
            LyricsContent::Error(error.clone())
        } else {
            LyricsContent::Unloaded
        };
        let preferences = self.preferences.read(cx);
        let settings = &preferences.settings;
        let playback = &self.playback.read(cx).state;
        let input = LyricsInput {
            mid,
            cover_url: track.and_then(|track| track.cover_url.clone()),
            cover_image,
            preload_cover_url,
            duration: track.map(|track| Duration::from_secs(track.duration_seconds)),
            content,
            font: preferences.fonts.lyrics.clone(),
            font_scale: settings.lyric_font_scale,
            line_spacing: settings.lyric_line_spacing,
            glow_percent: settings.lyric_glow_percent,
            background_blur_percent: settings.lyric_background_blur_percent,
            highlight_frame_rate: settings.lyric_highlight_frame_rate,
            scroll_frame_rate: settings.lyric_scroll_frame_rate,
            waiting,
            advancing: !waiting && playback.is_advancing(),
            auto_hide_player: settings.lyric_player_bar == LyricPlayerBar::AutoHide,
            expanded: self.cover_backdrop_expanded,
            visible: self.cover_backdrop_visible,
        };
        let position = playback.position;
        self.lyrics_view
            .update(cx, |view, cx| view.set_input(input, position, cx));
    }

    fn set_lyric_player_bar(&mut self, mode: LyricPlayerBar, cx: &mut Context<Self>) {
        self.lyric_player_revealed = false;
        self.preferences.update(cx, |preferences, cx| {
            preferences.settings.lyric_player_bar = mode;
            cx.notify();
        });
        self.preferences.read(cx).save();
    }

    fn show_lyric_player_toggle(&self, cx: &App) -> bool {
        self.cover_backdrop_fully_expanded
            && self.preferences.read(cx).settings.lyric_player_bar != LyricPlayerBar::Fixed
    }

    fn lyric_player_toggle(&self, mode: LyricPlayerBar, cx: &Context<Self>) -> Div {
        let (icon, label, next) = match mode {
            LyricPlayerBar::AutoHide => {
                (MediaIcon::ChevronUp, "固定播放栏", LyricPlayerBar::Pinned)
            }
            _ => (
                MediaIcon::ChevronDown,
                "自动收起播放栏",
                LyricPlayerBar::AutoHide,
            ),
        };
        div()
            .absolute()
            .top(px(-36.))
            .left(relative(0.5))
            .ml(-px(22.))
            .occlude()
            .child(
                Button::new("toggle-lyric-player")
                    .ghost()
                    .w(px(44.))
                    .h(px(24.))
                    .rounded_full()
                    .bg(cx.theme().foreground.opacity(0.06))
                    .p_0()
                    .tooltip(label)
                    .child(tinted_media_icon(icon, cx.theme().foreground, px(18.)))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_lyric_player_bar(next, cx)),
                    ),
            )
    }

    fn track_lyric_player(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.pressed_button.is_some() || self.quality_menu_open {
            return;
        }
        let distance = window.viewport_size().height - event.position.y;
        let threshold = if self.lyric_player_revealed {
            PLAYER_BAR_HEIGHT + 52.
        } else {
            36.
        };
        let reveal = distance <= px(threshold);
        if self.lyric_player_revealed != reveal {
            self.lyric_player_revealed = reveal;
            cx.notify();
        }
    }

    fn render_lyrics_layer(
        &self,
        available_height: Pixels,
        revealed_height: Pixels,
        cx: &Context<Self>,
    ) -> AnyElement {
        if revealed_height <= px(0.)
            || (self.displayed_track.is_none() && self.playback.read(cx).state.track().is_none())
        {
            return div().into_any_element();
        }
        let settings = &self.preferences.read(cx).settings;
        let style = settings.lyric_transition.style;
        let auto_hide = self.cover_backdrop_fully_expanded
            && settings.lyric_player_bar == LyricPlayerBar::AutoHide;
        let extension = if settings.lyric_player_surface.material != PlayerMaterial::Solid
            || settings.lyric_player_bar != LyricPlayerBar::Fixed
        {
            px(PLAYER_BAR_HEIGHT)
        } else {
            px(0.)
        };
        // 只有已展开的裁剪区域遮挡输入，透明的未展开区域仍交给普通页面。
        div()
            .id("cover-backdrop")
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(PLAYER_BAR_HEIGHT) - extension)
            .h(available_height + extension)
            .overflow_hidden()
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(revealed_height + extension)
                    .when(auto_hide, |layer| {
                        layer
                            .on_mouse_move(cx.listener(Self::track_lyric_player))
                            .on_mouse_exit(cx.listener(|this, _, _, cx| {
                                if this.lyric_player_revealed {
                                    this.lyric_player_revealed = false;
                                    cx.notify();
                                }
                            }))
                    })
                    .overflow_hidden()
                    .occlude()
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .map(|layer| match style {
                                LyricTransitionStyle::Reveal => layer.bottom_0(),
                                LyricTransitionStyle::Slide => layer.top_0(),
                            })
                            .h(available_height + extension)
                            .child(
                                self.lyrics_view
                                    .clone()
                                    .cached(StyleRefinement::default().size_full()),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_window_controls(
        &self,
        foreground: Hsla,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lyrics_controls = self.cover_backdrop_expanded;
        let control_hover_background = cx.theme().background.opacity(0.58);
        let control_variant = ButtonCustomVariant::new(cx)
            .foreground(foreground)
            .hover(control_hover_background)
            .active(control_hover_background);
        h_flex()
            .absolute()
            .top(px(WINDOW_CONTROL_TOP))
            .right(px(16.))
            .children([
                div()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new("window-minimize")
                            .when(lyrics_controls, |button| button.custom(control_variant))
                            .when(!lyrics_controls, |button| button.ghost())
                            .size(px(WINDOW_CONTROL_SIZE))
                            .p_0()
                            .child(tinted_media_icon(
                                MediaIcon::WindowMinimize,
                                foreground,
                                px(16.),
                            ))
                            .on_click(|_, window, _| window.minimize_window()),
                    ),
                div()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new("window-maximize")
                            .when(lyrics_controls, |button| button.custom(control_variant))
                            .when(!lyrics_controls, |button| button.ghost())
                            .size(px(WINDOW_CONTROL_SIZE))
                            .p_0()
                            .child(tinted_media_icon(
                                if window.is_maximized() {
                                    MediaIcon::WindowRestore
                                } else {
                                    MediaIcon::WindowMaximize
                                },
                                foreground,
                                px(16.),
                            ))
                            .on_click(|_, window, _| window.zoom_window()),
                    ),
                div()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new("window-close")
                            .when(lyrics_controls, |button| button.custom(control_variant))
                            .when(!lyrics_controls, |button| button.ghost())
                            .size(px(WINDOW_CONTROL_SIZE))
                            .p_0()
                            .child(tinted_media_icon(
                                MediaIcon::WindowClose,
                                foreground,
                                px(16.),
                            ))
                            .on_click(|_, window, _| window.remove_window()),
                    ),
            ])
            .into_any_element()
    }

    fn render_main(
        &mut self,
        expansion_progress: f32,
        waiting: bool,
        small_cover: Option<Arc<RenderImage>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let client_decorations = matches!(window.window_decorations(), Decorations::Client { .. });
        let popover_open = self.account_menu_open || self.quality_menu_open;
        let lyric_foreground = self
            .lyrics_view
            .update(cx, |view, cx| view.prepare_backdrop(window, cx));
        let available_height = (window.viewport_size().height - px(PLAYER_BAR_HEIGHT)).max(px(0.));
        let revealed_height = available_height * expansion_progress;
        let backdrop_top = available_height - revealed_height;
        let overlay_foreground = |normal: Hsla, top, height| {
            let Some(lyrics) = lyric_foreground.filter(|_| revealed_height > px(0.)) else {
                return normal;
            };
            match backdrop_coverage(backdrop_top, top, height) {
                0. => normal,
                1. => lyrics,
                amount => Rgba::interpolate(normal.to_rgb(), lyrics.to_rgb(), amount).into(),
            }
        };
        let time_foreground = overlay_foreground(
            cx.theme().secondary_foreground,
            available_height - px(EDGE_TIME_LABEL_OFFSET),
            px(20.),
        );
        let settings = &self.preferences.read(cx).settings;
        let mode = settings.lyric_player_bar;
        let surface = settings.lyric_player_surface;
        let background = player_background(surface, expansion_progress, cx);
        let hidden = self.cover_backdrop_fully_expanded
            && mode == LyricPlayerBar::AutoHide
            && !self.lyric_player_revealed
            && !popover_open;
        let offset = transition(
            ("lyric-player", "hidden"),
            if hidden { 1. } else { 0. },
            Transition::new(Duration::from_millis(100)),
            window,
            cx,
        );
        let player = self.render_player_bar(
            waiting,
            small_cover,
            time_foreground,
            background,
            window,
            cx,
        );
        let player = div()
            .relative()
            .w_full()
            .h(px(PLAYER_BAR_HEIGHT))
            .flex_shrink_0()
            .top(px(PLAYER_BAR_HEIGHT + 44.) * offset)
            .when(
                surface.material == PlayerMaterial::Frosted
                    && surface.frosted_opacity < 100
                    && expansion_progress > 0.
                    && offset < 1.,
                |bar| {
                    bar.child(self.lyrics_view.update(cx, |view, cx| {
                        view.player_frost(surface.frosted_blur, window, cx)
                    }))
                },
            )
            .child(player)
            .when(self.show_lyric_player_toggle(cx), |bar| {
                bar.child(self.lyric_player_toggle(mode, cx))
            });
        self.browser.update(cx, |browser, cx| {
            if browser.account_menu_open != self.account_menu_open {
                browser.account_menu_open = self.account_menu_open;
                cx.notify();
            }
        });
        v_flex()
            .relative()
            .size_full()
            .image_cache(self.image_cache.clone())
            .font(self.preferences.read(cx).fonts.ui.clone())
            .text_size(TEXT_BASE * text_scale(cx).body)
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(if self.cover_backdrop_fully_expanded {
                div().flex_1().min_h_0().into_any_element()
            } else {
                browser::browsing_area(&self.browser, window, cx)
            })
            .child(self.render_lyrics_layer(available_height, revealed_height, cx))
            .child(player)
            .when(popover_open, |this| {
                this.child(
                    deferred(
                        div()
                            .id("popover-dismiss-layer")
                            .absolute()
                            .inset_0()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.dismiss_popovers(cx);
                                }),
                            ),
                    )
                    .with_priority(5),
                )
            })
            .when(client_decorations, |this| {
                let foreground = overlay_foreground(
                    cx.theme().foreground,
                    px(WINDOW_CONTROL_TOP),
                    px(WINDOW_CONTROL_SIZE),
                );
                this.child(
                    deferred(self.render_window_controls(foreground, window, cx)).with_priority(20),
                )
            })
            .into_any_element()
    }
}

impl Render for LyruneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.cover_backdrop_visible && self.playback.read(cx).state.is_advancing() {
            self.playback.update(cx, |playback, _| {
                playback.state.position = playback
                    .state
                    .audio
                    .as_deref()
                    .map(AudioPlayer::position)
                    .unwrap_or_default();
            });
        }

        let expansion_progress = self.lyrics_expansion_progress(window, cx);
        let (waiting, small_cover) = self.sync_track_presentation(window, cx);
        // 自己持有通知列表，使其继续位于歌词之上、延后绘制的菜单之下。
        let notification_layer = div()
            .absolute()
            .top_0()
            .left(px(-42.))
            .size_full()
            .child(self.notifications.clone());
        if self.account.read(cx).state == AccountState::SignedIn {
            div()
                .relative()
                .size_full()
                .track_focus(&self.window_focus)
                .when(!self.account_menu_open && !self.quality_menu_open, |this| {
                    this.key_context(if self.cover_backdrop_expanded {
                        "LyruneShortcuts"
                    } else {
                        "LyruneShortcuts Browsing"
                    })
                })
                .on_action(cx.listener(|this, action: &RunShortcut, window, cx| {
                    match action.0 {
                        ShortcutAction::OpenSettings => {
                            if this.cover_backdrop_expanded {
                                this.set_cover_backdrop_expanded(false, window, cx);
                            }
                            this.browser
                                .update(cx, |browser, cx| browser.show_settings(window, cx));
                        }
                        ShortcutAction::NavigateBack => this
                            .browser
                            .update(cx, |browser, cx| browser.navigate_back(window, cx)),
                        ShortcutAction::NavigateForward => this
                            .browser
                            .update(cx, |browser, cx| browser.navigate_forward(window, cx)),
                        ShortcutAction::TogglePlayback => this
                            .playback
                            .update(cx, |playback, cx| playback.toggle_playback(cx)),
                        ShortcutAction::PreviousTrack => this
                            .playback
                            .update(cx, |playback, cx| playback.play_previous(cx)),
                        ShortcutAction::NextTrack => this
                            .playback
                            .update(cx, |playback, cx| playback.play_next(false, cx)),
                        ShortcutAction::SeekBackward | ShortcutAction::SeekForward => {
                            this.playback.update(cx, |playback, cx| {
                                playback
                                    .seek_by_shortcut(action.0 == ShortcutAction::SeekForward, cx)
                            })
                        }
                    }
                }))
                .child(self.render_main(expansion_progress, waiting, small_cover, window, cx))
                .child(notification_layer)
                .into_any_element()
        } else {
            let client_decorations =
                matches!(window.window_decorations(), Decorations::Client { .. });
            div()
                .relative()
                .size_full()
                .track_focus(&self.window_focus)
                .child(self.render_login(window, cx))
                .child(notification_layer)
                .when(client_decorations, |this| {
                    let foreground = cx.theme().foreground;
                    this.child(
                        deferred(self.render_window_controls(foreground, window, cx))
                            .with_priority(20),
                    )
                })
                .into_any_element()
        }
    }
}
