//! 普通页面、导航历史、共享页面资源及其控件；歌词和播放控件是窗口中的独立兄弟视图。

use std::collections::HashSet;
use std::sync::Arc;

use gpui::{prelude::*, *};
use gpui_component::{
    ResizableState, h_resizable,
    input::InputState,
    list::ListState,
    resizable_panel,
    table::{TableEvent, TableState},
    v_flex,
};
use hashbrown::HashMap;
use lyrune_api::{PlaylistPage, ProtocolClient};
use tokio::sync::mpsc;

use super::{
    account::Account,
    artist::ArtistPageState,
    charts::ChartsPageState,
    home::HomePageState,
    navigation::{self, MainContent, NavigationHistory, PageResourceCache},
    navigation_view::{
        GoHome, LibraryAction, NavigationAction, NavigationInput, NavigationView, SidebarView,
    },
    playback::{Playback, PlaybackEvent},
    playlists::{PlaylistPageKey, PlaylistPageState},
    preferences::Preferences,
    search::SearchPageState,
    settings::SettingsAction,
};
use crate::{
    library::{
        FavoriteTarget, PlaylistListDelegate, SearchCardGridDelegate, TrackTableDelegate,
        TrackTableEvent,
    },
    settings::{HomeEntry, LibraryCache},
    singleflight::SingleFlight,
};

pub(super) enum BrowserEvent {
    ToggleAccountMenu,
    CloseAccountMenu,
    Logout,
    Error(String),
}

pub(super) struct BrowserView {
    pub(super) library_loading: bool,
    pub(super) playlist: PlaylistPageState,
    pub(super) library_generation: u64,
    pub(super) playlist_page_requests: SingleFlight<PlaylistPageKey, PlaylistPage>,
    pub(super) main_content: MainContent,
    pub(super) navigation_history: NavigationHistory,
    pub(super) home: HomePageState,
    pub(super) charts: ChartsPageState,
    pub(super) search: SearchPageState,
    pub(super) artist: ArtistPageState,
    pub(super) playlist_list: Entity<ListState<PlaylistListDelegate>>,
    pub(super) track_table: Entity<TableState<TrackTableDelegate>>,
    pub(super) search_track_table: Entity<TableState<TrackTableDelegate>>,
    pub(super) artist_song_table: Entity<TableState<TrackTableDelegate>>,
    pub(super) search_card_grid: Entity<ListState<SearchCardGridDelegate>>,
    pub(super) artist_album_grid: Entity<ListState<SearchCardGridDelegate>>,
    pub(super) search_input: Entity<InputState>,
    pub(super) library_cache: LibraryCache,
    pub(super) page_resource_cache: PageResourceCache,
    pub(super) liked_tracks: HashMap<String, bool>,
    pub(super) liked_state_loading: HashSet<String>,
    pub(super) liked_toggle_loading: HashSet<String>,
    pub(super) pending_playlist_favorites: HashSet<FavoriteTarget>,
    pub(super) account: Entity<Account>,
    pub(super) preferences: Entity<Preferences>,
    pub(super) playback: Entity<Playback>,
    pub(super) protocol_client: Option<ProtocolClient>,
    pub(super) update_check_in_progress: Entity<bool>,
    navigation_view: Entity<NavigationView>,
    pub(super) sidebar_view: Entity<SidebarView>,
    content_width: Pixels,
    pub(super) account_menu_open: bool,
    pub(super) window_handle: AnyWindowHandle,
    _subscriptions: Vec<Subscription>,
    _window_subscriptions: Vec<Subscription>,
    #[cfg(test)]
    render_count: usize,
}

impl EventEmitter<BrowserEvent> for BrowserView {}
impl EventEmitter<SettingsAction> for BrowserView {}

impl BrowserView {
    pub(super) fn new(
        window: &mut Window,
        account: Entity<Account>,
        preferences: Entity<Preferences>,
        playback: Entity<Playback>,
        update_check_in_progress: Entity<bool>,
        cx: &mut Context<Self>,
    ) -> Self {
        let history_limit = preferences.read(cx).settings.navigation_history_limit;
        let protocol_client = playback.read(cx).protocol_client.clone();
        let playlist_page_requests = playback.read(cx).playlist_page_requests.clone();
        let playlist_list =
            cx.new(|cx| ListState::new(PlaylistListDelegate::new(), window, cx).searchable(false));
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("想播放什么？")
                .context_menu(false)
        });
        // Delegate 只发出交互/补页信号；这里把信号接回应用实体，避免控件直接管理网络状态。
        let (load_more_sender, load_more_receiver) = mpsc::channel(1);
        let (search_load_more_sender, search_load_more_receiver) = mpsc::channel(1);
        let (search_card_load_more_sender, search_card_load_more_receiver) = mpsc::channel(1);
        let (artist_album_load_more_sender, artist_album_load_more_receiver) = mpsc::channel(1);
        let (artist_song_load_more_sender, _) = mpsc::channel(1);
        let (track_event_sender, mut track_event_receiver) = mpsc::unbounded_channel();
        let track_table = cx.new(|cx| {
            TableState::new(
                TrackTableDelegate::new(load_more_sender, track_event_sender.clone()),
                window,
                cx,
            )
            .col_selectable(false)
            .col_movable(false)
            .sortable(false)
        });
        let search_track_table = cx.new(|cx| {
            TableState::new(
                TrackTableDelegate::new(search_load_more_sender, track_event_sender.clone()),
                window,
                cx,
            )
            .col_selectable(false)
            .col_movable(false)
            .sortable(false)
        });
        let search_card_grid = cx.new(|cx| {
            ListState::new(
                SearchCardGridDelegate::new(
                    track_event_sender.clone(),
                    search_card_load_more_sender,
                ),
                window,
                cx,
            )
            .searchable(false)
            .selectable(false)
        });
        let artist_song_table = cx.new(|cx| {
            TableState::new(
                TrackTableDelegate::new(artist_song_load_more_sender, track_event_sender.clone())
                    .without_header(),
                window,
                cx,
            )
            .col_selectable(false)
            .col_movable(false)
            .sortable(false)
        });
        let artist_album_grid = cx.new(|cx| {
            ListState::new(
                SearchCardGridDelegate::new(
                    track_event_sender.clone(),
                    artist_album_load_more_sender,
                ),
                window,
                cx,
            )
            .searchable(false)
            .selectable(false)
        });
        let navigation_view =
            cx.new(|cx| NavigationView::new(account.clone(), search_input.clone(), cx));
        let sidebar_view =
            cx.new(|cx| SidebarView::new(preferences.clone(), playlist_list.clone(), window, cx));
        let subscriptions = vec![
            cx.observe(&preferences, |_, _, cx| cx.notify()),
            cx.observe(&account, |_, _, cx| cx.notify()),
            cx.observe(&playback, |this, _, cx| {
                this.sync_table_playback_state(cx);
                cx.notify();
            }),
            cx.subscribe(
                &playback,
                |this, _, event: &PlaybackEvent, cx| match event {
                    PlaybackEvent::TrackStarted { mid, .. } => {
                        this.ensure_track_like_state(mid.clone(), cx)
                    }
                    PlaybackEvent::PlaylistPlayed(id) => this.record_library_play(id, cx),
                    PlaybackEvent::PlayBrowsedTrack => {
                        if !this.track_table.read(cx).delegate().tracks().is_empty() {
                            this.select_track(None, cx);
                        }
                    }
                    PlaybackEvent::PlaylistLoaded(resource)
                        if this
                            .playlist
                            .resource
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, resource)) =>
                    {
                        let state = navigation::lock_resource(resource);
                        let tracks = state.tracks.clone();
                        let has_more = state.has_more;
                        drop(state);
                        this.track_table.update(cx, |table, cx| {
                            table.delegate_mut().set_tracks(tracks, has_more, false);
                            cx.notify();
                        });
                        this.restore_pending_playlist_scroll(cx);
                        this.sync_table_playback_state(cx);
                    }
                    _ => {}
                },
            ),
            cx.subscribe(&track_table, |this, _, event: &TableEvent, cx| {
                if let TableEvent::DoubleClickedRow(index) = event {
                    this.select_track(Some(*index), cx);
                }
            }),
            cx.subscribe(&search_track_table, |this, _, event: &TableEvent, cx| {
                if let TableEvent::DoubleClickedRow(index) = event {
                    this.select_search_track(*index, cx);
                }
            }),
            cx.subscribe(&artist_song_table, |this, _, event: &TableEvent, cx| {
                if let TableEvent::DoubleClickedRow(index) = event {
                    this.select_artist_track(Some(*index), cx);
                }
            }),
        ];
        Self::listen_for_load_more(load_more_receiver, Self::load_playlist_page, cx);
        Self::listen_for_load_more(search_load_more_receiver, Self::load_more_search, cx);
        Self::listen_for_load_more(search_card_load_more_receiver, Self::load_more_search, cx);
        Self::listen_for_load_more(
            artist_album_load_more_receiver,
            |this, cx| {
                if this.main_content == MainContent::ArtistAlbums {
                    this.load_artist_albums(true, cx);
                }
            },
            cx,
        );

        cx.spawn(async move |this, cx| {
            while let Some(event) = track_event_receiver.recv().await {
                let Ok(window) = this.read_with(cx, |this, _| this.window_handle) else {
                    break;
                };
                // 监听按应用寿命运行；窗口关闭时忽略残留的 UI 事件，重开后使用新窗口。
                let _ = window.update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| match event {
                        TrackTableEvent::Artist(artist) => {
                            this.open_search_artist(artist, window, cx)
                        }
                        TrackTableEvent::Album(album) => {
                            this.open_home_playlist(album.into_playlist(), window, cx)
                        }
                        TrackTableEvent::Unlike(track) => this.unlike_track(track, cx),
                        TrackTableEvent::Playlist(playlist) => {
                            this.open_home_playlist(playlist, window, cx)
                        }
                    })
                });
            }
        })
        .detach();

        let mut view = Self {
            account,
            preferences,
            playback,
            protocol_client,
            update_check_in_progress,
            navigation_view,
            sidebar_view,
            content_width: px(0.),
            library_loading: false,
            playlist: PlaylistPageState::default(),
            library_generation: 0,
            playlist_page_requests,
            main_content: MainContent::Home,
            navigation_history: NavigationHistory::new(history_limit),
            home: HomePageState::default(),
            charts: ChartsPageState::default(),
            search: SearchPageState::default(),
            artist: ArtistPageState::default(),
            playlist_list,
            track_table,
            search_track_table,
            artist_song_table,
            search_card_grid,
            artist_album_grid,
            search_input,
            library_cache: LibraryCache::default(),
            page_resource_cache: PageResourceCache::default(),
            liked_tracks: HashMap::new(),
            liked_state_loading: HashSet::new(),
            liked_toggle_loading: HashSet::new(),
            pending_playlist_favorites: HashSet::new(),
            account_menu_open: false,
            window_handle: window.window_handle(),
            _subscriptions: subscriptions,
            _window_subscriptions: Vec::new(),
            #[cfg(test)]
            render_count: 0,
        };
        view.attach_window(window, cx);
        view
    }

    pub(super) fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input
            .update(cx, |input, cx| input.attach_window(window, cx));
        if let MainContent::Settings(page) = &self.main_content {
            page.update(cx, |page, cx| page.attach_window(window, cx));
        }
        self.sidebar_view
            .update(cx, |sidebar, cx| sidebar.attach_window(window, cx));
        self.window_handle = window.window_handle();
        self.sync_playlist_selection(window, cx);
        self._window_subscriptions = vec![
            cx.subscribe_in(
                &self.sidebar_view,
                window,
                |this, _, event: &LibraryAction, window, cx| {
                    this.handle_library_action(event, window, cx)
                },
            ),
            cx.subscribe_in(
                &self.sidebar_view,
                window,
                |this, _, _: &GoHome, window, cx| this.show_home(window, cx),
            ),
            cx.subscribe_in(
                &self.navigation_view,
                window,
                |this, _, event: &NavigationAction, window, cx| match event {
                    NavigationAction::Back => this.navigate_back(window, cx),
                    NavigationAction::Forward => this.navigate_forward(window, cx),
                    NavigationAction::Home => this.show_home(window, cx),
                    NavigationAction::Settings => this.show_settings(window, cx),
                    NavigationAction::SubmitSearch => this.submit_search(window, cx),
                    NavigationAction::ToggleAccount => cx.emit(BrowserEvent::ToggleAccountMenu),
                    NavigationAction::Logout => cx.emit(BrowserEvent::Logout),
                },
            ),
        ];
        cx.notify();
    }

    pub(super) fn notify_error(&self, message: impl Into<String>, cx: &mut Context<Self>) {
        cx.emit(BrowserEvent::Error(message.into()));
    }

    fn listen_for_load_more(
        mut receiver: mpsc::Receiver<()>,
        load_more: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            while receiver.recv().await.is_some() {
                // 控件通道关闭或应用实体销毁后结束监听；窗口关闭本身不会结束实体的寿命。
                if this.update(cx, load_more).is_err() {
                    break;
                }
            }
        })
        .detach();
    }
}

