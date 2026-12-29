//! 歌曲信息、播放按钮与音量控件；进度条是同级视图，逐帧刷新不重建这里。

use std::{sync::Arc, time::Duration};

use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    popover::Popover,
    scroll::{Scrollbar, ScrollbarMode},
    slider::{Slider, SliderEvent, SliderState},
    v_flex,
};
use lyrune_api::{Quality, SearchAlbum, SearchArtist, Track};
use smallvec::SmallVec;

use super::progress_view::{PlaybackProgressView, ProgressInput};
use super::{LyruneView, PLAYER_BAR_HEIGHT};
use crate::design::{ButtonLabel as _, ColorTheme, TEXT_BASE, TEXT_SM, TEXT_XS, text_scale};
use crate::http::CachedImageFile;
use crate::icons::{MediaIcon, media_icon, media_icon_hsla, tinted_media_icon};
use crate::library::format_duration;
use crate::settings::{LyricPlayerBar, RepeatMode};

#[derive(Clone, PartialEq)]
pub(super) struct PlayerInput {
    pub(super) liked: Option<bool>,
    pub(super) cover: Option<Arc<RenderImage>>,
    pub(super) active_quality: Quality,
    pub(super) available_qualities: SmallVec<[Quality; Quality::ALL.len()]>,
    pub(super) loading_qualities: bool,
    pub(super) loading: bool,
    pub(super) show_pause: bool,
    pub(super) queue_empty: bool,
    pub(super) browsed_tracks_empty: bool,
    pub(super) shuffle: bool,
    pub(super) repeat_mode: RepeatMode,
    pub(super) volume: f32,
    pub(super) color_theme: ColorTheme,
    pub(super) expanded: bool,
    lyric_bar_toggle: Option<LyricPlayerBar>,
    pub(super) quality_menu_open: bool,
}

pub(super) enum PlayerAction {
    ToggleLyrics,
    QueueOpen(bool),
    SetLyricBar(LyricPlayerBar),
    Album(SearchAlbum),
    Artist(SearchArtist),
    ToggleLike,
    Shuffle,
    Previous,
    TogglePlayback,
    PrefetchNextTrack,
    Next,
    Repeat,
    ToggleMute,
    QueueTrack(String),
    Quality(Quality),
    PrefetchQuality,
    ToggleQuality,
    Volume { value: f32, persist: bool },
}

pub(super) struct PlayerControlsView {
    track: Option<Arc<Track>>,
    input: PlayerInput,
    next_hovered: bool,
    volume_slider: Entity<SliderState>,
    // 按播放顺序排列的队列快照，只在 queue_version 变化时替换。
    queue_tracks: Arc<[Arc<Track>]>,
    queue_version: u64,
    queue_scroll: UniformListScrollHandle,
    _subscription: Subscription,
    #[cfg(test)]
    render_count: usize,
}

impl EventEmitter<PlayerAction> for PlayerControlsView {}

fn volume_slider_state(value: f32) -> SliderState {
    SliderState::new()
        .min(0.)
        .max(1.)
        .step(0.01)
        .default_value(value)
}

impl PlayerControlsView {
    pub(super) fn new(
        volume: f32,
        color_theme: ColorTheme,
        quality: Quality,
        cx: &mut Context<Self>,
    ) -> Self {
        let volume_slider = cx.new(|_| volume_slider_state(volume));
        let subscription = cx.subscribe(&volume_slider, |_, _, event, cx| {
            let (value, persist) = match event {
                SliderEvent::Change(value) => (value.end(), false),
                SliderEvent::Release(value) => (value.end(), true),
            };
            cx.emit(PlayerAction::Volume { value, persist });
        });
        Self {
            track: None,
            input: PlayerInput {
                liked: None,
                cover: None,
                active_quality: quality,
                available_qualities: SmallVec::new(),
                loading_qualities: false,
                loading: false,
                show_pause: false,
                queue_empty: true,
                browsed_tracks_empty: true,
                shuffle: false,
                repeat_mode: RepeatMode::Off,
                volume,
                color_theme,
                expanded: false,
                lyric_bar_toggle: None,
                quality_menu_open: false,
            },
            next_hovered: false,
            volume_slider,
            queue_tracks: Arc::new([]),
            queue_version: 0,
            queue_scroll: UniformListScrollHandle::new(),
            _subscription: subscription,
            #[cfg(test)]
            render_count: 0,
        }
    }

