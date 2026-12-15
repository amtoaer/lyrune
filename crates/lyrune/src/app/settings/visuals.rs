use gpui::{prelude::*, *};
use gpui_component::h_flex;
use lyrune_api::Quality;

use crate::design::ColorTheme;
use crate::icons::{MediaIcon, tinted_media_icon};
use crate::settings::{
    AppSettings, ColorThemeMode, FrameRate, LyricTransitionCurve, LyricTransitionStyle,
};

fn color(hex: &str) -> Hsla {
    Rgba::try_from(hex)
        .expect("built-in palette colors are hexadecimal")
        .into()
}

pub(super) fn swatches(theme: ColorTheme) -> Div {
    let palette = theme.palette();
    h_flex()
        .gap(px(2.))
        .children(
            [palette.sidebar, palette.primary, palette.foreground].map(|hex| {
                div()
                    .size(px(11.))
                    .rounded_full()
                    .bg(color(hex))
                    .border_1()
                    .border_color(color(palette.border))
            }),
        )
}

pub(super) fn thumbnail(mode: ColorThemeMode, settings: &AppSettings) -> impl IntoElement {
    let light = settings.light_color_theme;
    let dark = settings.dark_color_theme;
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let draw = |theme: ColorTheme, window: &mut Window| {
                let palette = theme.palette();
                let rect = |x: f32, y: f32, w: f32, h: f32| {
                    Bounds::new(
                        point(
                            bounds.left() + bounds.size.width * x,
                            bounds.top() + bounds.size.height * y,
                        ),
                        size(bounds.size.width * w, bounds.size.height * h),
                    )
                };
                let primary = color(palette.primary);
                let foreground = color(palette.foreground);
                window.paint_quad(fill(bounds, color(palette.background)));
                window.paint_quad(fill(rect(0., 0., 0.27, 1.), color(palette.sidebar)));
                for (index, tint) in [primary, foreground.opacity(0.24), foreground.opacity(0.24)]
                    .into_iter()
                    .enumerate()
                {
                    window.paint_quad(
                        fill(rect(0.06, 0.2 + index as f32 * 0.18, 0.15, 0.07), tint)
                            .corner_radii(px(2.)),
                    );
                }
                window.paint_quad(
                    fill(rect(0.34, 0.18, 0.26, 0.09), foreground.opacity(0.7))
                        .corner_radii(px(2.)),
                );
                for (index, alpha) in [1., 0.52, 0.27].into_iter().enumerate() {
                    window.paint_quad(
                        fill(
                            rect(0.34 + index as f32 * 0.2, 0.39, 0.17, 0.41),
                            primary.opacity(alpha),
                        )
                        .corner_radii(px(4.)),
                    );
                }
            };
            match mode {
                ColorThemeMode::Light => draw(light, window),
                ColorThemeMode::Dark => draw(dark, window),
                ColorThemeMode::Auto => {
                    draw(light, window);
                    let mut right = bounds;
                    right.origin.x += right.size.width * 0.5;
                    right.size.width = right.size.width * 0.5;
                    window.with_content_mask(Some(ContentMask { bounds: right }), |window| {
                        draw(dark, window)
                    });
                }
            }
        },
    )
    .w_full()
    .h(px(58.))
}

pub(super) fn waveform(quality: Quality, tint: Hsla) -> Div {
    let heights: &[f32] = match quality {
        Quality::Standard => &[5., 10., 16., 9., 5.],
        Quality::High => &[6., 10., 17., 12., 20., 10., 5.],
        Quality::Lossless => &[6., 14., 10., 20., 12., 17., 10., 13., 5.],
        Quality::HiRes => &[6., 12., 19., 10., 16., 24., 14., 18., 9., 13., 5.],
        Quality::AtmosStereo => &[5., 11., 18., 12., 22., 14., 9., 13., 21., 11., 18., 10., 5.],
        Quality::AtmosSurround => &[
            5., 10., 17., 9., 20., 13., 24., 15., 24., 13., 20., 9., 17., 10., 5.,
        ],
        Quality::Master => &[
            5., 11., 19., 12., 22., 10., 19., 26., 13., 23., 17., 10., 20., 12., 16., 9., 5.,
        ],
    };
    h_flex().h(px(28.)).gap(px(2.)).children(
        heights
            .iter()
            .map(|&height| div().w(px(2.)).h(px(height)).rounded_full().bg(tint)),
    )
}

pub(super) fn cadence(rate: FrameRate, tint: Hsla) -> AnyElement {
    let ticks = match rate {
        FrameRate::Fps30 => 2,
        FrameRate::Fps60 => 4,
        FrameRate::Fps90 => 6,
        FrameRate::Fps120 => 8,
        FrameRate::Display => return tinted_media_icon(MediaIcon::Monitor, tint, px(15.)),
    };
    h_flex()
        .h(px(15.))
        .gap(px(2.))
        .children((0..ticks).map(|_| div().w(px(2.)).h(px(10.)).rounded_full().bg(tint)))
        .into_any_element()
}

pub(super) fn curve(curve: LyricTransitionCurve, tint: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let mut path = PathBuilder::stroke(px(1.8));
            path.move_to(point(bounds.left(), bounds.bottom()));
            for i in 1..=24 {
                let t = i as f32 / 24.;
                path.line_to(point(
                    bounds.left() + bounds.size.width * t,
                    bounds.bottom() - bounds.size.height * curve.sample(t),
                ));
            }
            window.paint_path(path.build().expect("curve is a nonempty polyline"), tint);
        },
    )
    .w(px(27.))
    .h(px(16.))
}

pub(super) fn motion(style: LyricTransitionStyle, tint: Hsla) -> impl IntoElement {
    let body = match style {
        LyricTransitionStyle::Reveal => {
            r#"<path d="M2 16h44M24 20h16m-16 5h10"/><rect x="7" y="11" width="12" height="14" rx="2" stroke-dasharray="2 2"/><path d="M2 16h44v20H2z" fill="black" opacity=".12"/>"#
        }
        LyricTransitionStyle::Slide => {
            r#"<path d="M2 11h44M24 22h16m-16 5h10"/><rect x="7" y="17" width="12" height="12" rx="2"/><path d="M2 11h44v25H2z" fill="black" opacity=".12"/>"#
        }
    };
    let icon = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="38" viewBox="0 0 48 38" fill="none" stroke="black" stroke-width="1.5" stroke-linejoin="round"><rect x="1" y="1" width="46" height="36" rx="5" opacity=".45"/><path d="M24 4v6m-3-3 3-3 3 3"/>{body}</svg>"#
    );
    svg()
        .data(icon.as_bytes())
        .w(px(48.))
        .h(px(38.))
        .text_color(tint)
}
