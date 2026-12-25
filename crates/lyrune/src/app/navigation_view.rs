//! 导航栏和侧栏拥有交互控件；与页面内容并列，输入框更新不会使整页缓存失效。

use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, StyledExt as _,
    avatar::Avatar,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Escape, Input, InputEvent, InputState},
    list::{List, ListEvent, ListState},
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};

use super::{account::Account, preferences::Preferences};
use crate::{
    design::{ButtonLabel as _, text_sizes},
    http::cached_image_source,
    icons::{MediaIcon, lyrune_icon, media_icon_hsla},
    library::{LibraryFilter, PinAction, PlaylistListDelegate, SIDEBAR_LIST_MARGIN, sidebar_inset},
    settings::{HomeEntry, LibrarySort},
};

#[derive(PartialEq)]
pub(super) struct NavigationInput {
    pub(super) home_selected: bool,
    pub(super) show_home_button: bool,
    pub(super) can_navigate_back: bool,
    pub(super) can_navigate_forward: bool,
    pub(super) account_menu_open: bool,
}

pub(super) enum NavigationAction {
    Back,
    Forward,
    Home,
    Settings,
    SubmitSearch,
    ToggleAccount,
    Logout,
}

pub(super) struct NavigationView {
    account: Entity<Account>,
    search_input: Entity<InputState>,
    pub(super) input: NavigationInput,
    _subscriptions: Vec<Subscription>,
    #[cfg(test)]
    pub(super) render_count: usize,
}
impl EventEmitter<NavigationAction> for NavigationView {}
impl NavigationView {
    pub(super) fn layout(narrow: bool) -> StyleRefinement {
        let top_padding = if narrow { px(0.) } else { px(5.) };
        StyleRefinement::default()
            .w_full()
            .h(px(72.) - top_padding)
            .pt(top_padding)
            .flex_shrink_0()
    }

    pub(super) fn new(
        account: Entity<Account>,
        search_input: Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&account, |_, _, cx| cx.notify()),
            cx.subscribe(&search_input, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    cx.emit(NavigationAction::SubmitSearch);
                }
            }),
        ];
        Self {
            account,
            search_input,
            input: NavigationInput {
                home_selected: true,
                show_home_button: true,
                can_navigate_back: false,
                can_navigate_forward: false,
                account_menu_open: false,
            },
            _subscriptions: subscriptions,
            #[cfg(test)]
            render_count: 0,
        }
    }
    pub(super) fn render_account(
        &mut self,
        scale_factor: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sizes = text_sizes(cx);
        let theme = cx.theme().clone();
        let name = self
            .account
            .read(cx)
            .profile
            .as_ref()
            .map(|profile| profile.nickname.clone())
            .unwrap_or_else(|| "QQ 音乐用户".to_owned());
        let mut avatar = Avatar::new().name(name.clone()).with_size(px(38.));
        if let Some(url) = self
            .account
            .read(cx)
            .profile
            .as_ref()
            .and_then(|profile| profile.avatar_url.clone())
        {
            avatar = avatar.src(cached_image_source(url, px(38.), scale_factor));
        }

        div()
            .relative()
            .child(
                Button::new("account-avatar")
                    .ghost()
                    .rounded(px(999.))
                    .size(px(44.))
                    .p_0()
                    .tooltip(name.clone())
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(NavigationAction::ToggleAccount);
                    }))
                    .child(avatar),
            )
            .when(self.input.account_menu_open, |this| {
                this.child(
                    deferred(
                        v_flex()
                            .absolute()
                            .top(px(46.))
                            .right_0()
                            .w(px(220.))
                            .gap_2()
                            .p_3()
                            .rounded(theme.radius_lg)
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.popover)
                            .shadow_lg()
                            .occlude()
                            .child(div().truncate().font_medium().child(name))
                            .child(
                                Button::new("open-settings")
                                    .ghost()
                                    .w_full()
                                    .h(px(44.))
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .gap_2()
                                            .text_size(sizes.label)
                                            .child(media_icon_hsla(
                                                MediaIcon::Settings,
                                                theme.secondary_foreground,
                                                px(18.),
                                            ))
                                            .child("设置"),
                                    )
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(NavigationAction::Settings)
                                    })),
                            )
                            .child(
                                div()
                                    .mt_1()
                                    .border_t_1()
                                    .border_color(theme.border)
                                    .pt_2()
                                    .child(
                                        Button::new("logout")
                                            .sized_label("退出登录", sizes.label)
                                            .outline()
                                            .w_full()
                                            .h(px(44.))
                                            .on_click(cx.listener(|_, _, _, cx| {
                                                cx.emit(NavigationAction::Logout)
                                            })),
                                    ),
                            ),
                    )
                    .with_priority(10),
                )
            })
            .into_any_element()
    }
}