    pub(super) fn set_input(
        &mut self,
        track: Option<Arc<Track>>,
        input: PlayerInput,
        cx: &mut Context<Self>,
    ) {
        let same_track = match (&self.track, &track) {
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            (None, None) => true,
            _ => false,
        };
        if same_track && self.input == input {
            return;
        }
        if self.next_hovered
            && let Some(new) = &track
            && self.track.as_ref().is_none_or(|old| old.mid != new.mid)
        {
            cx.emit(PlayerAction::PrefetchNextTrack);
        }
        self.track = track;
        self.input = input;
        let view = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = view.update(cx, |_, cx| cx.notify());
        });
    }

    pub(super) fn set_queue(
        &mut self,
        version: u64,
        tracks: Arc<[Arc<Track>]>,
        cx: &mut Context<Self>,
    ) {
        self.queue_version = version;
        self.queue_tracks = tracks;
        cx.notify();
    }

    pub(super) fn set_volume(&mut self, volume: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.volume_slider
            .update(cx, |slider, cx| slider.set_value(volume, window, cx));
    }

    #[cfg(target_os = "linux")]
    pub(super) fn reset_volume(&mut self, volume: f32, cx: &mut Context<Self>) {
        self.volume_slider.update(cx, |slider, cx| {
            *slider = volume_slider_state(volume);
            cx.notify();
        });
    }

    fn render_quality_selector(&mut self, has_track: bool, cx: &mut Context<Self>) -> AnyElement {
        let scale = text_scale(cx);
        let theme = cx.theme().clone();
        let active_quality = self.input.active_quality;
        let disabled =
            !has_track || self.input.loading || self.input.available_qualities.is_empty();
        let pending = self.input.quality_menu_open && self.input.loading_qualities;
        let show_menu = self.input.quality_menu_open && !self.input.loading_qualities;
        let options = self
            .input
            .available_qualities
            .iter()
            .rev()
            .copied()
            .map(|quality| {
                Button::new(format!("quality-{}", quality.cache_id()))
                    .sized_label(quality.label(), TEXT_SM * scale.body)
                    .ghost()
                    .w_full()
                    .h(px(44.))
                    .selected(quality == active_quality)
                    .on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(PlayerAction::Quality(quality))),
                    )
            });

        div()
            .id("quality-hover")
            .relative()
            .on_hover(cx.listener(move |this, hovered, _, cx| {
                if *hovered && !disabled && !this.input.quality_menu_open {
                    cx.emit(PlayerAction::PrefetchQuality);
                }
            }))
            .child(
                Button::new("quality-selector")
                    .debug_selector(|| "quality-selector".to_owned())
                    .sized_label(
                        if pending {
                            "查询中…"
                        } else {
                            active_quality.badge_label()
                        },
                        TEXT_SM * scale.small,
                    )
                    .outline()
                    .w(px(92.))
                    .px_1()
                    .h(px(34.))
                    .flex_shrink_0()
                    .rounded(px(7.))
                    .tooltip("切换音质")
                    .when(self.input.loading, |button| {
                        button
                            .bg(theme.input_background())
                            .border_color(theme.input)
                            .text_color(theme.button_foreground)
                    })
                    .disabled(disabled)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PlayerAction::ToggleQuality))),
            )
            .when(show_menu, |this| {
                this.child(
                    deferred(
                        v_flex()
                            .debug_selector(|| "quality-menu".to_owned())
                            .absolute()
                            .bottom(px(42.))
                            .right_0()
                            .w(px(220.))
                            .gap_1()
                            .p_2()
                            .rounded(theme.radius_lg)
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.popover)
                            .shadow_lg()
                            .occlude()
                            .child(
                                div()
                                    .px_2()
                                    .pb_1()
                                    .text_size(TEXT_XS * scale.small)
                                    .font_medium()
                                    .text_color(theme.muted_foreground)
                                    .child("当前歌曲可用音质"),
                            )
                            .children(options),
                    )
                    .with_priority(20),
                )
            })
            .into_any_element()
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
                    .debug_selector(|| "toggle-lyric-player".into())
                    .ghost()
                    .w(px(44.))
                    .h(px(24.))
                    .rounded_full()
                    .bg(cx.theme().foreground.opacity(0.06))
                    .p_0()
                    .tooltip(label)
                    .child(tinted_media_icon(icon, cx.theme().foreground, px(18.)))
                    .on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(PlayerAction::SetLyricBar(next))),
                    ),
            )
    }

    fn render_queue(&self, icon_foreground: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let tracks = self.queue_tracks.clone();
        let scroll = self.queue_scroll.clone();
        let current_mid = self.track.as_ref().map(|track| track.mid.clone());
        let controls = cx.entity().downgrade();
        let queue_owner = controls.clone();
        let open_tracks = tracks.clone();
        let open_track = self.track.clone();
        let open_scroll = scroll.clone();
        Popover::new("playback-queue")
            .anchor(Anchor::BottomRight)
            .on_open_change(move |open, _, cx| {
                let _ = queue_owner.update(cx, |_, cx| cx.emit(PlayerAction::QueueOpen(*open)));
                if *open
                    && let Some(current) = &open_track
                    && let Some(index) = open_tracks
                        .iter()
                        .position(|track| track.mid == current.mid)
                {
                    open_scroll.scroll_to_item_strict(index, ScrollStrategy::Center);
                }
            })
            .trigger(
                Button::new("queue")
                    .debug_selector(|| "queue".to_owned())
                    .ghost()
                    .rounded(px(999.))
                    .size(px(36.))
                    .p_0()
                    .tooltip("播放队列")
                    .child(media_icon(MediaIcon::Queue, icon_foreground, px(19.))),
            )
            .content(move |_, _, cx| {
                let scale = text_scale(cx);
                let muted = cx.theme().muted_foreground;
                let header = h_flex()
                    .justify_between()
                    .child(
                        div()
                            .text_size(TEXT_BASE * scale.title)
                            .font_semibold()
                            .child("播放队列"),
                    )
                    .child(
                        div()
                            .text_size(TEXT_SM * scale.small)
                            .text_color(muted)
                            .child(format!("{} 首", tracks.len())),
                    );
                let body = if tracks.is_empty() {
                    div()
                        .p_4()
                        .text_size(TEXT_SM * scale.body)
                        .text_color(muted)
                        .child("播放队列为空")
                        .into_any_element()
                } else {
                    let count = tracks.len();
                    let tracks = tracks.clone();
                    let current_mid = current_mid.clone();
                    let controls = controls.clone();
                    let rows =
                        move |range: std::ops::Range<usize>, _: &mut Window, cx: &mut App| {
                            let theme = cx.theme();
                            range
                                .map(|index| {
                                    let track = &tracks[index];
                                    let current = current_mid.as_ref() == Some(&track.mid);
                                    let controls = controls.clone();
                                    let mid = track.mid.clone();
                                    h_flex()
                                        .id(("queue-track", index))
                                        .w_full()
                                        .debug_selector(move || format!("queue-track-{index}"))
                                        .cursor_pointer()
                                        .gap_3()
                                        .p_2()
                                        .rounded(theme.radius)
                                        .when(current, |row| {
                                            row.bg(theme.secondary).text_color(theme.primary)
                                        })
                                        .hover(|style| style.bg(theme.secondary))
                                        .on_click(move |_, _, cx| {
                                            let action = PlayerAction::QueueTrack(mid.clone());
                                            let _ = controls.update(cx, |_, cx| cx.emit(action));
                                        })
                                        .child(
                                            div()
                                                .w(px(28.))
                                                .text_size(TEXT_SM * scale.small)
                                                .text_color(theme.muted_foreground)
                                                .child((index + 1).to_string()),
                                        )
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .text_size(TEXT_SM * scale.body)
                                                        .child(track.title.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .text_size(TEXT_XS * scale.small)
                                                        .text_color(theme.muted_foreground)
                                                        .child(track.artists.clone()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(TEXT_XS * scale.small)
                                                .text_color(theme.muted_foreground)
                                                .child(format_duration(track.duration_seconds)),
                                        )
                                })
                                .collect::<Vec<_>>()
                        };
                    div()
                        .relative()
                        .child(
                            uniform_list("queue-tracks", count, rows)
                                .with_sizing_behavior(ListSizingBehavior::Infer)
                                .max_h(px(420.))
                                .pr(Scrollbar::width())
                                .track_scroll(&scroll)
                                .map(|list| {
                                    gpui_base::ScrollBounce::new("queue-wheel", &scroll, list)
                                        .enabled(false)
                                }),
                        )
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .debug_selector(|| "queue-scrollbar-viewport".to_owned())
                                .child(
                                    Scrollbar::vertical(&scroll)
                                        .id("queue-scrollbar")
                                        .mode(ScrollbarMode::Always)
                                        .viewport_from_layout(),
                                ),
                        )
                        .into_any_element()
                };
                v_flex().w(px(320.)).gap_3().p_2().child(header).child(body)
            })
            .into_any_element()
    }
}

