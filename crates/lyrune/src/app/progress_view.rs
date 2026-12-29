//! 播放进度控件拥有滑块、拖动预览和悬停状态；松手后才向播放端发出 seek。

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{prelude::*, *};
use gpui_base::{
    Slider as BaseSlider, SliderIndicator, SliderTrack,
    motion::{Transition, transition},
};
use gpui_component::{
    ActiveTheme as _, StyledExt as _,
    slider::{SliderEvent, SliderState},
};
use lyrune_audio::AudioPlayer;

use super::animation::frame_is_due;
use super::progress_fraction;
use crate::design::{TEXT_XS, text_scale};
use crate::settings::FrameRate;

const PROGRESS_HEIGHT: Pixels = px(4.);
const PROGRESS_HIT_ABOVE: f32 = 8.;
const PROGRESS_HIT_BELOW: f32 = 16.;
const LABEL_OFFSET_FROM_HIT_AREA: f32 = 27.;
pub(super) const EDGE_TIME_LABEL_OFFSET: f32 = PROGRESS_HIT_ABOVE + LABEL_OFFSET_FROM_HIT_AREA;

#[derive(PartialEq)]
pub(super) struct ProgressInput {
    pub(super) duration: Option<Duration>,
    pub(super) interactive: bool,
    pub(super) advancing: bool,
    pub(super) frame_rate: FrameRate,
    pub(super) font: Font,
    pub(super) foreground: Hsla,
    pub(super) player_toggle_visible: bool,
}

pub(super) struct SeekTo(pub(super) Duration);

pub(super) struct PlaybackProgressView {
    slider: Entity<SliderState>,
    // 与播放端共享设备时钟，显示采样不修改音频或后台保存的节奏。
    audio: Option<Arc<AudioPlayer>>,
    position: Duration,
    next_frame: Option<Instant>,
    frame_pending: bool,
    window_generation: u64,
    input: ProgressInput,
    seek_preview: Option<Duration>,
    hovered: bool,
    hover_fraction: Option<f32>,
    _subscription: Subscription,
}

impl EventEmitter<SeekTo> for PlaybackProgressView {}

impl PlaybackProgressView {
    pub(super) fn new(audio: Option<Arc<AudioPlayer>>, font: Font, cx: &mut Context<Self>) -> Self {
        let slider = cx.new(|_| progress_slider_state(0.));
        let subscription = cx.subscribe(&slider, |this, _, event, cx| {
            match event {
                SliderEvent::Change(value) => {
                    let fraction = value.end().clamp(0., 1.);
                    // 拖动只预览滑块和提示时间；歌词及实际播放位置继续跟随音频时钟。
                    this.seek_preview = this
                        .input
                        .duration
                        .map(|duration| duration.mul_f32(fraction));
                    this.hover_fraction = Some(fraction);
                }
                SliderEvent::Release(value) => {
                    this.seek_preview = None;
                    if let Some(duration) = this.input.duration {
                        cx.emit(SeekTo(duration.mul_f32(value.end().clamp(0., 1.))));
                    }
                }
            }
            cx.notify();
        });
        Self {
            slider,
            audio,
            position: Duration::ZERO,
            next_frame: None,
            frame_pending: false,
            window_generation: 0,
            input: ProgressInput {
                duration: None,
                interactive: false,
                advancing: false,
                frame_rate: FrameRate::Fps60,
                font,
                foreground: cx.theme().secondary_foreground,
                player_toggle_visible: false,
            },
            seek_preview: None,
            hovered: false,
            hover_fraction: None,
            _subscription: subscription,
        }
    }

    pub(super) fn position(&self) -> Duration {
        self.position
    }

    pub(super) fn set_input(
        &mut self,
        input: ProgressInput,
        position: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = self.input != input;
        if self.input.frame_rate != input.frame_rate || self.input.advancing != input.advancing {
            self.next_frame = None;
        }
        self.input = input;
        // 播放中的位置仅由本控件的帧调度采样，其他视图重绘不能绕过帧率限制。
        let position_changed = !self.input.advancing && self.position != position;
        if position_changed {
            self.position = position;
            self.sync_slider(window, cx);
        }
        if changed || position_changed {
            cx.notify();
        }
    }