impl Render for NavigationView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.render_count += 1;
        }
        let theme = cx.theme().clone();
        let compact = window.viewport_size().width < px(1120.);
        let narrow = window.viewport_size().width < px(900.);
        let client_decorations = matches!(window.window_decorations(), Decorations::Client { .. });
        let scale_factor = window.scale_factor();
        let search_width = if narrow {
            px(268.)
        } else if compact {
            px(376.)
        } else {
            px(480.)
        };
        let home_selected = self.input.home_selected;
        let show_home_button = self.input.show_home_button;
        let can_navigate_back = self.input.can_navigate_back;
        let can_navigate_forward = self.input.can_navigate_forward;
        let history_navigation = h_flex()
            .gap_1()
            .child(
                Button::new("navigate-back")
                    .ghost()
                    .rounded(px(999.))
                    .size(px(44.))
                    .p_0()
                    .tooltip("返回")
                    .disabled(!can_navigate_back)
                    .child(media_icon_hsla(
                        MediaIcon::Back,
                        if can_navigate_back {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        },
                        px(22.),
                    ))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(NavigationAction::Back))),
            )
            .child(
                Button::new("navigate-forward")
                    .ghost()
                    .rounded(px(999.))
                    .size(px(44.))
                    .p_0()
                    .tooltip("前进")
                    .disabled(!can_navigate_forward)
                    .child(media_icon_hsla(
                        MediaIcon::Forward,
                        if can_navigate_forward {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        },
                        px(22.),
                    ))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(NavigationAction::Forward))),
            );
        let navigation = h_flex()
            .gap_3()
            .when(client_decorations, |this| {
                this.flex_1().min_w_0().justify_center()
            })
            .when(show_home_button, |this| {
                this.child(
                    Button::new("home")
                        .ghost()
                        .rounded(px(999.))
                        .size(px(44.))
                        .p_0()
                        .tooltip("主页")
                        .child(media_icon_hsla(
                            MediaIcon::Home,
                            if home_selected {
                                theme.primary
                            } else {
                                theme.secondary_foreground
                            },
                            px(24.),
                        ))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(NavigationAction::Home))),
                )
            })
            .child(
                div()
                    .id("search-input")
                    .when(client_decorations, |this| {
                        this.flex_1().min_w_0().max_w(search_width)
                    })
                    .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                        if this
                            .search_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window)
                        {
                            window.blur(cx);
                        }
                    }))
                    .child(
                        Input::new(&self.search_input)
                            .large()
                            .w(search_width)
                            .when(client_decorations, |this| this.w_full())
                            .border_2()
                            .rounded(px(999.))
                            .text_size(text_sizes(cx).body)
                            .aria_label("搜索")
                            .prefix(media_icon_hsla(
                                MediaIcon::Search,
                                theme.muted_foreground,
                                px(22.),
                            )),
                    ),
            );
        let account = self.render_account(scale_factor, cx);
        div()
            .relative()
            .refine_style(&Self::layout(narrow))
            .map(|header| {
                if client_decorations {
                    header.child(
                        h_flex()
                            .size_full()
                            .px_4()
                            .gap_2()
                            .child(history_navigation.flex_shrink_0())
                            .child(navigation)
                            .child(div().size(px(44.)).flex_shrink_0().child(account))
                            .child(div().w(px(108.)).flex_shrink_0()),
                    )
                } else {
                    header
                        .child(
                            h_flex()
                                .size_full()
                                .items_center()
                                .justify_center()
                                .child(navigation),
                        )
                        .child(
                            div()
                                .absolute()
                                .top(px(14.))
                                .left(px(24.))
                                .child(history_navigation),
                        )
                        .child(
                            div()
                                .absolute()
                                .top(px(17.))
                                .right(px(24.))
                                .size(px(44.))
                                .child(account),
                        )
                }
            })
    }
}