pub(super) fn player_cover_size(window: &Window) -> Pixels {
    if window.viewport_size().width < px(900.) {
        px(44.)
    } else {
        px(52.)
    }
}

impl Render for PlayerControlsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.render_count += 1;
        }
        let scale = text_scale(cx);
        let compact = window.viewport_size().width < px(1120.);
        let narrow = window.viewport_size().width < px(900.);
        let track = self.track.clone();
        let has_track = track.is_some();
        let quality_selector = self.render_quality_selector(has_track, cx);
        let palette = self.input.color_theme.palette();
        let icon_foreground = palette.foreground;
        let queue = self.render_queue(icon_foreground, cx);
        let theme = cx.theme();
        let loading = self.input.loading;
        let show_pause = self.input.show_pause;
        let icon_accent = palette.primary;
        let cover_size = player_cover_size(window);
        let cover = match self.input.cover.clone() {
            Some(cover) => div()
                .id("player-cover")
                .relative()
                .size(cover_size)
                .flex_shrink_0()
                .rounded(px(10.))
                .overflow_hidden()
                .child(
                    img(cover)
                        .size_full()
                        .rounded(px(10.))
                        .object_fit(ObjectFit::Cover),
                )
                .child(
                    div()
                        .id("toggle-cover-backdrop")
                        .absolute()
                        .inset_0()
                        .rounded(px(10.))
                        .opacity(0.)
                        .hover(|style| style.opacity(1.))
                        .bg(black().opacity(0.38))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(media_icon(
                            if self.input.expanded {
                                MediaIcon::ChevronDown
                            } else {
                                MediaIcon::ChevronUp
                            },
                            "#ffffff",
                            px(24.),
                        ))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PlayerAction::ToggleLyrics))),
                )
                .into_any_element(),
            None => div()
                .id("player-cover")
                .size(cover_size)
                .flex_shrink_0()
                .rounded(px(10.))
                .bg(theme.muted)
                .text_color(theme.muted_foreground)
                .flex()
                .items_center()
                .justify_center()
                .child(media_icon_hsla(
                    MediaIcon::Play,
                    theme.muted_foreground,
                    px(18.),
                ))
                .when(has_track, |cover| {
                    cover.cursor_pointer().on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(PlayerAction::ToggleLyrics);
                    }))
                })
                .into_any_element(),
        };
        let title_text = track
            .as_ref()
            .map(|track| track.title.clone())
            .unwrap_or_else(|| "尚未播放".to_owned());
        let album_link = track.as_ref().and_then(|track| {
            (!track.album_mid.trim().is_empty() && !track.album.trim().is_empty()).then(|| {
                SearchAlbum {
                    mid: track.album_mid.clone(),
                    title: track.album.clone(),
                    cover_url: track.cover_url.clone(),
                    artist: track.artists.clone(),
                }
            })
        });
        let metadata_max_width = if narrow {
            px(100.)
        } else if compact {
            px(138.)
        } else {
            px(202.)
        };
        let title = div()
            .id("player-track-title")
            .text_size(TEXT_BASE * scale.body)
            .self_start()
            .max_w(metadata_max_width)
            .truncate()
            .font_medium()
            .when_some(album_link, |this, album| {
                let hover_color = theme.primary;
                this.cursor_pointer()
                    .hover(move |style| style.text_color(hover_color))
                    .on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(PlayerAction::Album(album.clone()))),
                    )
            })
            .child(title_text);
        let liked = self.input.liked;
        let artists = match track.as_ref() {
            Some(track) if !track.artist_details.is_empty() => {
                let mut links = Vec::with_capacity(track.artist_details.len() * 2 - 1);
                for (index, artist) in track.artist_details.iter().cloned().enumerate() {
                    if index > 0 {
                        links.push(
                            div()
                                .flex_shrink_0()
                                .text_color(theme.muted_foreground)
                                .child(" / ")
                                .into_any_element(),
                        );
                    }
                    let name = artist.name.clone();
                    let hover_color = theme.primary;
                    links.push(
                        div()
                            .id(format!("player-artist-{index}"))
                            .flex_shrink_0()
                            .cursor_pointer()
                            .text_color(theme.secondary_foreground)
                            .hover(move |style| style.text_color(hover_color))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(PlayerAction::Artist(artist.clone()))
                            }))
                            .child(name)
                            .into_any_element(),
                    );
                }
                h_flex()
                    .self_start()
                    .max_w(metadata_max_width)
                    .min_w_0()
                    .overflow_hidden()
                    .text_size(TEXT_SM * scale.small)
                    .children(links)
                    .into_any_element()
            }
            Some(track) => div()
                .self_start()
                .max_w(metadata_max_width)
                .truncate()
                .text_size(TEXT_SM * scale.small)
                .text_color(theme.secondary_foreground)
                .child(track.artists.clone())
                .into_any_element(),
            None => div()
                .self_start()
                .max_w(metadata_max_width)
                .truncate()
                .text_size(TEXT_SM * scale.small)
                .text_color(theme.secondary_foreground)
                .child("从播放列表中双击一首歌曲")
                .into_any_element(),
        };

        let content = h_flex()
            .size_full()
            .px_5()
            .gap_4()
            .child(
                h_flex()
                    .w(if narrow {
                        px(190.)
                    } else if compact {
                        px(236.)
                    } else {
                        px(300.)
                    })
                    .min_w_0()
                    .gap_3()
                    .child(cover)
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap(px(18.))
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .max_w(metadata_max_width)
                                    .gap_1()
                                    .child(title)
                                    .child(artists),
                            )
                            .when(has_track, |info| {
                                let Some(liked) = liked else {
                                    return info.child(div().size(px(30.)));
                                };
                                info.child(
                                    Button::new("like-current-track")
                                        .debug_selector(|| "like-current-track".to_owned())
                                        .ghost()
                                        .rounded(px(999.))
                                        .size(px(30.))
                                        .p_0()
                                        .tooltip(if liked { "取消喜欢" } else { "喜欢" })
                                        .child(media_icon_hsla(
                                            if liked {
                                                MediaIcon::HeartFilled
                                            } else {
                                                MediaIcon::Heart
                                            },
                                            if liked {
                                                theme.danger
                                            } else {
                                                theme.secondary_foreground
                                            },
                                            px(18.),
                                        ))
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(PlayerAction::ToggleLike)
                                        })),
                                )
                            }),
                    ),
            )
            .child(
                v_flex()
                    .relative()
                    .h_full()
                    .flex_1()
                    .min_w(px(280.))
                    .when_some(self.input.lyric_bar_toggle, |column, mode| {
                        column.child(self.lyric_player_toggle(mode, cx))
                    })
                    .items_center()
                    .justify_center()
                    .child(
                        h_flex()
                            .h(px(50.))
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .child(
                                Button::new("shuffle")
                                    .ghost()
                                    .rounded(px(999.))
                                    .size(px(44.))
                                    .p_0()
                                    .tooltip("随机播放")
                                    .toggled(self.input.shuffle)
                                    .disabled(self.input.queue_empty)
                                    .child(div().w(px(28.)).flex().justify_center().child(
                                        media_icon(
                                            MediaIcon::Shuffle,
                                            if self.input.shuffle {
                                                icon_accent
                                            } else {
                                                icon_foreground
                                            },
                                            px(18.),
                                        ),
                                    ))
                                    .on_click(
                                        cx.listener(|_, _, _, cx| cx.emit(PlayerAction::Shuffle)),
                                    ),
                            )
                            .child(
                                Button::new("previous")
                                    .ghost()
                                    .rounded(px(999.))
                                    .size(px(44.))
                                    .p_0()
                                    .tooltip("上一首")
                                    .disabled(self.track.is_none())
                                    .child(div().w(px(28.)).flex().justify_center().child(
                                        media_icon(MediaIcon::SkipBack, icon_foreground, px(20.)),
                                    ))
                                    .on_click(
                                        cx.listener(|_, _, _, cx| cx.emit(PlayerAction::Previous)),
                                    ),
                            )
                            .child(
                                Button::new("play-pause")
                                    .debug_selector(|| "play-pause".into())
                                    .primary()
                                    .rounded(px(999.))
                                    .size(px(48.))
                                    .p_0()
                                    .tooltip(if show_pause { "暂停" } else { "播放" })
                                    .when(loading, |button| button.bg(theme.button_primary))
                                    .disabled(
                                        loading
                                            || (self.track.is_none()
                                                && self.input.browsed_tracks_empty),
                                    )
                                    .child(media_icon(
                                        if show_pause {
                                            MediaIcon::Pause
                                        } else {
                                            MediaIcon::Play
                                        },
                                        self.input.color_theme.palette().primary_foreground,
                                        px(21.),
                                    ))
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(PlayerAction::TogglePlayback)
                                    })),
                            )
                            .child(
                                div()
                                    .id("next-hover")
                                    .on_hover(cx.listener(|this, hovered, _, cx| {
                                        this.next_hovered = *hovered;
                                        if *hovered && this.track.is_some() {
                                            cx.emit(PlayerAction::PrefetchNextTrack);
                                        }
                                    }))
                                    .child(
                                        Button::new("next")
                                            .debug_selector(|| "next".to_owned())
                                            .ghost()
                                            .rounded(px(999.))
                                            .size(px(44.))
                                            .p_0()
                                            .tooltip("下一首")
                                            .disabled(self.track.is_none())
                                            .child(div().w(px(28.)).flex().justify_center().child(
                                                media_icon(
                                                    MediaIcon::SkipForward,
                                                    icon_foreground,
                                                    px(20.),
                                                ),
                                            ))
                                            .on_click(cx.listener(|_, _, _, cx| {
                                                cx.emit(PlayerAction::Next)
                                            })),
                                    ),
                            )
                            .child(
                                Button::new("repeat")
                                    .ghost()
                                    .rounded(px(999.))
                                    .size(px(44.))
                                    .p_0()
                                    .tooltip(self.input.repeat_mode.label())
                                    .toggled(self.input.repeat_mode != RepeatMode::Off)
                                    .disabled(self.input.queue_empty)
                                    .child(div().w(px(28.)).flex().justify_center().child(
                                        media_icon(
                                            if self.input.repeat_mode == RepeatMode::One {
                                                MediaIcon::RepeatOne
                                            } else {
                                                MediaIcon::Repeat
                                            },
                                            if self.input.repeat_mode != RepeatMode::Off {
                                                icon_accent
                                            } else {
                                                icon_foreground
                                            },
                                            px(18.),
                                        ),
                                    ))
                                    .on_click(
                                        cx.listener(|_, _, _, cx| cx.emit(PlayerAction::Repeat)),
                                    ),
                            ),
                    ),
            )
            .when(!narrow, |bar| {
                bar.child(
                    h_flex()
                        .w(if compact { px(280.) } else { px(336.) })
                        .justify_end()
                        .gap_2()
                        .child(queue)
                        .child(quality_selector)
                        .child(
                            Button::new("mute")
                                .ghost()
                                .rounded(px(999.))
                                .size(px(44.))
                                .p_0()
                                .tooltip(if self.input.volume > 0. {
                                    "静音"
                                } else {
                                    "取消静音"
                                })
                                .child(div().w(px(28.)).flex().justify_center().child(media_icon(
                                    if self.input.volume > 0. {
                                        MediaIcon::Volume
                                    } else {
                                        MediaIcon::VolumeMuted
                                    },
                                    icon_foreground,
                                    px(19.),
                                )))
                                .on_click(
                                    cx.listener(|_, _, _, cx| cx.emit(PlayerAction::ToggleMute)),
                                ),
                        )
                        .child(Slider::new(&self.volume_slider).w(if compact {
                            px(82.)
                        } else {
                            px(118.)
                        })),
                )
            });

        content.into_any_element()
    }
}