    pub(super) fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 旧窗口的回调不能清除新窗口的 pending 标记，也不能建立第二条帧链。
        self.window_generation = self.window_generation.wrapping_add(1);
        self.frame_pending = false;
        self.next_frame = None;
        self.sync_slider(window, cx);
        cx.notify();
    }

    fn request_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.frame_pending
            || !self.input.advancing
            || !self.audio.as_deref().is_some_and(AudioPlayer::is_playing)
        {
            return;
        }
        self.frame_pending = true;
        let generation = self.window_generation;
        cx.on_next_frame(window, move |this, window, cx| {
            if this.window_generation != generation {
                return;
            }
            this.frame_pending = false;
            if !this.input.advancing || !this.audio.as_deref().is_some_and(AudioPlayer::is_playing)
            {
                this.next_frame = None;
                return;
            }
            if frame_is_due(
                cx.background_executor().now(),
                this.input.frame_rate,
                &mut this.next_frame,
            ) {
                this.position = this
                    .audio
                    .as_deref()
                    .map(AudioPlayer::position)
                    .unwrap_or(this.position);
                this.sync_slider(window, cx);
                cx.notify();
            }
            this.request_frame(window, cx);
        });
    }

    pub(super) fn start_track(
        &mut self,
        position: Duration,
        duration: Duration,
        cx: &mut Context<Self>,
    ) {
        self.position = position;
        self.input.duration = Some(duration);
        self.input.advancing = false;
        self.next_frame = None;
        self.slider.update(cx, |slider, cx| {
            *slider = progress_slider_state(progress_fraction(position, duration));
            cx.notify();
        });
        cx.notify();
    }

    #[cfg(target_os = "linux")]
    pub(super) fn stop(&mut self, cx: &mut Context<Self>) {
        self.seek_preview = None;
        self.position = Duration::ZERO;
        self.input.advancing = false;
        self.next_frame = None;
        self.slider.update(cx, |slider, cx| {
            *slider = progress_slider_state(0.);
            cx.notify();
        });
        cx.notify();
    }

    fn sync_slider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.seek_preview.is_none() {
            let progress = self
                .input
                .duration
                .map_or(0., |duration| progress_fraction(self.position, duration));
            self.slider.update(cx, |slider, cx| {
                if slider.value().end() != progress {
                    slider.set_value(progress, window, cx);
                }
            });
        }
    }
}

fn progress_slider_state(value: f32) -> SliderState {
    SliderState::new()
        .min(0.)
        .max(1.)
        .step(0.001)
        .default_value(value)
}

const PROGRESS_THUMB_RADIUS: Pixels = px(8.);
const PROGRESS_THUMB_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20"><circle cx="10" cy="10" r="8"/></svg>"#;