pub(super) enum LibraryAction {
    Select(usize),
    Filter(LibraryFilter),
    Sort(LibrarySort),
    Pin(PinAction),
    Query(String),
}

pub(super) struct GoHome;
pub(super) struct SidebarView {
    preferences: Entity<Preferences>,
    playlist_list: Entity<ListState<PlaylistListDelegate>>,
    search_input: Entity<InputState>,
    search_open: bool,
    window_drag_pressed: bool,
    _subscriptions: Vec<Subscription>,
}
impl EventEmitter<LibraryAction> for SidebarView {}
impl EventEmitter<GoHome> for SidebarView {}
impl SidebarView {
    pub(super) fn new(
        preferences: Entity<Preferences>,
        playlist_list: Entity<ListState<PlaylistListDelegate>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("搜索")
                .context_menu(false)
        });
        let subscriptions = vec![
            cx.observe(&preferences, |_, _, cx| cx.notify()),
            cx.subscribe(&search_input, |this, input, event: &InputEvent, cx| {
                if this.search_open && matches!(event, InputEvent::Change) {
                    cx.emit(LibraryAction::Query(input.read(cx).value().to_string()));
                }
            }),
            cx.subscribe(&playlist_list, |_, _, event: &PinAction, cx| {
                cx.emit(LibraryAction::Pin(event.clone()));
            }),
            cx.subscribe(&playlist_list, |_, list, event: &ListEvent, cx| {
                if let ListEvent::Confirm(path) = event
                    && let Some(index) = list.read(cx).delegate().playlist_index(*path)
                {
                    cx.emit(LibraryAction::Select(index));
                }
            }),
        ];
        Self {
            preferences,
            playlist_list,
            search_input,
            search_open: false,
            window_drag_pressed: false,
            _subscriptions: subscriptions,
        }
    }
    pub(super) fn attach_window(&self, window: &mut Window, cx: &mut App) {
        self.search_input
            .update(cx, |input, cx| input.attach_window(window, cx));
    }

    pub(super) fn reset_search(&mut self, cx: &mut Context<Self>) {
        self.search_open = false;
        cx.notify();
    }

    fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_search(cx);
        let input = self.search_input.read(cx);
        let has_query = input.text().len() > 0;
        if input.focus_handle(cx).is_focused(window) {
            window.blur(cx);
        }
        if has_query {
            cx.emit(LibraryAction::Query(String::new()));
        }
    }

    fn library_filters(&self, filter: LibraryFilter, window: &Window, cx: &Context<Self>) -> Div {
        use LibraryFilter::*;

        let sizes = text_sizes(cx);
        let theme = cx.theme();
        let narrow = window.viewport_size().width < px(900.);
        let compact = window.viewport_size().width < px(1120.);
        let label_size = if narrow {
            sizes.body * 0.75
        } else {
            sizes.label
        };
        let secondary = theme.primary.blend(theme.sidebar.opacity(0.14));
        let chip = |id: &'static str, label: &'static str, value: LibraryFilter| {
            let subfilter = matches!(value, Created | Favorites);
            let active =
                filter == value || value == Playlists && matches!(filter, Created | Favorites);
            let target = match (active, subfilter) {
                (false, _) => value,
                (true, true) => Playlists,
                (true, false) => All,
            };
            Button::new(id)
                .debug_selector(move || id.into())
                .ghost()
                .small()
                .px_2()
                .when(narrow, |button| button.xsmall())
                .when(filter == Playlists, |button| {
                    button
                        .flex_initial()
                        .px_0()
                        .w(rems(if subfilter { 4.25 } else { 2.5 }))
                })
                .h(px(30.))
                .min_w_0()
                .when(filter == Playlists && subfilter, |button| {
                    button.min_w(label_size * 4.)
                })
                .rounded_full()
                .selected(active)
                .toggled(active)
                .bg(theme.foreground.opacity(0.075))
                .when(active, |button| {
                    button
                        .bg(if subfilter { secondary } else { theme.primary })
                        .text_color(theme.primary_foreground)
                })
                .sized_label(label, label_size)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(LibraryAction::Filter(target))))
        };
        let row = h_flex()
            .gap_1p5()
            .when(compact, |row| row.gap_1())
            .when(filter == Playlists, |row| {
                row.w_full()
                    .self_center()
                    .min_w(px(if narrow { 180. } else { 204. }))
            })
            .when(filter != All, |row| {
                row.child(
                    Button::new("library-clear")
                        .debug_selector(|| "library-clear".into())
                        .ghost()
                        .size(px(30.))
                        .p_0()
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(theme.foreground.opacity(0.075))
                        .tooltip("清除筛选")
                        .child(media_icon_hsla(
                            MediaIcon::WindowClose,
                            theme.secondary_foreground,
                            px(16.),
                        ))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(LibraryAction::Filter(All)))),
                )
            });
        let playlists = || chip("library-playlists", "歌单", Playlists);
        let artists = || chip("library-artists", "艺人", Artists);
        let albums = || chip("library-albums", "专辑", Albums);
        let created = || chip("library-created", "我创建的", Created);
        let favorites = || chip("library-favorites", "我收藏的", Favorites);
        match filter {
            All => row.child(playlists()).child(artists()).child(albums()),
            Artists => row.child(artists()),
            Albums => row.child(albums()),
            Playlists => row.child(playlists()).child(created()).child(favorites()),
            Created | Favorites => row.child(
                h_flex()
                    .rounded_full()
                    .bg(secondary)
                    .child(playlists())
                    .child(if filter == Created {
                        created()
                    } else {
                        favorites()
                    }),
            ),
        }
    }

    fn library_controls(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let sizes = text_sizes(cx);
        let theme = cx.theme();
        let inset = sidebar_inset(window);
        let library = self.playlist_list.read(cx).delegate();
        let sort = library.preferences.sort;
        let view = cx.entity();
        let sort_label = |sort| match sort {
            LibrarySort::Recent => "最近播放",
            LibrarySort::Name => "名称",
        };
        let toolbar = h_flex()
            .h(px(34.))
            .w_full()
            .items_center()
            .justify_between()
            .gap(inset)
            .when_else(
                self.search_open,
                |row| {
                    let dismiss = || {
                        cx.listener(|this, _: &MouseUpEvent, window, cx| {
                            if this.search_input.read(cx).text().len() == 0 {
                                cx.defer_in(window, Self::close_search);
                            }
                        })
                    };
                    row.child(
                        div()
                            .debug_selector(|| "library-search-input".into())
                            .flex_1()
                            .min_w_0()
                            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                                this.playlist_list
                                    .update(cx, |list, cx| list.focus(window, cx));
                                this.close_search(window, cx);
                            }))
                            .on_mouse_up_out(MouseButton::Left, dismiss())
                            .on_mouse_up_out(MouseButton::Right, dismiss())
                            .child(
                                Input::new(&self.search_input)
                                    .small()
                                    .text_size(sizes.label)
                                    .h(px(30.))
                                    .w_full()
                                    .rounded_full()
                                    .aria_label("搜索音乐库")
                                    .cleanable(true),
                            ),
                    )
                },
                |row| {
                    row.child(
                        Button::new("library-search")
                            .debug_selector(|| "library-search".into())
                            .ghost()
                            .size(px(32.))
                            .p_0()
                            .rounded_full()
                            .tooltip("搜索音乐库")
                            .child(media_icon_hsla(
                                MediaIcon::Search,
                                theme.secondary_foreground,
                                px(18.),
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.search_open = true;
                                this.search_input.update(cx, |input, cx| {
                                    input.set_value(String::new(), window, cx);
                                    input.focus(window, cx);
                                });
                                cx.notify();
                            })),
                    )
                },
            )
            .child(
                Button::new("library-sort")
                    .flex_shrink_0()
                    .debug_selector(|| "library-sort".into())
                    .ghost()
                    .small()
                    .h(px(30.))
                    .px_1p5()
                    .rounded_full()
                    .accessibility_label(format!("排序方式：{}", sort_label(sort)))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .text_color(theme.secondary_foreground)
                            .child(sort_label(sort))
                            .child(media_icon_hsla(
                                MediaIcon::Sort,
                                theme.secondary_foreground,
                                px(16.),
                            )),
                    )
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                        [LibrarySort::Recent, LibrarySort::Name].into_iter().fold(
                            menu,
                            |menu, value| {
                                menu.item(
                                    PopupMenuItem::new(sort_label(value))
                                        .checked(sort == value)
                                        .on_click(
                                            window.listener_for(&view, move |_, _, _, cx| {
                                                cx.emit(LibraryAction::Sort(value))
                                            }),
                                        ),
                                )
                            },
                        )
                    }),
            );
        v_flex()
            .w_full()
            .flex_shrink_0()
            .px(inset - px(4.))
            .gap_2()
            .pb_1()
            .child(
                h_flex()
                    .debug_selector(|| "library-title".into())
                    .h_8()
                    .pl_1()
                    .text_size(rems(sizes.title_scale))
                    .font_semibold()
                    .child("我的音乐库"),
            )
            .child(self.library_filters(library.filter, window, cx))
            .child(toolbar)
    }

    fn window_drag_region(&self, region: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        region
            .on_mouse_down_out(cx.listener(|this, _, _, _| this.window_drag_pressed = false))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.window_drag_pressed = true),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.window_drag_pressed = false),
            )
            .on_mouse_move(cx.listener(|this, _, window, _| {
                if this.window_drag_pressed {
                    this.window_drag_pressed = false;
                    window.start_window_move();
                }
            }))
    }
}
impl Render for SidebarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let narrow = window.viewport_size().width < px(900.);
        let client_decorations = matches!(window.window_decorations(), Decorations::Client { .. });
        let logo_is_home = self.preferences.read(cx).settings.home_entry == HomeEntry::Logo;
        let logo = h_flex()
            .refine_style(&NavigationView::layout(narrow))
            .id("window-drag-logo")
            .debug_selector(|| "sidebar-logo".into())
            .mb(if narrow { px(8.) } else { px(12.) })
            .pl(sidebar_inset(window) - px(3.))
            .gap(px(17.))
            .child(lyrune_icon(self.preferences.read(cx).color_theme, px(42.)))
            .child(
                div()
                    .text_size(px(18.) * text_sizes(cx).title_scale)
                    .font_semibold()
                    .child("Lyrune"),
            )
            .when(client_decorations, |logo| self.window_drag_region(logo, cx))
            .when(logo_is_home, |logo| {
                logo.cursor_pointer()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(GoHome)))
            });
        v_flex()
            .w_full()
            .h_full()
            .flex_shrink_0()
            .bg(theme.sidebar)
            .child(logo)
            .child(self.library_controls(window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px(SIDEBAR_LIST_MARGIN)
                    .pb_3()
                    .child(List::new(&self.playlist_list).size_full()),
            )
            .into_any_element()
    }
}