impl LyruneView {
    pub(super) fn handle_player_action(
        &mut self,
        action: &PlayerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PlayerAction::SetLyricBar(mode) => self.set_lyric_player_bar(*mode, cx),
            PlayerAction::QueueOpen(open) => {
                self.queue_open = *open;
                cx.notify();
            }
            PlayerAction::ToggleLyrics => {
                self.set_cover_backdrop_expanded(!self.cover_backdrop_expanded, window, cx)
            }
            PlayerAction::Album(album) => {
                if self.cover_backdrop_expanded {
                    self.set_cover_backdrop_expanded(false, window, cx);
                }
                self.browser.update(cx, |browser, cx| {
                    browser.open_home_playlist(album.clone().into_playlist(), window, cx)
                });
            }
            PlayerAction::Artist(artist) => {
                if self.cover_backdrop_expanded {
                    self.set_cover_backdrop_expanded(false, window, cx);
                }
                self.browser.update(cx, |browser, cx| {
                    browser.open_search_artist(artist.clone(), window, cx)
                });
            }
            PlayerAction::ToggleLike => {
                if self
                    .playback
                    .read(cx)
                    .state
                    .load
                    .pending_presentation()
                    .is_none()
                {
                    self.browser
                        .update(cx, |browser, cx| browser.toggle_current_track_liked(cx));
                }
            }
            PlayerAction::Shuffle => self.playback.update(cx, |playback, cx| {
                playback.state.set_shuffle(!playback.state.shuffle);
                playback.persist_playback_options(cx);
                #[cfg(target_os = "linux")]
                playback.sync_mpris(false, cx);
                cx.notify();
            }),
            PlayerAction::Previous => self
                .playback
                .update(cx, |playback, cx| playback.play_previous(cx)),
            PlayerAction::TogglePlayback => self
                .playback
                .update(cx, |playback, cx| playback.toggle_playback(cx)),
            PlayerAction::PrefetchNextTrack => {
                let state = &self.playback.read(cx).state;
                let (Some(queue), Some(next)) = (&state.queue, state.next_track(false)) else {
                    return;
                };
                let track = queue.tracks[next].clone();
                if state
                    .track()
                    .is_some_and(|current| current.mid == track.mid)
                {
                    return;
                }
                if let Some(url) = &track.cover_url {
                    cx.fetch_asset::<CachedImageFile>(url);
                }
                self.browser.update(cx, |browser, cx| {
                    browser.ensure_track_like_state(track.mid.clone(), cx)
                });
                if let (Some(client), Some(credential)) = (
                    self.protocol_client.clone(),
                    self.account.read(cx).credential.clone(),
                ) {
                    self.lyrics.update(cx, |lyrics, cx| {
                        lyrics.ensure_track_lyrics(
                            client,
                            credential,
                            track,
                            false,
                            self.playback.downgrade(),
                            cx,
                        )
                    });
                }
            }
            PlayerAction::Next => self
                .playback
                .update(cx, |playback, cx| playback.play_next(false, cx)),
            PlayerAction::Repeat => self.playback.update(cx, |playback, cx| {
                playback.state.repeat_mode = playback.state.repeat_mode.next();
                playback.persist_playback_options(cx);
                #[cfg(target_os = "linux")]
                playback.sync_mpris(false, cx);
                cx.notify();
            }),
            PlayerAction::QueueTrack(mid) => self.playback.update(cx, |playback, cx| {
                if let Some(index) = playback
                    .state
                    .queue
                    .as_ref()
                    .and_then(|queue| queue.tracks.iter().position(|track| track.mid == *mid))
                {
                    if playback.state.current_track != Some(index) {
                        playback.start_playback(index, Duration::ZERO, None, true, cx);
                    } else if playback.state.load.track.is_none() {
                        playback.toggle_playback(cx);
                    }
                }
            }),
            PlayerAction::ToggleMute => {
                let settings = &self.preferences.read(cx).settings;
                let volume = if settings.volume > 0. {
                    0.
                } else {
                    settings.last_nonzero_volume
                };
                self.player_controls
                    .update(cx, |view, cx| view.set_volume(volume, window, cx));
                self.playback
                    .update(cx, |playback, cx| playback.set_volume(volume, cx));
                self.preferences.read(cx).save();
                cx.notify();
            }
            PlayerAction::Quality(quality) => self.playback.update(cx, |playback, cx| {
                playback.set_playback_quality(*quality, cx)
            }),
            PlayerAction::PrefetchQuality => self
                .playback
                .update(cx, |playback, cx| playback.load_quality_options(cx)),
            PlayerAction::ToggleQuality => {
                self.quality_menu_open = !self.quality_menu_open;
                if self.quality_menu_open {
                    self.playback
                        .update(cx, |playback, cx| playback.load_quality_options(cx));
                }
                self.account_menu_open = false;
                cx.notify();
            }
            PlayerAction::Volume { value, persist } => {
                self.playback
                    .update(cx, |playback, cx| playback.set_volume(*value, cx));
                cx.notify();
                if *persist {
                    self.preferences.read(cx).save();
                }
            }
        }
    }

    pub(super) fn render_player_bar(
        &mut self,
        waiting: bool,
        cover: Option<Arc<RenderImage>>,
        foreground: Hsla,
        background: Background,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = &self.playback.read(cx).state;
        let preferences = self.preferences.read(cx);
        let track = self.displayed_track.clone();
        let advancing = state.is_advancing();
        let progress_input = ProgressInput {
            duration: track
                .as_ref()
                .map(|track| Duration::from_secs(track.duration_seconds)),
            interactive: !waiting && track.is_some() && state.started && state.load.track.is_none(),
            advancing: !waiting && advancing,
            frame_rate: preferences.settings.progress_frame_rate,
            font: preferences.fonts.monospace.clone(),
            foreground,
            player_toggle_visible: self.show_lyric_player_toggle(cx),
        };
        let position = if waiting {
            self.progress.read(cx).position()
        } else {
            state.position
        };
        let input = PlayerInput {
            cover,
            liked: track
                .as_ref()
                .and_then(|track| self.browser.read(cx).liked_tracks.get(&track.mid))
                .copied(),
            active_quality: state.active_quality,
            available_qualities: SmallVec::from_slice(&state.available_qualities),
            loading_qualities: state.load.loading_qualities,
            loading: waiting || state.load.track.is_some(),
            show_pause: state
                .load
                .track
                .map_or(advancing, |loading| loading.autoplay),
            queue_empty: state
                .queue
                .as_ref()
                .is_none_or(|queue| queue.tracks.is_empty()),
            browsed_tracks_empty: self
                .browser
                .read(cx)
                .track_table
                .read(cx)
                .delegate()
                .tracks()
                .is_empty(),
            shuffle: state.shuffle,
            repeat_mode: state.repeat_mode,
            volume: preferences.settings.volume,
            color_theme: preferences.color_theme,
            expanded: self.cover_backdrop_expanded,
            lyric_bar_toggle: self
                .show_lyric_player_toggle(cx)
                .then_some(preferences.settings.lyric_player_bar),
            quality_menu_open: self.quality_menu_open,
        };
        self.progress.update(cx, |progress, cx| {
            progress.set_input(progress_input, position, window, cx)
        });
        self.player_controls
            .update(cx, |view, cx| view.set_input(track, input, cx));
        let queue_version = self.playback.read(cx).state.queue_version;
        if self.player_controls.read(cx).queue_version != queue_version {
            let tracks = self.playback.read(cx).state.queue.as_ref().map_or_else(
                || Arc::from([]),
                |queue| match &queue.shuffle_order {
                    Some(order) => order
                        .iter()
                        .map(|&index| queue.tracks[index].clone())
                        .collect(),
                    None => Arc::from(queue.tracks.as_slice()),
                },
            );
            self.player_controls
                .update(cx, |view, cx| view.set_queue(queue_version, tracks, cx));
        }
        player_bar(&self.progress, &self.player_controls, background)
    }
}