pub(super) fn browsing_area(
    browser: &Entity<BrowserView>,
    window: &Window,
    cx: &mut App,
) -> AnyElement {
    let view = browser.read(cx);
    let preferences = view.preferences.clone();
    let navigation = view.navigation_view.clone();
    let sidebar = view.sidebar_view.clone();
    let input = NavigationInput {
        home_selected: view.main_content == MainContent::Home,
        show_home_button: preferences.read(cx).settings.home_entry == HomeEntry::Button,
        can_navigate_back: !view.navigation_history.back.is_empty(),
        can_navigate_forward: !view.navigation_history.forward.is_empty(),
        account_menu_open: view.account_menu_open,
    };
    navigation.update(cx, |navigation, cx| {
        if navigation.input != input {
            navigation.input = input;
            cx.notify();
        }
    });
    let compact = window.viewport_size().width < px(1120.);
    let narrow = window.viewport_size().width < px(900.);
    let (default_sidebar_width, min_sidebar_width, max_sidebar_width) = if narrow {
        (216., 196., 260.)
    } else if compact {
        (248., 220., 320.)
    } else {
        (272., 236., 380.)
    };
    let sidebar_width = px(preferences
        .read(cx)
        .settings
        .sidebar_width
        .map(|width| width as f32)
        .unwrap_or(default_sidebar_width)
        .clamp(min_sidebar_width, max_sidebar_width));
    let content_width = window.viewport_size().width - sidebar_width;
    browser.update(cx, |view, cx| {
        // 首帧先估算，后续以实际布局宽度为准；侧栏跨尺寸断点时未必采用默认宽度。
        if view.content_width == px(0.) {
            view.content_width = content_width;
            cx.notify();
        }
    });
    // 导航输入的焦点、光标与页体各自刷新；可调整面板只负责它们共有的布局。
    div()
        .flex_1()
        .min_h_0()
        .child(
            h_resizable("library-layout")
                .on_resize(move |state: &Entity<ResizableState>, _, cx| {
                    if let Some(width) = state.read(cx).sizes().first() {
                        let value = Some(f32::from(*width).round() as u32);
                        preferences.update(cx, |preferences, _| {
                            preferences.settings.sidebar_width = value
                        });
                    }
                })
                .child(
                    resizable_panel()
                        .size(sidebar_width)
                        .size_range(px(min_sidebar_width)..px(max_sidebar_width))
                        .flex_none()
                        .child(sidebar.cached(StyleRefinement::default().size_full())),
                )
                .child(
                    resizable_panel().size_range(px(480.)..Pixels::MAX).child(
                        v_flex()
                            .h_full()
                            .min_w_0()
                            .flex_1()
                            .child(navigation.cached(NavigationView::layout(narrow)))
                            .child(
                                browser
                                    .clone()
                                    .cached(StyleRefinement::default().flex_1().w_full().min_h_0()),
                            ),
                    ),
                ),
        )
        .into_any_element()
}