pub(super) fn format_playback_time(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 60 * 60 {
        format!(
            "{}:{:02}:{:02}",
            seconds / (60 * 60),
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

impl Render for PlaybackProgressView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.request_frame(window, cx);
        let theme = cx.theme();
        let border = theme.border;
        let popover = theme.popover;
        let primary = theme.primary;
        let duration = self.input.duration.unwrap_or_default();
        let percentage = if self.seek_preview.is_none() && !duration.is_zero() {
            progress_fraction(self.position, duration)
        } else {
            self.slider.read(cx).percentage().end
        };
        let has_track = self.input.duration.is_some();
        let interactive = self.input.interactive;
        let bar_color = theme.slider_bar;
        let thumb_color = theme.slider_thumb;
        // seek 加载期间 interactive 会暂时为 false；提示只取决于有没有曲目，避免闪烁。
        let hover_fraction = has_track.then_some(self.hover_fraction).flatten();
        let hover_visible =
            (self.hovered || self.seek_preview.is_some()) && hover_fraction.is_some();
        let hover_opacity = transition(
            ("player-progress", "hover-opacity"),
            if hover_visible { 1. } else { 0. },
            Transition::new(Duration::from_millis(if hover_visible { 120 } else { 170 })),
            window,
            cx,
        );
        let hover_fraction = hover_fraction.filter(|_| hover_visible || hover_opacity > 0.);
        let edge_time_color = self.input.foreground;

        let track = SliderTrack::new(&self.slider)
            .disabled(!interactive)
            .size_full()
            .pt(px(PROGRESS_HIT_ABOVE))
            .child(
                SliderIndicator::new(&self.slider)
                    .relative()
                    .h(PROGRESS_HEIGHT)
                    .w_full()
                    .bg(border)
                    .active(|this| this.bg(bar_color.opacity(0.35)))
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, cx| {
                                let x = bounds.left() + bounds.size.width * percentage;
                                if x > bounds.left() {
                                    window.paint_quad(fill(
                                        Bounds::from_corners(
                                            bounds.origin,
                                            point(x, bounds.bottom()),
                                        ),
                                        bar_color,
                                    ));
                                }
                                if has_track {
                                    let center = point(x, bounds.center().y);
                                    let scale_factor = window.scale_factor();
                                    let mask_size = (20. * scale_factor).ceil();
                                    let mask_origin = center.scale(scale_factor).map(|value| {
                                        ScaledPixels((value.0 - mask_size / 2.).floor())
                                    });
                                    let mask_bounds = Bounds::new(
                                        mask_origin.map(|value| px(value.0 / scale_factor)),
                                        size(
                                            px(mask_size / scale_factor),
                                            px(mask_size / scale_factor),
                                        ),
                                    );
                                    // 缓存圆形遮罩并用变换保留亚像素移动，避免 Path 的整窗离屏绘制。
                                    for (radius, color) in [
                                        (PROGRESS_THUMB_RADIUS, bar_color.opacity(0.5)),
                                        (PROGRESS_THUMB_RADIUS - px(1.), thumb_color),
                                    ] {
                                        let scale =
                                            f32::from(radius) * scale_factor / (mask_size * 0.4);
                                        let offset = center.scale(scale_factor)
                                            - (mask_origin
                                                + point(
                                                    ScaledPixels(mask_size / 2.),
                                                    ScaledPixels(mask_size / 2.),
                                                ))
                                                * scale;
                                        let clip_radius = radius + px(1.);
                                        window.with_content_mask(
                                            Some(ContentMask {
                                                bounds: Bounds::from_corners(
                                                    center - point(clip_radius, clip_radius),
                                                    center + point(clip_radius, clip_radius),
                                                ),
                                            }),
                                            |window| {
                                                let _ = window.paint_svg(
                                                    mask_bounds,
                                                    "player-progress-thumb.svg".into(),
                                                    Some(PROGRESS_THUMB_SVG),
                                                    TransformationMatrix::unit()
                                                        .translate(offset)
                                                        .scale(size(scale, scale)),
                                                    color,
                                                    cx,
                                                );
                                            },
                                        );
                                    }
                                }
                            },
                        )
                        .absolute()
                        .size_full(),
                    ),
            );
        let control = BaseSlider::new(&self.slider)
            .disabled(!interactive)
            .size_full()
            .child(track);

        div()
            .id("player-progress")
            .absolute()
            .top(px(-PROGRESS_HIT_ABOVE))
            .left_0()
            .right_0()
            .h(PROGRESS_HEIGHT + px(PROGRESS_HIT_ABOVE + PROGRESS_HIT_BELOW))
            .when(interactive, |layer| {
                layer.cursor_pointer().block_mouse_except_scroll()
            })
            // 悬停状态始终跟踪光标，否则 seek 加载期间光标离开会留下过期的 hovered。
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let bounds = this.slider.read(cx).bounds();
                if bounds.size.width <= px(0.) {
                    return;
                }
                let inner = (event.position.x - bounds.left()).clamp(px(0.), bounds.size.width);
                this.hover_fraction = Some(inner / bounds.size.width);
                this.hovered = true;
                cx.notify();
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !hovered && this.hovered {
                    this.hovered = false;
                    cx.notify();
                }
            }))
            .child(control)
            .when_some(hover_fraction, |layer, fraction| {
                let scale = text_scale(cx);
                let monospace_font = self.input.font.clone();
                let current_time = format_playback_time(self.position.min(duration));
                let total_time = format_playback_time(duration);
                let tooltip = div()
                    .absolute()
                    .top(px(if self.input.player_toggle_visible {
                        -64.
                    } else {
                        -36.
                    }))
                    .w(px(64.))
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(border)
                    .bg(popover)
                    .shadow_md()
                    .when(hover_visible, |tooltip| tooltip.occlude())
                    .font(monospace_font.clone())
                    .text_size(TEXT_XS * scale.small)
                    .font_medium()
                    .text_color(primary)
                    .child(format_playback_time(duration.mul_f32(fraction)));
                let tooltip = if fraction <= 0.03 {
                    tooltip.left_0()
                } else if fraction >= 0.97 {
                    tooltip.right_0()
                } else {
                    tooltip.left(relative(fraction)).ml(-px(32.))
                };
                layer.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(20.))
                        .opacity(hover_opacity)
                        .child(
                            div()
                                .absolute()
                                .top(px(-LABEL_OFFSET_FROM_HIT_AREA))
                                .left_0()
                                .w(px(64.))
                                .text_center()
                                .font(monospace_font.clone())
                                .text_size(TEXT_XS * scale.small)
                                .text_color(edge_time_color)
                                .child(current_time),
                        )
                        .child(
                            div()
                                .absolute()
                                .top(px(-LABEL_OFFSET_FROM_HIT_AREA))
                                .right_0()
                                .w(px(64.))
                                .text_center()
                                .font(monospace_font.clone())
                                .text_size(TEXT_XS * scale.small)
                                .text_color(edge_time_color)
                                .child(total_time),
                        )
                        .child(tooltip),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Duration;

    use gpui::{
        AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, MouseButton,
        ParentElement as _, Render, Styled as _, TestAppContext, Window, div, font, point, px,
    };
    use gpui_component::{ActiveTheme as _, v_flex};

    use super::{PlaybackProgressView, ProgressInput, SeekTo};
    use crate::settings::FrameRate;

    struct TestProgress {
        progress: Entity<PlaybackProgressView>,
        content_clicks: usize,
        scrolled: bool,
    }

    impl Render for TestProgress {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            v_flex()
                .size_full()
                .child(
                    div()
                        .h(px(100.))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, _| this.content_clicks += 1),
                        )
                        .on_scroll(cx.listener(|this, _, _, _| this.scrolled = true)),
                )
                .child(div().relative().h(px(112.)).child(self.progress.clone()))
        }
    }

    #[gpui::test]
    fn test_seek_on_release(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let progress = cx.new(|cx| PlaybackProgressView::new(None, font(".SystemUIFont"), cx));
        progress.update(cx, |view, cx| {
            view.start_track(Duration::from_secs(10), Duration::from_secs(100), cx);
            view.input.interactive = true;
        });
        let seeks = Rc::new(RefCell::new(Vec::new()));
        let received = seeks.clone();
        let _subscription = cx.update(|cx| {
            cx.subscribe(&progress, move |_, event: &SeekTo, _| {
                received.borrow_mut().push(event.0)
            })
        });
        let (host, cx) = cx.add_window_view(|_, _| TestProgress {
            progress: progress.clone(),
            content_clicks: 0,
            scrolled: false,
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = progress.read_with(cx, |view, cx| view.slider.read(cx).bounds());
        assert_eq!(bounds.top(), px(100.));
        assert_eq!(bounds.size.height, px(4.));
        let above = point(bounds.center().x, bounds.top() - px(7.));
        cx.simulate_mouse_move(above, None, Default::default());
        assert!(progress.read_with(cx, |view, _| view.hovered));
        cx.simulate_event(gpui::ScrollEvent {
            position: above,
            delta: gpui::ScrollDelta::Lines(point(0., -1.)),
            ..Default::default()
        });
        assert!(host.read_with(cx, |host, _| host.scrolled));
        cx.simulate_mouse_down(above, MouseButton::Left, Default::default());
        assert!(seeks.borrow().is_empty());
        progress.read_with(cx, |view, _| {
            assert_eq!(view.seek_preview, Some(Duration::from_secs(50)));
            assert_eq!(view.position, Duration::from_secs(10));
        });

        cx.simulate_mouse_up(above, MouseButton::Left, Default::default());
        assert_eq!(*seeks.borrow(), [Duration::from_secs(50)]);
        progress.read_with(cx, |view, _| assert_eq!(view.seek_preview, None));
        assert_eq!(host.read_with(cx, |host, _| host.content_clicks), 0);
        let below = point(bounds.size.width * 0.25, bounds.bottom() + px(15.));
        cx.simulate_click(below, Default::default());
        for y in [bounds.top() - px(9.), bounds.bottom() + px(17.)] {
            cx.simulate_click(point(bounds.center().x, y), Default::default());
        }
        assert_eq!(host.read_with(cx, |host, _| host.content_clicks), 1);
        progress.update(cx, |view, cx| {
            view.input.interactive = false;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_click(above, Default::default());
        assert_eq!(host.read_with(cx, |host, _| host.content_clicks), 2);
        assert_eq!(
            *seeks.borrow(),
            [Duration::from_secs(50), Duration::from_secs(25)]
        );
    }

    #[gpui::test]
    fn test_hover_survives_seek(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (progress, cx) =
            cx.add_window_view(|_, cx| PlaybackProgressView::new(None, font(".SystemUIFont"), cx));
        progress.update(cx, |view, cx| {
            view.start_track(Duration::from_secs(10), Duration::from_secs(100), cx);
            view.input.interactive = true;
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = progress.read_with(cx, |view, cx| view.slider.read(cx).bounds());
        cx.simulate_mouse_move(bounds.center(), None, Default::default());
        // seek 同样会触发 TrackStarted，光标不动时时间提示不应消失。
        progress.update(cx, |view, cx| {
            view.start_track(Duration::from_secs(50), Duration::from_secs(100), cx);
            // 加载期间不可交互：提示仍应保留，且光标离开仍能正确清除。
            view.input.interactive = false;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        progress.read_with(cx, |view, _| {
            assert!(view.hovered);
            assert!(view.hover_fraction.is_some());
        });
        cx.simulate_mouse_move(
            point(bounds.center().x, bounds.top() - px(80.)),
            None,
            Default::default(),
        );
        progress.read_with(cx, |view, _| assert!(!view.hovered));
    }

    #[gpui::test]
    fn test_drag_time_outside_track(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (progress, cx) =
            cx.add_window_view(|_, cx| PlaybackProgressView::new(None, font(".SystemUIFont"), cx));
        progress.update(cx, |view, cx| {
            view.start_track(Duration::from_secs(10), Duration::from_secs(100), cx);
            view.input.interactive = true;
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = progress.read_with(cx, |view, cx| view.slider.read(cx).bounds());
        assert!(bounds.size.width > px(0.));
        let start = point(
            bounds.left() + bounds.size.width * 0.2,
            bounds.bottom() + px(15.),
        );
        cx.simulate_mouse_move(start, None, Default::default());
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(
            start + point(px(10.), px(0.)),
            MouseButton::Left,
            Default::default(),
        );
        for (fraction, y) in [
            (0.5, bounds.bottom() + px(40.)),
            (0.75, bounds.top() - px(40.)),
        ] {
            cx.simulate_mouse_move(
                point(bounds.left() + bounds.size.width * fraction, y),
                MouseButton::Left,
                Default::default(),
            );
            progress.read_with(cx, |view, _| {
                assert!(!view.hovered);
                assert!((view.seek_preview.unwrap().as_secs_f32() - 100. * fraction).abs() < 0.001);
                assert!((view.hover_fraction.unwrap() - fraction).abs() < 0.001);
                assert_eq!(view.position, Duration::from_secs(10));
            });
        }
        cx.simulate_mouse_up(
            point(bounds.center().x, bounds.top() - px(40.)),
            MouseButton::Left,
            Default::default(),
        );
        progress.read_with(cx, |view, _| assert_eq!(view.seek_preview, None));
    }

    #[gpui::test]
    fn test_external_updates_keep_frame_position(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (progress, cx) =
            cx.add_window_view(|_, cx| PlaybackProgressView::new(None, font(".SystemUIFont"), cx));
        cx.update(|window, cx| {
            progress.update(cx, |view, cx| {
                let duration = Duration::from_secs(100);
                view.start_track(Duration::from_secs(10), duration, cx);
                for advancing in [true, false] {
                    view.set_input(
                        ProgressInput {
                            duration: Some(duration),
                            interactive: true,
                            advancing,
                            frame_rate: FrameRate::Fps60,
                            font: font(".SystemUIFont"),
                            foreground: cx.theme().foreground,
                            player_toggle_visible: false,
                        },
                        Duration::from_secs(20),
                        window,
                        cx,
                    );
                    // 播放时其他视图更新不能推进本帧；暂停时立即应用最终位置。
                    assert_eq!(
                        view.position,
                        Duration::from_secs(if advancing { 10 } else { 20 })
                    );
                }
            });
        });
    }
}