// 组合边界保持集中，便于用实际 GPUI 布局验证独立刷新不会穿透到控制区。
fn player_bar(
    progress: &Entity<PlaybackProgressView>,
    controls: &Entity<PlayerControlsView>,
    background: Background,
) -> AnyElement {
    div()
        .relative()
        .h(px(PLAYER_BAR_HEIGHT))
        .w_full()
        .flex_shrink_0()
        .bg(background)
        .child(progress.clone())
        // 进度条与控制区为同级边界；若缓存共同父视图，进度变脏会连带刷新整个子树。
        .child(
            controls
                .clone()
                .cached(StyleRefinement::default().size_full()),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::{
        AppContext as _, Context, Entity, IntoElement, Render, TestAppContext, Window, font,
    };
    use gpui_component::ActiveTheme as _;
    use lyrune_api::Quality;

    use super::{PlayerControlsView, PlayerInput, player_bar};
    use crate::app::progress_view::PlaybackProgressView;
    use crate::design::ColorTheme;

    struct TestPlayerBar {
        progress: Entity<PlaybackProgressView>,
        controls: Entity<PlayerControlsView>,
        next_input: Option<PlayerInput>,
    }

    impl Render for TestPlayerBar {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            if let Some(input) = self.next_input.take() {
                self.controls
                    .update(cx, |view, cx| view.set_input(None, input, cx));
            }
            player_bar(&self.progress, &self.controls, cx.theme().group_box.into())
        }
    }

    #[gpui::test]
    fn lyric_toggle_aligns_with_play_button(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(|cx| gpui_base::set_smooth_scrolling(true, cx));
        let progress = cx.new(|cx| PlaybackProgressView::new(None, font(".SystemUIFont"), cx));
        let controls = cx
            .new(|cx| PlayerControlsView::new(0.5, ColorTheme::default(), Quality::default(), cx));
        controls.update(cx, |view, _| {
            view.input.lyric_bar_toggle = Some(super::LyricPlayerBar::Pinned)
        });
        let (_, cx) = cx.add_window_view(|_, _| TestPlayerBar {
            progress,
            controls,
            next_input: None,
        });
        for width in [800., 960., 1280., 1828.] {
            cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(720.)));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let play = cx.debug_bounds("play-pause").unwrap();
            let toggle = cx.debug_bounds("toggle-lyric-player").unwrap();
            assert!(
                toggle.bottom() <= play.center().y - gpui::px(68.),
                "{toggle:?} {play:?}"
            );
            assert!(
                (play.center().x - toggle.center().x).abs() <= gpui::px(1.),
                "{width}: {play:?} {toggle:?}"
            );
        }
    }

    #[gpui::test]
    fn test_queue_selection(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(|cx| gpui_base::set_smooth_scrolling(true, cx));
        let progress = cx.new(|cx| PlaybackProgressView::new(None, font(".SystemUIFont"), cx));
        let controls = cx
            .new(|cx| PlayerControlsView::new(0.5, ColorTheme::default(), Quality::default(), cx));
        let selected = std::rc::Rc::new(std::cell::RefCell::new(None));
        let received = selected.clone();
        let _subscription = cx.update(|cx| {
            cx.subscribe(&controls, move |_, action, _| {
                if let super::PlayerAction::QueueTrack(mid) = action {
                    *received.borrow_mut() = Some(mid.clone());
                }
            })
        });
        let (_, cx) = cx.add_window_view(|_, _| TestPlayerBar {
            progress,
            controls: controls.clone(),
            next_input: None,
        });
        let tracks = (0..200)
            .map(|index| {
                std::sync::Arc::new(
                    serde_json::from_value(serde_json::json!({
                        "mid": format!("queue-song-{index}"), "title": "歌曲", "artists": "艺人",
                        "album": "专辑", "album_mid": "", "duration_seconds": 180
                    }))
                    .unwrap(),
                )
            })
            .collect::<std::sync::Arc<[_]>>();
        controls.update(cx, |view, cx| view.set_queue(1, tracks.clone(), cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let button = cx.debug_bounds("queue").unwrap();
        cx.simulate_click(button.center(), Default::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let row = cx.debug_bounds("queue-track-0").unwrap();
        cx.simulate_click(row.center(), Default::default());
        assert_eq!(selected.borrow().as_deref(), Some("queue-song-0"));
        assert!(cx.debug_bounds("queue-track-199").is_none());

        let viewport = cx.debug_bounds("queue-scrollbar-viewport").unwrap();
        assert_eq!(
            row.right(),
            viewport.right() - gpui_component::scroll::Scrollbar::width()
        );
        let scroll = controls.read_with(cx, |view, _| {
            view.queue_scroll.0.borrow().base_handle.clone()
        });
        let start = scroll.offset().y;
        let line = cx.update(|window, _| window.line_height());
        cx.simulate_event(gpui::ScrollEvent {
            position: viewport.center(),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., -4.)),
            ..Default::default()
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        let partial = scroll.offset().y;
        assert!(start - line * 4. < partial && partial < start);
        cx.simulate_event(gpui::ScrollEvent {
            position: viewport.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-200.))),
            ..Default::default()
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(scroll.offset().y, partial - gpui::px(200.));
        assert_eq!(
            cx.debug_bounds("queue-scrollbar-viewport").unwrap(),
            viewport
        );

        // 重新打开时把当前歌曲滚动到可见区域。
        controls.update(cx, |view, cx| {
            view.track = Some(tracks[150].clone());
            cx.notify();
        });
        cx.simulate_click(gpui::point(gpui::px(1.), gpui::px(1.)), Default::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("queue-scrollbar-viewport").is_none());
        cx.simulate_click(button.center(), Default::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("queue-track-150").is_some());

        controls.update(cx, |view, cx| {
            view.set_queue(2, std::sync::Arc::new([]), cx)
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("queue-track-0").is_none());
    }

    #[gpui::test]
    fn test_hides_unknown_like_state(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let progress = cx.new(|cx| PlaybackProgressView::new(None, font(".SystemUIFont"), cx));
        let controls = cx
            .new(|cx| PlayerControlsView::new(0.5, ColorTheme::default(), Quality::default(), cx));
        let (_, cx) = cx.add_window_view(|_, _| TestPlayerBar {
            progress,
            controls: controls.clone(),
            next_input: None,
        });
        controls.update(cx, |view, cx| {
            let track = serde_json::from_value(serde_json::json!({
                "mid": "song", "title": "歌曲", "artists": "艺人",
                "album": "专辑", "album_mid": "", "duration_seconds": 180
            }))
            .unwrap();
            view.track = Some(std::sync::Arc::new(track));
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("like-current-track").is_none());

        controls.update(cx, |view, cx| {
            view.input.liked = Some(true);
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("like-current-track").is_some());
    }

    #[gpui::test]
    fn test_player_prefetch(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let progress = cx.new(|cx| PlaybackProgressView::new(None, font(".SystemUIFont"), cx));
        let track = |mid: &str| {
            std::sync::Arc::new(
                serde_json::from_value(serde_json::json!({
                    "mid": mid, "title": "歌曲", "artists": "艺人", "album": "专辑",
                    "album_mid": "", "duration_seconds": 180
                }))
                .unwrap(),
            )
        };
        let controls = cx.new(|cx| {
            let mut view = PlayerControlsView::new(0.5, ColorTheme::default(), Quality::High, cx);
            view.track = Some(track("a"));
            view.input.available_qualities.push(Quality::High);
            view
        });
        let hovers = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let received = hovers.clone();
        let _subscription = cx.update(|cx| {
            cx.subscribe(&controls, move |view, action, cx| match action {
                super::PlayerAction::PrefetchNextTrack => received.borrow_mut().push("next"),
                super::PlayerAction::PrefetchQuality => {
                    received.borrow_mut().push("quality");
                    view.update(cx, |view, _| view.input.loading_qualities = true);
                }
                super::PlayerAction::ToggleQuality => view.update(cx, |view, cx| {
                    view.input.quality_menu_open = true;
                    cx.notify();
                }),
                _ => {}
            })
        });
        let (_, cx) = cx.add_window_view(|_, _| TestPlayerBar {
            progress,
            controls: controls.clone(),
            next_input: None,
        });
        cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let next = cx.debug_bounds("next").unwrap();
        cx.simulate_mouse_move(next.center(), None, Default::default());
        assert_eq!(*hovers.borrow(), ["next"]);
        let set_track = |cx: &mut gpui::VisualTestContext, mid| {
            controls.update(cx, |view, cx| {
                view.set_input(Some(track(mid)), view.input.clone(), cx)
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        for mid in ["b", "c"] {
            cx.simulate_click(next.center(), Default::default());
            set_track(cx, mid);
        }
        set_track(cx, "c");
        assert_eq!(*hovers.borrow(), ["next", "next", "next"]);
        let button = cx.debug_bounds("quality-selector").unwrap();
        cx.simulate_mouse_move(button.center(), None, Default::default());
        set_track(cx, "d");
        assert_eq!(*hovers.borrow(), ["next", "next", "next", "quality"]);
        assert!(cx.debug_bounds("quality-menu").is_none());
        cx.simulate_click(button.center(), Default::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("quality-menu").is_none());
        controls.update(cx, |view, cx| {
            view.input.loading_qualities = false;
            view.input.available_qualities.push(Quality::Lossless);
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("quality-menu").is_some());
    }

    #[gpui::test]
    fn test_progress_keeps_controls_cached(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let progress = cx.new(|cx| PlaybackProgressView::new(None, font(".SystemUIFont"), cx));
        let controls = cx
            .new(|cx| PlayerControlsView::new(0.5, ColorTheme::default(), Quality::default(), cx));
        let (bar, cx) = cx.add_window_view(|_, _| TestPlayerBar {
            progress: progress.clone(),
            controls: controls.clone(),
            next_input: None,
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let before = controls.read_with(cx, |view, _| view.render_count);
        assert!(before > 0);
        for _ in 0..3 {
            progress.update(cx, |_, cx| cx.notify());
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        assert_eq!(controls.read_with(cx, |view, _| view.render_count), before);

        let notified = std::rc::Rc::new(std::cell::Cell::new(false));
        let received = notified.clone();
        let _subscription =
            cx.update(|_, cx| cx.observe(&controls, move |_, _| received.set(true)));
        for show_pause in [true, false] {
            let before = controls.read_with(cx, |view, _| view.render_count);
            let input = controls.read_with(cx, |view, _| PlayerInput {
                show_pause,
                ..view.input.clone()
            });
            bar.update(cx, |bar, cx| {
                bar.next_input = Some(input);
                cx.notify();
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert!(
                notified.replace(false),
                "the updated controls must request a redraw"
            );
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert!(controls.read_with(cx, |view, _| view.render_count) > before);
        }
    }
}