impl Render for BrowserView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.render_count += 1;
        }
        let compact = window.viewport_size().width < px(1120.);
        let narrow = window.viewport_size().width < px(900.);
        let scale_factor = window.scale_factor();
        let track_table = match self.main_content {
            MainContent::Playlist => Some(&self.track_table),
            MainContent::Search => Some(&self.search_track_table),
            MainContent::Artist => Some(&self.artist_song_table),
            _ => None,
        };
        if let Some(track_table) = track_table {
            let available_width = self.content_width - super::page_horizontal_padding(narrow) * 2.;
            track_table.update(cx, |table, cx| {
                if table.delegate_mut().set_width(available_width) {
                    table.refresh(cx);
                    cx.notify();
                }
            });
        }
        let page = match self.main_content {
            MainContent::Home => {
                self.render_home(compact, narrow, self.content_width, scale_factor, cx)
            }
            MainContent::Charts => {
                self.render_charts(compact, narrow, self.content_width, scale_factor, cx)
            }
            MainContent::Search => self.render_search(narrow, self.content_width, window, cx),
            MainContent::Artist => {
                self.render_artist_content(compact, narrow, scale_factor, self.content_width, cx)
            }
            MainContent::ArtistAlbums => {
                self.render_artist_album_page(narrow, self.content_width, window, cx)
            }
            MainContent::Playlist => {
                self.render_playlist_content(compact, narrow, scale_factor, cx)
            }
            MainContent::Settings(ref page) => page
                .clone()
                .cached(StyleRefinement::default().flex_1().w_full().min_h_0())
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(page)
            .on_children_prepainted(cx.processor(|this, bounds: Vec<Bounds<Pixels>>, _, cx| {
                let width = bounds[0].size.width;
                if this.content_width != width {
                    this.content_width = width;
                    cx.notify();
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use gpui::{
        AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
        Render, Styled as _, TestAppContext, Window, div, font, px,
    };
    use gpui_component::{input::InputEvent, v_flex};

    use super::{BrowserView, MainContent};
    use crate::app::{
        account::Account,
        lyrics_loading::LyricsCache,
        playback::{Playback, PlaybackEvent, PlaybackState},
        preferences::Preferences,
    };
    use crate::design::{AppFonts, ColorTheme};
    use crate::settings::AppSettings;
    use crate::singleflight::SingleFlight;

    struct TestBrowser {
        browser: Entity<BrowserView>,
        reveal: f32,
        hidden: bool,
    }

    impl Render for TestBrowser {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            v_flex()
                .relative()
                .size_full()
                .child(if self.hidden {
                    div().flex_1().min_h_0().into_any_element()
                } else {
                    super::browsing_area(&self.browser, window, cx)
                })
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(px(112.))
                        .h(px(self.reveal))
                        .occlude(),
                )
                .child(div().h(px(112.)).flex_shrink_0())
        }
    }

    fn new_browser(window: &mut Window, cx: &mut gpui::App) -> Entity<BrowserView> {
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
        let lyrics = cx.new(|_| LyricsCache::new(None));
        let playback = cx.new(|cx| {
            Playback::new(
                PlaybackState::new(None, &preferences.read(cx).settings),
                account.clone(),
                preferences.clone(),
                lyrics,
                None,
                None,
                SingleFlight::default(),
            )
        });
        let update_check_in_progress = cx.new(|_| false);
        cx.new(|cx| {
            BrowserView::new(
                window,
                account,
                preferences,
                playback,
                update_check_in_progress,
                cx,
            )
        })
    }

    #[gpui::test]
    fn test_browser_cache_and_reopen(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|window, cx| {
            let browser = new_browser(window, cx);
            TestBrowser {
                browser,
                reveal: 0.,
                hidden: false,
            }
        });
        let browser = host.read_with(cx, |host, _| host.browser.clone());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let before = browser.read_with(cx, |browser, _| browser.render_count);
        assert!(before > 0);
        let navigation = browser.read_with(cx, |browser, _| browser.navigation_view.clone());
        let navigation_before = navigation.read_with(cx, |view, _| view.render_count);
        let playback = browser.read_with(cx, |browser, _| browser.playback.clone());
        playback.update(cx, |playback, cx| playback.set_volume(0.5, cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(browser.read_with(cx, |view, _| view.render_count), before);
        for step in 1..=30 {
            host.update(cx, |host, cx| {
                host.reveal = step as f32 * 8.;
                cx.notify();
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        assert_eq!(
            browser.read_with(cx, |browser, _| browser.render_count),
            before
        );
        assert_eq!(
            navigation.read_with(cx, |view, _| view.render_count),
            navigation_before
        );

        let input = browser.read_with(cx, |browser, _| browser.search_input.clone());
        cx.update(|window, cx| {
            input.update(cx, |input, cx| input.set_value("draft", window, cx));
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(navigation.read_with(cx, |view, _| view.render_count) > navigation_before);
        assert_eq!(browser.read_with(cx, |view, _| view.render_count), before);
        let bounds = input.read_with(cx, |input, _| input.input_bounds());
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("typed");
        assert_eq!(input.read_with(cx, |input, _| input.value()), "typed");

        cx.update(|window, cx| browser.update(cx, |browser, cx| browser.show_settings(window, cx)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(browser.read_with(cx, |browser, _| browser.render_count) > before);
        let history = browser.read_with(cx, |browser, _| browser.navigation_history.back.len());
        host.update(cx, |host, cx| {
            host.hidden = true;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        host.update(cx, |host, cx| {
            host.hidden = false;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        browser.read_with(cx, |browser, _| {
            assert!(matches!(browser.main_content, MainContent::Settings(_)));
            assert_eq!(browser.navigation_history.back.len(), history);
        });

        cx.update(|window, _| window.remove_window());
        let (_, cx) = cx.cx.add_window_view(|window, cx| {
            browser.update(cx, |browser, cx| browser.attach_window(window, cx));
            TestBrowser {
                browser: browser.clone(),
                reveal: 0.,
                hidden: false,
            }
        });
        let input = browser.read_with(cx, |browser, _| browser.search_input.clone());
        cx.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.set_value("reopened", window, cx);
                cx.emit(InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                });
            })
        });
        cx.run_until_parked();
        browser.read_with(cx, |browser, _| {
            assert!(browser.main_content == MainContent::Search);
            assert_eq!(browser.search.query, "reopened");
        });
    }

    #[gpui::test]
    fn test_input_cursor_after_hidden_reopen(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|window, cx| TestBrowser {
            browser: new_browser(window, cx),
            reveal: 0.,
            hidden: false,
        });
        let browser = host.read_with(cx, |host, _| host.browser.clone());
        let input = browser.read_with(cx, |browser, _| browser.search_input.clone());
        cx.update(|window, cx| {
            window.activate_window();
            input.update(cx, |input, cx| input.set_value("draft", window, cx));
            window.draw(cx).clear(cx);
        });
        let bounds = input.read_with(cx, |input, _| input.input_bounds());
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.simulate_input("a");
        let draft = input.read_with(cx, |input, _| input.value());
        cx.update(|window, cx| window.blur(cx));
        host.update(cx, |host, cx| {
            host.hidden = true;
            cx.notify();
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.remove_window();
        });
        let previous = input.downgrade();
        drop(input);

        let (host, cx) = cx.cx.add_window_view(|window, cx| {
            browser.update(cx, |browser, cx| browser.attach_window(window, cx));
            window.activate_window();
            TestBrowser {
                browser: browser.clone(),
                reveal: 0.,
                hidden: true,
            }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        host.update(cx, |host, cx| {
            host.hidden = false;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let input = browser.read_with(cx, |browser, _| browser.search_input.clone());
        assert_eq!(input.read_with(cx, |input, _| input.value()), draft);
        let bounds = input.read_with(cx, |input, _| input.input_bounds());
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.simulate_input("b");
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(gpui::Focusable::focus_handle(&input, cx).is_focused(window));
            let bounds = input.read(cx).input_bounds().scale(window.scale_factor());
            let (cursor, _) = input.read(cx).cursor_layout().unwrap();
            let cursor_width = cursor.size.width.scale(window.scale_factor()).round();
            assert!(window.painted_quads().iter().any(|quad| {
                quad.bounds.size.width == cursor_width
                    && quad.bounds.size.height > px(10.).scale(window.scale_factor())
                    && bounds.contains(&quad.bounds.center())
            }));
        });
        assert_eq!(previous.upgrade(), Some(input));
    }

    #[gpui::test]
    fn test_logo_home_entry(cx: &mut TestAppContext) {
        use crate::settings::HomeEntry;

        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|window, cx| TestBrowser {
            browser: new_browser(window, cx),
            reveal: 0.,
            hidden: false,
        });
        let browser = host.read_with(cx, |host, _| host.browser.clone());
        for entry in [HomeEntry::Button, HomeEntry::Logo] {
            browser.update(cx, |browser, cx| {
                browser.preferences.update(cx, |preferences, cx| {
                    preferences.settings.home_entry = entry;
                    cx.notify();
                })
            });
            cx.update(|window, cx| {
                browser.update(cx, |browser, cx| browser.show_settings(window, cx));
                window.draw(cx).clear(cx);
            });
            let logo = cx
                .debug_bounds("sidebar-logo")
                .expect("sidebar logo is rendered");
            cx.simulate_click(logo.center(), gpui::Modifiers::none());
            cx.run_until_parked();
            assert!(browser.read_with(cx, |browser, _| match entry {
                HomeEntry::Button => matches!(browser.main_content, MainContent::Settings(_)),
                HomeEntry::Logo => browser.main_content == MainContent::Home,
            }));
        }
    }

    #[gpui::test]
    fn test_sidebar_font_scale(cx: &mut TestAppContext) {
        use crate::settings::UiFontScale;

        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|window, cx| {
            window.set_rem_size(px(14.));
            TestBrowser {
                browser: new_browser(window, cx),
                reveal: 0.,
                hidden: false,
            }
        });
        let browser = host.read_with(cx, |host, _| host.browser.clone());
        let preferences = browser.read_with(cx, |browser, _| browser.preferences.clone());
        let list = browser.read_with(cx, |browser, _| browser.playlist_list.clone());
        list.update(cx, |list, cx| {
            list.delegate_mut()
                .set_playlists(vec![lyrune_api::UserPlaylist::liked()]);
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let mut text = cx.debug_bounds("sidebar-playlist-0").unwrap();
        let mut scale = UiFontScale {
            body: 130,
            ..UiFontScale::default()
        };
        for small in [100, 130] {
            scale.small = small;
            cx.update(|window, cx| {
                preferences.update(cx, |prefs, cx| prefs.set_ui_font_scale(scale, window, cx));
                window.draw(cx).clear(cx);
            });
            let enlarged = cx.debug_bounds("sidebar-playlist-0").unwrap();
            assert!(enlarged.size.height > text.size.height);
            assert!(enlarged.size.height <= px(60.));
            assert_eq!(enlarged.size.width, text.size.width);
            text = enlarged;
        }
    }

    #[gpui::test]
    fn test_track_font_scale(cx: &mut TestAppContext) {
        use std::sync::Arc;

        use crate::settings::UiFontScale;

        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|window, cx| {
            window.set_rem_size(px(14.));
            TestBrowser {
                browser: new_browser(window, cx),
                reveal: 0.,
                hidden: false,
            }
        });
        cx.simulate_resize(gpui::size(px(1440.), px(850.)));
        let browser = host.read_with(cx, |host, _| host.browser.clone());
        let preferences = browser.update(cx, |browser, cx| {
            browser.main_content = MainContent::Playlist;
            let track = serde_json::from_value(serde_json::json!({
                "mid": "song", "title": "Song", "artists": "Artist",
                "album": "Album", "album_mid": "album", "duration_seconds": 180,
            }))
            .unwrap();
            browser.track_table.update(cx, |table, cx| {
                table
                    .delegate_mut()
                    .set_tracks(vec![Arc::new(track)], false, false);
                cx.notify();
            });
            cx.notify();
            browser.preferences.clone()
        });
        for (body, small, name, number, artist) in
            [(100, 100, 14., 14., 10.5), (120, 90, 16.8, 12.6, 9.45)]
        {
            let (name_height, number_height, artist_height) = cx.update(|window, cx| {
                let scale = UiFontScale {
                    body,
                    small,
                    ..UiFontScale::default()
                };
                preferences.update(cx, |prefs, cx| prefs.set_ui_font_scale(scale, window, cx));
                window.draw(cx).clear(cx);
                let line_height = window.text_style().line_height;
                let height = |size| {
                    window.pixel_snap(line_height.to_pixels(px(size).into(), window.rem_size()))
                };
                (height(name), height(number), height(artist))
            });
            let mut height = |selector| cx.debug_bounds(selector).unwrap().size.height;
            assert_eq!(height("track-table-heading-1"), name_height);
            assert_eq!(height("track-number-0"), number_height);
            assert_eq!(height("track-metadata-0"), name_height + artist_height);
            assert_eq!(height("track-row-0"), px(64.));
        }
    }

    #[gpui::test]
    fn test_sidebar_playlist_navigation(cx: &mut TestAppContext) {
        use gpui::{Modifiers, size};
        use gpui_component::{IndexPath, scroll::Scrollbar};
        use lyrune_api::{UserPlaylist, UserPlaylistId};

        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|window, cx| TestBrowser {
            browser: new_browser(window, cx),
            reveal: 0.,
            hidden: false,
        });
        let browser = host.read_with(cx, |host, _| host.browser.clone());
        let list = browser.read_with(cx, |browser, _| browser.playlist_list.clone());
        let favorite = UserPlaylist {
            id: UserPlaylistId::Favorite { diss_id: 23 },
            title: "写代码时听的钢琴与原声吉他".into(),
            ..UserPlaylist::liked()
        };
        let created = UserPlaylist {
            id: UserPlaylistId::Created { tid: 12, dir_id: 1 },
            title: "傍晚散步".into(),
            ..UserPlaylist::liked()
        };
        for (width, title, path, playlists) in [
            (
                850.,
                "sidebar-playlist-1",
                IndexPath::new(1),
                vec![UserPlaylist::liked(), favorite.clone()],
            ),
            (
                1280.,
                "sidebar-playlist-3",
                IndexPath::new(3),
                vec![
                    UserPlaylist::liked(),
                    created,
                    UserPlaylist {
                        id: UserPlaylistId::Favorite { diss_id: 22 },
                        title: "民谣".into(),
                        ..UserPlaylist::liked()
                    },
                    favorite.clone(),
                ],
            ),
        ] {
            cx.simulate_resize(size(px(width), px(760.)));
            list.update(cx, |list, cx| {
                list.delegate_mut().set_playlists(playlists);
                cx.notify();
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let bounds = cx.debug_bounds(title).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert_eq!(cx.debug_bounds(title), Some(bounds));
            let highlight = cx.debug_bounds("sidebar-selection-background").unwrap();
            let indicator = cx.debug_bounds("sidebar-selection").unwrap();
            let sidebar = cx.debug_bounds("sidebar-logo").unwrap();
            let viewport = list.read_with(cx, |list, _| list.scroll_handle().bounds());
            assert_eq!(viewport.right(), sidebar.right());
            assert_eq!(viewport.bottom(), px(760. - 112.));
            assert_eq!(
                highlight.left() - sidebar.left(),
                sidebar.right() - highlight.right()
            );
            assert_eq!(highlight.right(), viewport.right() - Scrollbar::width());
            assert_eq!(indicator.right(), highlight.right() - px(8.));
            browser.read_with(cx, |browser, _| {
                assert_eq!(browser.playlist.selected.as_ref().unwrap().id, favorite.id);
            });
            let liked = cx.debug_bounds("sidebar-playlist-0").unwrap();
            cx.simulate_click(liked.center(), Modifiers::none());
            cx.update(|window, cx| {
                browser.update(cx, |browser, cx| browser.navigate_back(window, cx))
            });
            assert_eq!(
                list.read_with(cx, |list, _| list.selected_index()),
                Some(path)
            );
        }
    }

    #[gpui::test]
    fn test_library_sort_before_directory_loads(cx: &mut TestAppContext) {
        use lyrune_api::{CredentialSession, UserPlaylistId};

        use crate::settings::{LibraryPreferences, LibrarySort};

        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|window, cx| TestBrowser {
            browser: new_browser(window, cx),
            reveal: 0.,
            hidden: false,
        });
        let browser = host.read_with(cx, |host, _| host.browser.clone());
        let credential = serde_json::from_value(serde_json::json!({
            "music_id": 7, "music_key": "", "refresh_token": "", "refresh_key": "", "login_type": 2
        }))
        .unwrap();
        let id = UserPlaylistId::Favorite { diss_id: 42 };
        let mut saved = LibraryPreferences {
            pinned: vec![id.clone(), UserPlaylistId::Liked],
            recently_played: vec![id],
            ..LibraryPreferences::default()
        };
        let preferences = browser.read_with(cx, |browser, _| browser.preferences.clone());
        preferences.update(cx, |prefs, _| {
            prefs.settings.library_preferences.insert(7, saved.clone());
        });
        browser.update(cx, |browser, cx| {
            browser.account.update(cx, |account, _| {
                account.credential = Some(CredentialSession::new(credential));
            });
            browser.load_library(false, cx);
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("sidebar-playlist-0").is_none());
        let sort = cx.debug_bounds("library-sort").unwrap();
        cx.simulate_click(sort.center(), gpui::Modifiers::none());
        cx.simulate_keystrokes("down down enter");
        saved.sort = LibrarySort::Name;
        preferences.read_with(cx, |prefs, _| {
            assert_eq!(prefs.settings.library_preferences[&7], saved);
        });
    }

    #[gpui::test]
    fn test_library_controls(cx: &mut TestAppContext) {
        use gpui::{Modifiers, MouseButton, size};
        use gpui_component::{IndexPath, list::ListDelegate};
        use lyrune_api::{UserPlaylist, UserPlaylistId};

        use crate::{library::LibraryFilter, settings::LibrarySort};

        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|window, cx| TestBrowser {
            browser: new_browser(window, cx),
            reveal: 0.,
            hidden: false,
        });
        let browser = host.read_with(cx, |host, _| host.browser.clone());
        let list = browser.read_with(cx, |browser, _| browser.playlist_list.clone());
        let album = UserPlaylist {
            id: UserPlaylistId::Album {
                mid: "album".into(),
            },
            title: "1989".into(),
            owner: "Taylor Swift".into(),
            ..UserPlaylist::liked()
        };
        let favorite = UserPlaylist {
            id: UserPlaylistId::Favorite { diss_id: 42 },
            title: "JPOP".into(),
            ..UserPlaylist::liked()
        };
        list.update(cx, |list, cx| {
            list.delegate_mut()
                .set_playlists(vec![UserPlaylist::liked(), favorite.clone()]);
            list.delegate_mut().set_favorite_albums(vec![album.clone()]);
            cx.notify();
        });
        for width in [1280., 1000., 850.] {
            cx.simulate_resize(size(px(width), px(760.)));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let title = cx.debug_bounds("library-title").unwrap();
            assert!(cx.debug_bounds("sidebar-logo").unwrap().bottom() < title.top());
            assert!(title.bottom() < cx.debug_bounds("library-playlists").unwrap().top());
        }
        let click = |id: &'static str, cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let point = cx.debug_bounds(id).unwrap().center();
            cx.simulate_click(point, Modifiers::none());
        };
        click("sidebar-playlist-2", cx);
        list.read_with(cx, |list, _| {
            assert_eq!(list.selected_index(), Some(IndexPath::new(2)));
            assert!(list.delegate().preferences.recently_played.is_empty());
        });
        let playback = browser.read_with(cx, |browser, _| browser.playback.clone());
        playback.update(cx, |_, cx| {
            cx.emit(PlaybackEvent::PlaylistPlayed(album.id.clone()))
        });
        click("library-sort", cx);
        cx.simulate_keystrokes("down enter");
        list.read_with(cx, |list, _| {
            assert_eq!(
                list.delegate().preferences.recently_played,
                std::slice::from_ref(&album.id)
            );
            assert_eq!(list.selected_index(), Some(IndexPath::new(2)));
            assert_eq!(list.delegate().playlist_index(IndexPath::new(2)), Some(2));
        });
        click("library-playlists", cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("library-artists").is_none());
        let parent = cx.debug_bounds("library-playlists").unwrap();
        assert_eq!(
            cx.debug_bounds("library-created").unwrap().center().y,
            parent.center().y
        );
        click("library-favorites", cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("library-created").is_none());
        assert_eq!(
            cx.debug_bounds("library-favorites").unwrap().left(),
            cx.debug_bounds("library-playlists").unwrap().right()
        );
        list.read_with(cx, |list, cx| {
            assert_eq!(list.delegate().filter, LibraryFilter::Favorites);
            assert_eq!(list.delegate().items_count(0, cx), 1);
            assert_eq!(list.selected_index(), None);
        });
        click("library-favorites", cx);
        assert_eq!(
            list.read_with(cx, |list, _| list.delegate().filter),
            LibraryFilter::Playlists
        );
        click("library-clear", cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let sort = cx.debug_bounds("library-sort").unwrap();
        click("library-search", cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let input = cx.debug_bounds("library-search-input").unwrap();
        assert_eq!(cx.debug_bounds("library-sort"), Some(sort));
        assert!(sort.left() - input.right() >= px(20.));
        cx.simulate_click(input.center(), Modifiers::none());
        cx.simulate_input("sWift");
        list.read_with(cx, |list, cx| {
            assert_eq!(list.delegate().items_count(0, cx), 1);
            assert_eq!(list.selected_index(), Some(IndexPath::new(0)));
        });
        click("library-playlists", cx);
        click("library-favorites", cx);
        list.read_with(cx, |list, cx| {
            assert_eq!(list.delegate().filter, LibraryFilter::Favorites);
            assert_eq!(list.delegate().items_count(0, cx), 0);
        });
        click("library-clear", cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("library-search-input").is_some());
        list.read_with(cx, |list, cx| {
            assert_eq!(list.delegate().filter, LibraryFilter::All);
            assert_eq!(list.delegate().items_count(0, cx), 1);
        });
        cx.simulate_keystrokes("escape");
        list.read_with(cx, |list, cx| {
            assert_eq!(list.delegate().items_count(0, cx), 3);
            assert_eq!(list.selected_index(), Some(IndexPath::new(2)));
        });
        click("library-search", cx);
        cx.simulate_input("jpop");
        click("library-sort", cx);
        cx.simulate_keystrokes("down enter");
        click("sidebar-playlist-1", cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("library-search-input").is_some());
        list.read_with(cx, |list, cx| {
            assert_eq!(list.delegate().items_count(0, cx), 1);
            assert_eq!(list.selected_index(), Some(IndexPath::new(0)));
        });
        click("library-search-input", cx);
        cx.simulate_keystrokes("ctrl-a backspace");
        click("library-title", cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("library-search-input").is_none());
        list.read_with(cx, |list, cx| {
            assert_eq!(list.delegate().items_count(0, cx), 3);
            assert_eq!(list.selected_index(), Some(IndexPath::new(1)));
        });
        click("sidebar-playlist-2", cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let row = cx.debug_bounds("sidebar-playlist-1").unwrap().center();
        cx.simulate_mouse_down(row, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(row, MouseButton::Right, Modifiers::none());
        cx.simulate_keystrokes("down enter");
        list.read_with(cx, |list, _| {
            assert_eq!(
                list.delegate().preferences.pinned,
                [UserPlaylistId::Liked, favorite.id.clone()]
            );
            assert_eq!(list.selected_index(), Some(IndexPath::new(2)));
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let first = cx.debug_bounds("sidebar-playlist-0").unwrap().center();
        let second = cx.debug_bounds("sidebar-playlist-1").unwrap().center();
        cx.simulate_mouse_down(first, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(
            first + gpui::point(px(0.), px(9.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.simulate_mouse_move(second, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(second, MouseButton::Left, Modifiers::none());
        list.read_with(cx, |list, _| {
            assert_eq!(
                list.delegate().preferences.pinned,
                [favorite.id, UserPlaylistId::Liked]
            );
            assert_eq!(list.selected_index(), Some(IndexPath::new(2)));
        });
        click("library-search", cx);
        click("library-sort", cx);
        cx.simulate_keystrokes("down down enter");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("library-search").is_some());
        list.read_with(cx, |list, _| {
            assert_eq!(list.delegate().preferences.sort, LibrarySort::Name);
            assert_eq!(list.delegate().playlist_index(IndexPath::new(0)), Some(1));
        });
        browser.read_with(cx, |browser, cx| {
            assert_eq!(browser.playlist.selected.as_ref().unwrap().id, album.id);
            assert!(browser.search_input.read(cx).value().is_empty());
        });
    }

    #[gpui::test]
    fn test_playlist_favorite_navigation(cx: &mut TestAppContext) {
        use crate::library::FavoriteTarget;
        use gpui_component::IndexPath;
        use lyrune_api::{UserPlaylist, UserPlaylistId};

        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|window, cx| TestBrowser {
            browser: new_browser(window, cx),
            reveal: 0.,
            hidden: false,
        });
        let browser = host.read_with(cx, |host, _| host.browser.clone());
        let list = browser.read_with(cx, |browser, _| browser.playlist_list.clone());
        let first = UserPlaylist {
            id: UserPlaylistId::Favorite { diss_id: 21 },
            ..UserPlaylist::liked()
        };
        let second = UserPlaylist {
            id: UserPlaylistId::Favorite { diss_id: 22 },
            ..UserPlaylist::liked()
        };
        let recommended = UserPlaylist {
            id: UserPlaylistId::Recommended { diss_id: 21 },
            ..first.clone()
        };
        list.update(cx, |list, _| {
            list.delegate_mut().set_playlists(vec![
                UserPlaylist::liked(),
                first.clone(),
                second.clone(),
            ]);
        });
        cx.update(|window, cx| {
            browser.update(cx, |browser, cx| {
                browser.select_playlist(2, window, cx);
                browser.select_playlist(1, window, cx);
            });
        });
        browser.update(cx, |browser, cx| {
            browser.apply_playlist_favorite(7, first.clone(), false, cx);
            assert_eq!(browser.playlist.selected.as_ref().unwrap().id, first.id);
            assert_eq!(browser.playlist.selected_index, None);
        });
        list.read_with(cx, |list, _| {
            assert_eq!(list.selected_index(), None);
            assert_eq!(
                list.delegate().favorite_state(&recommended.id),
                Some((FavoriteTarget::Playlist(21), false))
            );
        });
        cx.update(|window, cx| {
            browser.update(cx, |browser, cx| browser.navigate_back(window, cx));
        });
        list.read_with(cx, |list, _| {
            assert_eq!(list.selected_index(), Some(IndexPath::new(1)));
            assert_eq!(list.delegate().playlist(1).unwrap().id, second.id);
        });
        browser.update(cx, |browser, cx| {
            browser.apply_playlist_favorite(7, recommended, true, cx)
        });
        list.read_with(cx, |list, _| {
            assert_eq!(list.selected_index(), Some(IndexPath::new(1)));
            assert_eq!(
                list.delegate().favorite_state(&first.id),
                Some((FavoriteTarget::Playlist(21), true))
            );
            assert_eq!(list.delegate().playlist(2).unwrap().id, first.id);
        });
    }

    #[gpui::test]
    fn test_followed_artist_navigation(cx: &mut TestAppContext) {
        use gpui_component::IndexPath;
        use lyrune_api::{SearchArtist, UserPlaylist, UserPlaylistId};

        use crate::library::FavoriteTarget;

        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|window, cx| TestBrowser {
            browser: new_browser(window, cx),
            reveal: 0.,
            hidden: false,
        });
        let browser = host.read_with(cx, |host, _| host.browser.clone());
        let list = browser.read_with(cx, |browser, _| browser.playlist_list.clone());
        let artist = SearchArtist {
            mid: "mid".into(),
            name: "Artist".into(),
            cover_url: None,
        };
        let album = UserPlaylist {
            id: UserPlaylistId::Album {
                mid: artist.mid.clone(),
            },
            ..UserPlaylist::liked()
        };
        let entry = artist.clone().into_playlist();
        list.update(cx, |list, cx| {
            let delegate = list.delegate_mut();
            delegate.set_playlists(vec![UserPlaylist::liked()]);
            delegate.set_favorite_albums(vec![album.clone()]);
            assert_eq!(delegate.favorite_state(&entry.id), None);
            delegate.set_followed_artists(vec![artist.clone()]);
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let row = cx.debug_bounds("sidebar-playlist-2").unwrap();
        cx.simulate_click(row.center(), gpui::Modifiers::none());
        browser.update(cx, |browser, cx| {
            assert!(browser.main_content == MainContent::Artist);
            assert_eq!(browser.artist.selected.as_ref(), Some(&artist));
            browser.apply_playlist_favorite(7, entry.clone(), false, cx);
            assert!(browser.main_content == MainContent::Artist);
        });
        list.read_with(cx, |list, _| {
            assert_eq!(list.selected_index(), None);
            assert_eq!(
                list.delegate().favorite_state(&entry.id),
                Some((FavoriteTarget::Artist("mid".into()), false))
            );
            assert_eq!(
                list.delegate().favorite_state(&album.id),
                Some((FavoriteTarget::Album("mid".into()), true))
            );
        });
        browser.update(cx, |browser, cx| {
            browser.apply_playlist_favorite(7, entry, true, cx)
        });
        list.read_with(cx, |list, _| {
            let selected = list.selected_index().unwrap();
            assert_eq!(selected, IndexPath::new(2));
            assert_eq!(list.delegate().playlist_index(selected), Some(2));
            assert!(list.delegate().preferences.recently_played.is_empty());
        });
    }

    #[gpui::test]
    fn test_home_section_spacing(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|window, cx| {
            window.set_rem_size(px(14.));
            TestBrowser {
                browser: new_browser(window, cx),
                reveal: 0.,
                hidden: false,
            }
        });
        let browser = host.read_with(cx, |host, _| host.browser.clone());
        browser.update(cx, |browser, cx| {
            browser.home.loaded = true;
            browser.home.playlists = vec![lyrune_api::UserPlaylist::liked()];
            cx.notify();
        });
        for width in [850., 1440.] {
            cx.simulate_resize(gpui::size(px(width), px(1200.)));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let recommendations = cx.debug_bounds("智能推荐").unwrap();
            let daily = cx.debug_bounds("home-daily").unwrap();
            let guess = cx.debug_bounds("home-guess").unwrap();
            let playlists = cx.debug_bounds("今日歌单").unwrap();
            let cover = cx.debug_bounds("home-playlist-cover-0").unwrap();
            assert_eq!(daily.top() - recommendations.bottom(), px(12.));
            assert_eq!(
                playlists.top() - daily.bottom().max(guess.bottom()),
                px(24.)
            );
            assert_eq!(cover.top() - playlists.bottom(), px(12.));
        }
    }

    #[gpui::test]
    fn test_home_and_settings_history(cx: &mut TestAppContext) {
        use gpui::{Modifiers, ScrollDelta, ScrollEvent, point, size};

        use crate::app::settings::SettingsTab;

        let settings_page = |browser: &BrowserView| {
            let MainContent::Settings(page) = &browser.main_content else {
                panic!("expected settings page");
            };
            page.clone()
        };

        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|window, cx| TestBrowser {
            browser: new_browser(window, cx),
            reveal: 0.,
            hidden: false,
        });
        cx.simulate_resize(size(px(850.), px(420.)));
        let browser = host.read_with(cx, |host, _| host.browser.clone());
        let home = browser.update(cx, |browser, cx| {
            browser.home.loaded = true;
            cx.notify();
            browser.home.scroll_handle.clone()
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_event(ScrollEvent {
            position: home.bounds().center(),
            delta: ScrollDelta::Pixels(point(px(0.), -px(60.))),
            ..Default::default()
        });
        assert_eq!(home.offset().y, -px(60.));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(cx.debug_bounds("scrollbar-overlay"), Some(home.bounds()));
        cx.update(|window, cx| browser.update(cx, |browser, cx| browser.show_settings(window, cx)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let lyrics = cx.debug_bounds("歌词").unwrap();
        cx.simulate_click(lyrics.center(), Modifiers::none());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let first = browser.read_with(cx, |browser, cx| {
            let page = settings_page(browser);
            let scroll = &page.read(cx).settings_scroll_handle;
            scroll.set_offset(point(px(0.), -px(80.)));
            page.entity_id()
        });
        cx.update(|window, cx| {
            browser.update(cx, |browser, cx| {
                browser.show_home(window, cx);
                assert_eq!(home.offset().y, px(0.));
                browser.show_settings(window, cx);
                let page = settings_page(browser);
                assert_ne!(page.entity_id(), first);
                assert!(page.read(cx).tab == SettingsTab::Appearance);
                assert_eq!(page.read(cx).settings_scroll_handle.offset().y, px(0.));
                browser.navigate_back(window, cx);
                browser.navigate_back(window, cx);
                browser.navigate_back(window, cx);
            });
            window.draw(cx).clear(cx);
        });
        assert_eq!(home.offset().y, -px(60.));
        cx.update(|window, cx| {
            browser.update(cx, |browser, cx| browser.navigate_forward(window, cx));
            window.draw(cx).clear(cx);
        });
        browser.read_with(cx, |browser, cx| {
            let page = settings_page(browser);
            assert_ne!(page.entity_id(), first);
            assert!(page.read(cx).tab == SettingsTab::Lyrics);
            assert_eq!(page.read(cx).settings_scroll_handle.offset().y, -px(80.));
        });
    }

    #[gpui::test]
    fn test_chart_navigation_and_periods(cx: &mut TestAppContext) {
        use std::sync::Arc;

        use gpui::{Modifiers, ScrollDelta, ScrollEvent, point, size};
        use lyrune_api::{Chart, ChartGroup};

        use crate::app::navigation::{PlaylistCachePolicy, lock_resource};

        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|window, cx| TestBrowser {
            browser: new_browser(window, cx),
            reveal: 0.,
            hidden: false,
        });
        let browser = host.read_with(cx, |host, _| host.browser.clone());
        let chart = |id| {
            serde_json::from_value::<Chart>(serde_json::json!({
                "topId": id, "title": format!("榜单 {id}"), "period": "2026_42",
                "frontPicUrl": "", "updateTips": "每周更新", "totalNum": 1,
                "song": [{"title": "歌曲", "singerName": "艺人"}],
                "history": {"year": [2026, 2025], "subPeriod": [[42, 41], [52, 50]]}
            }))
            .unwrap()
        };
        let weekly = chart(5);
        let resources = browser.update(cx, |browser, cx| {
            browser.charts.groups = Arc::new(vec![
                ChartGroup { group_id: 0, group_name: "巅峰榜".into(), toplist: vec![chart(62), chart(26), chart(27), chart(4)] },
                ChartGroup { group_id: 1, group_name: "地区榜".into(), toplist: vec![weekly.clone()] },
            ]);
            let resources = ["2026_42", "2025_50"].map(|period| {
                let mut playlist = weekly.playlist(period.into());
                playlist.cover_url = None;
                let resource = browser.page_resource_cache.playlist(0, playlist.clone(), false, PlaylistCachePolicy::Fresh);
                let track = serde_json::from_value(serde_json::json!({
                    "mid": period, "title": period, "artists": "艺人", "album": "专辑", "album_mid": "", "duration_seconds": 180
                })).unwrap();
                lock_resource(&resource).apply_page(playlist, vec![Arc::new(track)], false, 1, 0);
                resource
            });
            cx.notify();
            resources
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let charts = cx.debug_bounds("home-charts").unwrap();
        cx.simulate_click(charts.center(), Modifiers::none());
        for (width, height) in [(850., 600.), (1440., 1500.)] {
            cx.simulate_resize(size(px(width), px(height)));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let first = cx.debug_bounds("chart-62").unwrap();
            let second = cx.debug_bounds("chart-26").unwrap();
            let third = cx.debug_bounds("chart-27").unwrap();
            if width < 900. {
                assert!(second.top() >= first.bottom());
                let charts =
                    browser.read_with(cx, |browser, _| browser.charts.scroll_handle.clone());
                cx.simulate_event(ScrollEvent {
                    position: charts.bounds().center(),
                    delta: ScrollDelta::Pixels(point(px(0.), -px(60.))),
                    ..Default::default()
                });
                cx.update(|window, cx| window.draw(cx).clear(cx));
                assert_eq!(charts.offset().y, -px(60.));
                assert_eq!(cx.debug_bounds("scrollbar-overlay"), Some(charts.bounds()));
            } else {
                assert_eq!(first.top(), second.top());
                assert_eq!(first.left(), third.left());
                assert_eq!(first.size.width, second.size.width);
                assert!(third.top() >= first.bottom());
            }
        }
        let card = cx.debug_bounds("chart-5").unwrap();
        cx.simulate_click(card.center(), Modifiers::none());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        browser.update(cx, |browser, cx| browser.select_track(Some(0), cx));
        let playing_id = weekly.playlist("2026_42".into()).id;
        let picker = cx.debug_bounds("chart-period").unwrap();
        cx.simulate_click(picker.center(), Modifiers::none());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let year = cx.debug_bounds("chart-year-2025").unwrap();
        cx.simulate_click(year.center(), Modifiers::none());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("chart-week-2025_51").is_none());
        let week = cx.debug_bounds("chart-week-2025_50").unwrap();
        cx.simulate_click(week.center(), Modifiers::none());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let playback = browser.read_with(cx, |browser, cx| {
            assert_eq!(
                browser.playlist.selected.as_ref().unwrap().id,
                weekly.playlist("2025_50".into()).id
            );
            assert_eq!(
                browser.playlist.selected.as_ref().unwrap().cover_url,
                Some(weekly.front_pic_url.clone())
            );
            assert_eq!(
                browser.track_table.read(cx).delegate().tracks()[0].mid,
                "2025_50"
            );
            assert_eq!(
                browser
                    .playback
                    .read(cx)
                    .state
                    .queue
                    .as_ref()
                    .unwrap()
                    .playlist_id,
                playing_id
            );
            browser.playback.clone()
        });
        playback.update(cx, |_, cx| {
            cx.emit(PlaybackEvent::PlaylistLoaded(resources[0].clone()))
        });
        cx.run_until_parked();
        browser.read_with(cx, |browser, cx| {
            assert_eq!(
                browser.track_table.read(cx).delegate().tracks()[0].mid,
                "2025_50"
            );
        });
        cx.update(|window, cx| {
            browser.update(cx, |browser, cx| {
                browser.show_home(window, cx);
                browser.navigate_back(window, cx);
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        browser.read_with(cx, |browser, _| {
            assert!(Arc::ptr_eq(
                browser.playlist.resource.as_ref().unwrap(),
                &resources[1]
            ));
        });
        browser.update(cx, |browser, cx| browser.select_track(Some(0), cx));
        browser.read_with(cx, |browser, cx| {
            assert_eq!(
                browser
                    .playback
                    .read(cx)
                    .state
                    .queue
                    .as_ref()
                    .unwrap()
                    .playlist_id,
                weekly.playlist("2025_50".into()).id
            );
        });
        let previous_cover = browser.read_with(cx, |browser, _| {
            browser
                .playlist
                .selected
                .as_ref()
                .unwrap()
                .cover_url
                .clone()
        });
        let picker = cx.debug_bounds("chart-period").unwrap();
        cx.simulate_click(picker.center(), Modifiers::none());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let week = cx.debug_bounds("chart-week-2025_52").unwrap();
        cx.simulate_click(week.center(), Modifiers::none());
        browser.read_with(cx, |browser, _| {
            let playlist = browser.playlist.selected.as_ref().unwrap();
            assert_eq!(playlist.id, weekly.playlist("2025_52".into()).id);
            assert_eq!(playlist.cover_url, previous_cover);
            assert_eq!(
                lock_resource(browser.playlist.resource.as_ref().unwrap()).fetched_at_secs,
                0
            );
        });
        cx.update(|window, cx| browser.update(cx, |browser, cx| browser.navigate_back(window, cx)));
        browser.read_with(cx, |browser, _| {
            assert!(browser.main_content == MainContent::Charts)
        });
    }

    #[gpui::test]
    fn test_chart_period_scroll(cx: &mut TestAppContext) {
        use std::sync::Arc;

        use gpui::{Modifiers, ScrollDelta, ScrollEvent, TouchPhase, point, size};
        use lyrune_api::{Chart, ChartGroup};

        use crate::app::navigation::{PlaylistCachePolicy, PlaylistScrollPosition};

        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|window, cx| TestBrowser {
            browser: new_browser(window, cx),
            reveal: 0.,
            hidden: false,
        });
        cx.simulate_resize(size(px(1440.), px(1000.)));
        let browser = host.read_with(cx, |host, _| host.browser.clone());
        let chart: Chart = serde_json::from_value(serde_json::json!({
            "topId": 5, "title": "内地榜", "period": "2026_42",
            "frontPicUrl": "", "updateTips": "每周更新", "totalNum": 0, "song": [],
            "history": {
                "year": (2010..=2026).rev().collect::<Vec<_>>(),
                "subPeriod": vec![(1..=52).rev().collect::<Vec<_>>(); 17]
            }
        }))
        .unwrap();
        browser.update(cx, |browser, cx| {
            let mut playlist = chart.playlist("2014_3".into());
            playlist.cover_url = None;
            browser.charts.groups = Arc::new(vec![ChartGroup {
                group_id: 1,
                group_name: "地区榜".into(),
                toplist: vec![chart],
            }]);
            browser.open_playlist(
                playlist,
                None,
                false,
                PlaylistCachePolicy::Fresh,
                PlaylistScrollPosition::top(),
                None,
                cx,
            );
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        for pass in 0..2 {
            let picker = cx.debug_bounds("chart-period").unwrap();
            cx.simulate_click(picker.center(), Modifiers::none());
            cx.update(|window, cx| window.draw(cx).clear(cx));
            for (list, selected) in [
                ("chart-years", "chart-year-2014"),
                ("chart-weeks", "chart-week-2014_3"),
            ] {
                let viewport = cx.debug_bounds(list).unwrap();
                let item = cx.debug_bounds(selected).unwrap();
                assert!(item.top() >= viewport.top());
                assert!(
                    item.bottom() <= viewport.bottom(),
                    "{selected}, pass {pass}: item {item:?}, viewport {viewport:?}"
                );
            }
            let viewport = cx.debug_bounds("chart-weeks").unwrap();
            assert_eq!(cx.debug_bounds("scrollbar-overlay"), Some(viewport));
            if pass == 0 {
                cx.simulate_event(ScrollEvent {
                    position: viewport.center(),
                    delta: ScrollDelta::Pixels(point(px(0.), px(2000.))),
                    modifiers: Modifiers::none(),
                    touch_phase: TouchPhase::Moved,
                    source: gpui::ScrollSource::Pointer,
                });
                browser.update(cx, |_, cx| cx.notify());
                cx.update(|window, cx| window.draw(cx).clear(cx));
                let viewport = cx.debug_bounds("chart-weeks").unwrap();
                let latest = cx.debug_bounds("chart-week-2014_52").unwrap();
                assert!(latest.top() >= viewport.top());
                assert!(latest.bottom() <= viewport.bottom());
                cx.simulate_click(picker.center(), Modifiers::none());
                cx.update(|window, cx| window.draw(cx).clear(cx));
            }
        }
    }

    #[gpui::test]
    fn test_artist_album_navigation(cx: &mut TestAppContext) {
        use std::sync::Arc;

        use gpui::{Modifiers, ScrollDelta, ScrollEvent, TouchPhase, point, size};
        use gpui_component::{list::ListDelegate, scroll::Scrollbar, table::TableEvent};
        use lyrune_api::{PlaylistPage, SearchAlbum, SearchArtist, SearchPage};

        use crate::app::navigation::{NavigationPage, PlaylistCachePolicy, lock_resource};

        cx.update(gpui_component::init);
        let (host, cx) = cx.add_window_view(|window, cx| {
            window.set_rem_size(px(14.));
            TestBrowser {
                browser: new_browser(window, cx),
                reveal: 0.,
                hidden: false,
            }
        });
        cx.simulate_resize(size(px(1000.), px(1900.)));
        let browser = host.read_with(cx, |host, _| host.browser.clone());
        browser.update(cx, |browser, cx| {
            browser.main_content = MainContent::Search;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let search_header = cx.debug_bounds("search-category-header").unwrap();
        let artist = SearchArtist {
            mid: "artist".into(),
            name: "Artist".into(),
            cover_url: None,
        };
        let albums = (0..80)
            .map(|i| SearchAlbum {
                mid: format!("album-{i}"),
                title: format!("Album {i}"),
                artist: artist.name.clone(),
                cover_url: None,
            })
            .collect::<Vec<_>>();
        let resource = cx.update(|window, cx| {
            browser.update(cx, |browser, cx| {
                let resource = browser.page_resource_cache.artist(0, &artist.mid);
                let mut state = lock_resource(&resource);
                state.apply_songs(Ok(PlaylistPage {
                    playlist: artist.clone().into_playlist(),
                    tracks: (0..20)
                        .map(|i| {
                            serde_json::from_value(serde_json::json!({
                                "mid": format!("song-{i}"),
                                "title": format!("Song {i}"),
                                "artists": "Artist",
                                "album": "Album",
                                "album_mid": "album",
                                "duration_seconds": 180,
                            }))
                            .unwrap()
                        })
                        .collect(),
                    total: 20,
                    has_more: false,
                    next_offset: 20,
                }));
                state.apply_albums(
                    0,
                    Ok(SearchPage {
                        items: albums[..40].to_vec(),
                        has_more: false,
                        next_offset: 40,
                    }),
                );
                drop(state);
                browser.open_search_artist(artist, window, cx);
                resource
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("track-row-4").is_some());
        assert!(cx.debug_bounds("track-row-5").is_none());
        assert_eq!(
            cx.debug_bounds("track-table-header").unwrap().size.height,
            px(0.)
        );
        assert_eq!(cx.debug_bounds("track-row-0").unwrap().size.height, px(64.));
        cx.simulate_resize(size(px(1000.), px(850.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let row = cx.debug_bounds("track-row-2").unwrap();
        cx.simulate_event(ScrollEvent {
            position: row.center(),
            delta: ScrollDelta::Pixels(point(px(0.), -px(100.))),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let scrolled_top = cx.debug_bounds("track-row-2").unwrap().top();
        assert!(scrolled_top < row.top());
        let viewport = browser.read_with(cx, |browser, _| browser.artist.scroll_handle.bounds());
        assert_eq!(viewport.bottom(), px(850. - 112.));
        assert_eq!(cx.debug_bounds("scrollbar-overlay"), Some(viewport));
        cx.update(|window, cx| {
            browser.update(cx, |browser, cx| {
                browser.open_search_artist(
                    SearchArtist {
                        mid: "another".into(),
                        name: "Another".into(),
                        cover_url: None,
                    },
                    window,
                    cx,
                );
                assert_eq!(browser.artist.scroll_handle.offset().y, px(0.));
                browser.navigate_back(window, cx);
            });
            window.draw(cx).clear(cx);
        });
        assert_eq!(cx.debug_bounds("track-row-2").unwrap().top(), scrolled_top);
        let preview = browser.read_with(cx, |browser, _| browser.artist_song_table.clone());
        preview.read_with(cx, |table, _| {
            assert_eq!(table.delegate().tracks().len(), 5);
            assert!(!table.delegate().has_more());
            assert_eq!(
                table
                    .vertical_scroll_handle
                    .0
                    .borrow()
                    .base_handle
                    .offset()
                    .y,
                px(0.)
            );
        });
        let row = cx.debug_bounds("track-row-2").unwrap();
        cx.simulate_event(ScrollEvent {
            position: row.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(100.))),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.simulate_resize(size(px(1000.), px(1900.)));
        preview.update(cx, |_, cx| cx.emit(TableEvent::DoubleClickedRow(3)));
        cx.run_until_parked();
        browser.read_with(cx, |browser, cx| {
            let playback = browser.playback.read(cx);
            let queue = playback.state.queue.as_ref().unwrap();
            assert_eq!(queue.tracks.len(), 20);
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let preview_ids = [
            "artist-preview-album-0",
            "artist-preview-album-1",
            "artist-preview-album-2",
            "artist-preview-album-3",
            "artist-preview-album-4",
            "artist-preview-album-5",
            "artist-preview-album-6",
            "artist-preview-album-7",
            "artist-preview-album-8",
            "artist-preview-album-9",
            "artist-preview-album-10",
            "artist-preview-album-11",
            "artist-preview-album-12",
            "artist-preview-album-13",
            "artist-preview-album-14",
        ];
        for (width, columns) in [
            (850., 3),
            (1000., 4),
            (1250., 5),
            (1440., 6),
            (1660., 7),
            (1840., 7),
        ] {
            cx.simulate_resize(size(px(width), px(1900.)));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let first = cx.debug_bounds(preview_ids[0]).unwrap();
            let last = cx.debug_bounds(preview_ids[columns - 1]).unwrap();
            let second_row_end = cx.debug_bounds(preview_ids[2 * columns - 1]).unwrap();
            assert_eq!(first.top(), last.top());
            assert_eq!(
                second_row_end.top(),
                last.bottom() + crate::library::CARD_GRID_GAP
            );
            assert_eq!(second_row_end.right(), last.right());
            assert_eq!(second_row_end.size.width, first.size.width);
            assert!(cx.debug_bounds(preview_ids[2 * columns]).is_none());
            let row = cx.debug_bounds("track-row-0").unwrap();
            let play = cx.debug_bounds("play-all-artist").unwrap();
            let songs = cx.debug_bounds("歌曲").unwrap();
            let first_cover = cx.debug_bounds("track-cover-0").unwrap();
            assert!((songs.top() - play.bottom() - px(12.)).abs() <= px(2.));
            assert_eq!(first_cover.top() - row.top(), px(10.));
            assert_eq!(row.bottom() - first_cover.bottom(), px(10.));
            assert_eq!(first_cover.top() - songs.bottom(), px(12.));
            let duration = cx.debug_bounds("track-duration-0").unwrap();
            assert!(
                (row.right() - duration.right() - px(8.) - Scrollbar::width()).abs() <= px(1.),
                "duration must align with the row at width {width}: {row:?}, {duration:?}"
            );
            preview.read_with(cx, |table, _| {
                assert_eq!(table.horizontal_scroll_handle.max_offset().x, px(0.));
            });
            let view_all = cx.debug_bounds("view-all-artist-albums").unwrap();
            let last_cover = cx.debug_bounds("track-cover-4").unwrap();
            let albums = cx.debug_bounds("专辑").unwrap();
            let album_cover = cx.debug_bounds("artist-album-content-0").unwrap();
            assert_eq!(albums.top() - last_cover.bottom(), px(24.));
            assert_eq!(album_cover.top() - albums.bottom(), px(12.));
            assert!(
                (last.right() - view_all.right() - px(8.)).abs() <= px(1.),
                "view-all button must be inset from the album row at width {width}: {last:?}, {view_all:?}"
            );
        }
        cx.simulate_resize(size(px(1000.), px(1900.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let song_resource = browser.update(cx, |browser, _| {
            let playlist = browser.artist.selected.clone().unwrap().into_playlist();
            let songs = lock_resource(&resource)
                .songs
                .as_ref()
                .unwrap()
                .items
                .clone();
            let result = browser.page_resource_cache.playlist(
                0,
                playlist.clone(),
                false,
                PlaylistCachePolicy::Fresh,
            );
            lock_resource(&result).apply_page(playlist, songs, false, 20, 0);
            result
        });
        let view_songs = cx.debug_bounds("view-all-artist-songs").unwrap();
        cx.simulate_click(view_songs.center(), Modifiers::none());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let song_header = cx.debug_bounds("artist-collection-header").unwrap();
        assert_eq!(song_header.top(), search_header.top());
        assert_eq!(song_header.size.height, search_header.size.height);
        let table_header = cx.debug_bounds("track-table-header").unwrap();
        assert_eq!(table_header.size.height, px(36.));
        assert_eq!(
            cx.debug_bounds("track-row-0").unwrap().top(),
            table_header.bottom()
        );
        for selector in [
            "track-table-heading-0",
            "track-table-heading-1",
            "track-table-heading-2",
        ] {
            let heading = cx.debug_bounds(selector).unwrap();
            assert!(
                heading.top() >= table_header.top() && heading.bottom() < table_header.bottom(),
                "heading must fit above the header border: {heading:?}, {table_header:?}"
            );
        }
        browser.read_with(cx, |browser, cx| {
            assert!(browser.main_content == MainContent::Playlist);
            assert!(Arc::ptr_eq(
                browser.playlist.resource.as_ref().unwrap(),
                &song_resource
            ));
            assert_eq!(browser.track_table.read(cx).delegate().tracks().len(), 20);
        });
        let mut previous_title_width = px(0.);
        for width in [1440., 1920.] {
            cx.simulate_resize(size(px(width), px(850.)));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let row = cx.debug_bounds("track-row-0").unwrap();
            let duration = cx.debug_bounds("track-duration-0").unwrap();
            assert!((row.right() - duration.right() - px(8.) - Scrollbar::width()).abs() <= px(1.));
            let table_header = cx.debug_bounds("track-table-header").unwrap();
            let album = cx.debug_bounds("track-table-heading-2").unwrap();
            assert!(
                (album.left() - table_header.left() - table_header.size.width * 0.5 - px(8.)).abs()
                    <= px(1.)
            );
            let table_right = table_header.right();
            assert!(
                duration.right() <= table_right - Scrollbar::width(),
                "duration must not overlap the vertical scrollbar: {duration:?}, {table_right:?}"
            );
            let title_width = cx.debug_bounds("track-title-0").unwrap().size.width;
            assert!(title_width > previous_title_width);
            previous_title_width = title_width;
            browser.read_with(cx, |browser, cx| {
                let table = browser.track_table.read(cx);
                assert_eq!(table.horizontal_scroll_handle.max_offset().x, px(0.));
                let scroll = table.vertical_scroll_handle.0.borrow();
                assert!(scroll.base_handle.max_offset().y > px(0.));
            });
        }
        let scroll = browser.read_with(cx, |browser, cx| {
            browser
                .track_table
                .read(cx)
                .vertical_scroll_handle
                .0
                .borrow()
                .base_handle
                .clone()
        });
        let line = cx.update(|window, cx| {
            gpui_base::set_smooth_scrolling(true, cx);
            window.line_height()
        });
        let row = cx.debug_bounds("track-row-2").unwrap();
        cx.simulate_event(ScrollEvent {
            position: row.center(),
            delta: ScrollDelta::Lines(point(0., -4.)),
            ..Default::default()
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        assert!(-line * 4. < scroll.offset().y && scroll.offset().y < px(0.));
        cx.simulate_resize(size(px(1000.), px(1900.)));
        cx.update(|window, cx| browser.update(cx, |browser, cx| browser.navigate_back(window, cx)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("track-row-4").is_some());
        assert!(cx.debug_bounds("track-row-5").is_none());
        let view_all = cx.debug_bounds("view-all-artist-albums").unwrap();
        cx.simulate_click(view_all.center(), Modifiers::none());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let grid = browser.read_with(cx, |browser, _| {
            assert!(browser.main_content == MainContent::ArtistAlbums);
            browser.artist_album_grid.clone()
        });
        let album_header = cx.debug_bounds("artist-collection-header").unwrap();
        assert_eq!(album_header.top(), search_header.top());
        assert_eq!(album_header.size.height, search_header.size.height);
        for (width, row_end) in [
            (850., "search-album-2"),
            (1000., "search-album-3"),
            (1250., "search-album-4"),
            (1440., "search-album-5"),
            (1840., "search-album-7"),
        ] {
            cx.simulate_resize(size(px(width), px(1900.)));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let first = cx.debug_bounds("search-album-0").unwrap();
            let last = cx.debug_bounds(row_end).unwrap();
            let header = cx.debug_bounds("artist-collection-header").unwrap();
            assert_eq!(first.top(), header.bottom());
            assert_eq!(first.origin.y, last.origin.y);
            let padding = super::super::page_horizontal_padding(width < 900.);
            assert!((last.right() - (px(width) - padding)).abs() <= px(1.));
        }
        cx.simulate_resize(size(px(1000.), px(1900.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let rows_before = grid.read_with(cx, |list, cx| list.delegate().items_count(0, cx));
        assert!(rows_before > 0);
        lock_resource(&resource).apply_albums(40, Err(anyhow::anyhow!("offline")));
        browser.update(cx, |_, cx| cx.notify());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        grid.read_with(cx, |list, cx| {
            assert_eq!(list.delegate().items_count(0, cx), rows_before);
            assert!(!list.delegate().has_more(cx));
        });
        lock_resource(&resource).album_error = None;
        lock_resource(&resource).apply_albums(
            40,
            Ok(SearchPage {
                items: albums[40..].to_vec(),
                has_more: false,
                next_offset: 80,
            }),
        );
        browser.update(cx, |browser, cx| {
            browser.artist.pending_albums_sync = true;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(grid.read_with(cx, |list, cx| list.delegate().items_count(0, cx)) > rows_before);
        let scroll = grid.read_with(cx, |list, _| list.scroll_handle().clone());
        scroll.set_offset(point(px(0.), -scroll.max_offset().y));
        grid.update(cx, |_, cx| cx.notify());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let last = cx.debug_bounds("search-album-79").unwrap();
        assert_eq!(
            scroll.bounds().bottom() - last.bottom(),
            crate::library::CARD_GRID_GAP
        );
        grid.update(cx, |list, cx| {
            list.scroll_handle().set_offset(point(px(0.), -px(300.)));
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| {
            browser.update(cx, |browser, cx| {
                let Some(NavigationPage::ArtistAlbums { scroll_offset, .. }) =
                    browser.current_navigation_page(cx)
                else {
                    panic!("artist albums must have their own history entry");
                };
                assert_eq!(scroll_offset, -px(300.));
                browser.open_home_playlist(albums[0].clone().into_playlist(), window, cx);
                browser.navigate_back(window, cx);
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            grid.read_with(cx, |list, _| list.scroll_handle().offset().y),
            -px(300.)
        );
        cx.update(|window, cx| browser.update(cx, |browser, cx| browser.navigate_back(window, cx)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        browser.read_with(cx, |browser, _| {
            assert!(browser.main_content == MainContent::Artist);
            assert!(Arc::ptr_eq(
                browser.artist.resource.as_ref().unwrap(),
                &resource
            ));
        });
        assert!(cx.debug_bounds(preview_ids[7]).is_some());
        assert!(cx.debug_bounds(preview_ids[8]).is_none());
        cx.update(|window, cx| {
            browser.update(cx, |browser, cx| browser.navigate_forward(window, cx))
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            grid.read_with(cx, |list, _| list.scroll_handle().offset().y),
            -px(300.)
        );

        lock_resource(&resource).apply_albums(
            0,
            Ok(SearchPage {
                items: albums[..5].to_vec(),
                has_more: false,
                next_offset: 5,
            }),
        );
        cx.update(|window, cx| browser.update(cx, |browser, cx| browser.navigate_back(window, cx)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let fifth = cx.debug_bounds(preview_ids[4]).unwrap();
        assert_eq!(
            fifth.left(),
            cx.debug_bounds(preview_ids[0]).unwrap().left()
        );
        assert!(cx.debug_bounds(preview_ids[5]).is_none());
    }
}
