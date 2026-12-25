use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, TestAppContext, Window, div, font, px,
};
use gpui_component::input::{Input, InputState};
use lyrune_api::{
    PlaylistPage, Quality, RecommendationKind, SearchAlbum, SearchPage, SearchResults, Track,
    UserPlaylist, UserPlaylistId,
};
use lyrune_lyrics::parse_lyrics;

use super::account::Account;
use super::animation::frame_is_due;
use super::home::HomePageState;
use super::lyrics_loading::LyricsCache;
use super::lyrics_view::{
    adjacent_lyric_timing, combined_lyric_frame_interval, lyric_highlight_progress,
    lyric_horizontal_scroll_offset, lyric_visibility_opacity,
};
use super::navigation::NavigationHistory;
use super::navigation::{
    ArtistResource, NavigationPage, PageResourceCache, PlaylistCachePolicy, PlaylistResource,
    PlaylistScrollPosition, SearchCategory, SearchMoreResults, SearchResource, SearchVisibleCounts,
    resolved_playlist_scroll_row,
};
use super::playback::{Playback, PlaybackLoad, PlaybackState};
use super::playlists::playlist_title_is_long;
use super::preferences::Preferences;
use super::progress_view::format_playback_time;
use super::queue::{PlaybackQueue, canonical_queue_track_index};
use super::{RunShortcut, backdrop_coverage, bind_shortcuts};
use crate::design::{AppFonts, ColorTheme};
use crate::settings::{
    AppSettings, DEFAULT_NAVIGATION_HISTORY_LIMIT, FrameRate, PersistedQueueContinuation,
    RepeatMode, ShortcutAction, Shortcuts,
};
use crate::singleflight::SingleFlight;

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

fn mids(tracks: &[Arc<Track>]) -> Vec<&str> {
    tracks.iter().map(|track| track.mid.as_str()).collect()
}

#[gpui::test]
fn test_shortcut_dispatch(cx: &mut TestAppContext) {
    use crate::library::PlaylistListDelegate;
    use ShortcutAction::*;
    use gpui_component::{
        IndexPath,
        button::Button,
        list::{List, ListState},
        menu::DropdownMenu as _,
        tab::{Tab, TabBar},
    };

    struct View {
        focus: FocusHandle,
        input: Entity<InputState>,
        sidebar: Entity<ListState<PlaylistListDelegate>>,
        actions: Vec<ShortcutAction>,
        tab_clicks: usize,
        browsing: bool,
    }

    impl Render for View {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .track_focus(&self.focus)
                .key_context(if self.browsing {
                    "LyruneShortcuts Browsing"
                } else {
                    "LyruneShortcuts"
                })
                .on_action(
                    cx.listener(|this, action: &RunShortcut, _, _| this.actions.push(action.0)),
                )
                .child(
                    TabBar::new("settings-tabs")
                        .underline()
                        .selected_index(0)
                        .child(
                            Tab::new()
                                .label("外观")
                                .debug_selector(|| "appearance-tab".into()),
                        )
                        .on_click(cx.listener(|this, _, _, _| this.tab_clicks += 1)),
                )
                .child(Input::new(&self.input))
                .child(
                    Button::new("playback-menu")
                        .label("播放")
                        .debug_selector(|| "menu-trigger".into())
                        .dropdown_menu(|menu, _, _| {
                            menu.menu("下一首", Box::new(RunShortcut(NextTrack)))
                        }),
                )
                .child(List::new(&self.sidebar))
        }
    }

    let defaults = Shortcuts::default();
    cx.update(|cx| {
        gpui_component::init(cx);
        bind_shortcuts(&defaults, None, cx);
    });
    let (view, cx) = cx.add_window_view(|window, cx| {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        cx.on_focus_lost(window, |this: &mut View, window, cx| {
            this.focus.focus(window, cx)
        })
        .detach();
        View {
            focus,
            input: cx.new(|cx| InputState::new(window, cx)),
            sidebar: cx.new(|cx| {
                let NavigationPage::Playlist { playlist, .. } = playlist(1) else {
                    unreachable!()
                };
                let mut delegate = PlaylistListDelegate::new();
                delegate.set_playlists(vec![playlist]);
                ListState::new(delegate, window, cx).searchable(false)
            }),
            actions: Vec::new(),
            tab_clicks: 0,
            browsing: true,
        }
    });
    let track_keys = if cfg!(target_os = "macos") {
        "cmd-left cmd-right"
    } else {
        "ctrl-left ctrl-right"
    };
    let take_actions = |cx: &mut gpui::VisualTestContext| {
        view.update(cx, |view, _| std::mem::take(&mut view.actions))
    };
    cx.simulate_keystrokes(&format!("alt-left alt-right space left right {track_keys}"));
    let tab = cx.debug_bounds("appearance-tab").unwrap();
    cx.simulate_click(tab.center(), gpui::Modifiers::none());
    cx.simulate_keystrokes("space");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("space").unwrap(),
    });
    assert_eq!(view.read_with(cx, |v, _| v.tab_clicks), 1);
    let sidebar = view.read_with(cx, |view, _| view.sidebar.clone());
    cx.update(|window, cx| sidebar.update(cx, |list, cx| list.focus(window, cx)));
    cx.simulate_keystrokes("space");
    assert_eq!(
        take_actions(cx),
        [
            NavigateBack,
            NavigateForward,
            TogglePlayback,
            SeekBackward,
            SeekForward,
            PreviousTrack,
            NextTrack,
            TogglePlayback,
            TogglePlayback,
        ]
    );

    let mut arrows = defaults.clone();
    arrows.set_binding(TogglePlayback, Some("up".into()));
    cx.update(|_, cx| bind_shortcuts(&arrows, Some(&defaults), cx));
    cx.simulate_keystrokes("up");
    assert_eq!(sidebar.read_with(cx, |list, _| list.selected_index()), None);
    assert_eq!(take_actions(cx), [TogglePlayback]);

    let trigger = cx.debug_bounds("menu-trigger").unwrap();
    cx.simulate_click(trigger.center(), gpui::Modifiers::none());
    cx.simulate_keystrokes("up enter");
    assert_eq!(take_actions(cx), [NextTrack]);

    let input = view.read_with(cx, |view, _| view.input.clone());
    cx.update(|window, cx| input.update(cx, |input, cx| input.focus(window, cx)));
    cx.simulate_keystrokes("up space");
    assert_eq!(input.read_with(cx, |input, _| input.value()), " ");
    assert!(take_actions(cx).is_empty());

    let mut custom = defaults.clone();
    custom.set_binding(NavigateBack, Some("enter".into()));
    custom.set_binding(TogglePlayback, Some("b".into()));
    custom.set_binding(SeekForward, Some("escape".into()));
    cx.update(|_, cx| bind_shortcuts(&custom, Some(&arrows), cx));
    cx.update(|window, cx| sidebar.update(cx, |list, cx| list.focus(window, cx)));
    cx.simulate_keystrokes("up");
    assert_eq!(
        sidebar.read_with(cx, |list, _| list.selected_index()),
        Some(IndexPath::new(0))
    );
    cx.simulate_keystrokes("alt-left space enter escape");
    assert_eq!(take_actions(cx), [NavigateBack, SeekForward]);

    cx.update(|window, cx| input.update(cx, |input, cx| input.focus(window, cx)));
    cx.simulate_keystrokes(&format!("a b {track_keys}"));
    assert_eq!(input.read_with(cx, |input, _| input.value()), " ab");
    cx.update(|window, cx| {
        window.blur(cx);
        view.update(cx, |view, cx| {
            view.browsing = false;
            cx.notify();
        });
    });
    cx.simulate_keystrokes(&format!("enter escape b left {track_keys}"));
    assert_eq!(
        take_actions(cx),
        [TogglePlayback, SeekBackward, PreviousTrack, NextTrack]
    );
}

#[test]
fn test_backdrop_reveal_reaches_time_before_window_controls() {
    let controls = |edge| backdrop_coverage(px(edge), px(18.), px(36.));
    let time = |edge| backdrop_coverage(px(edge), px(573.), px(20.));

    assert_eq!((controls(600.), time(600.)), (0., 0.));
    assert_eq!((controls(583.), time(583.)), (0., 0.5));
    assert_eq!((controls(36.), time(36.)), (0.5, 1.));
    assert_eq!((controls(0.), time(0.)), (1., 1.));
}

#[test]
fn test_home_recommendation_request() {
    let mut home = HomePageState::default();
    let kind = RecommendationKind::Radar;
    let old = home.begin_recommendation(kind);

    // 退出账号、换歌单或搜索选曲都通过清空加载状态使首批推荐失效。
    home.recommendation_loading = None;
    assert!(!home.finish_recommendation(old, kind));

    let current = home.begin_recommendation(kind);
    assert!(!home.finish_recommendation(old, kind));
    assert_eq!(home.recommendation_loading, Some(kind));
    assert!(home.finish_recommendation(current, kind));
    assert_eq!(home.recommendation_loading, None);
}

#[test]
fn test_replace_playback_queue() {
    let queue = |mid: &str| PlaybackQueue {
        playlist_id: UserPlaylistId::Search {
            query: mid.to_owned(),
        },
        tracks: vec![Arc::new(track(mid))],
        modified: false,
        continuation: None,
        shuffle_order: None,
    };
    let mut settings = AppSettings::default();
    settings.shuffle = true;
    settings.repeat_mode = RepeatMode::One;
    let mut playback = PlaybackState::new(None, &settings);
    let first = playback.replace_queue(queue("first"));
    playback.recommendation_loading = true;
    playback.waiting_for_recommendation = true;
    playback.current_track = Some(0);
    playback.position = Duration::from_secs(42);
    let (audio_request, _) = playback.load.start(0, true, Instant::now());

    let replacement = playback.replace_queue(queue("replacement"));
    assert_ne!(replacement, first);
    assert!(!playback.recommendation_loading);
    assert!(!playback.waiting_for_recommendation);
    assert_eq!(
        playback.track().map(|track| track.mid.as_str()),
        Some("replacement")
    );
    // 换队列只结束旧补页/推荐周期；音源失效和停止仍由播放入口按原顺序完成。
    assert!(playback.load.is_current(audio_request));
    let loading = playback.load.track.unwrap();
    assert_eq!(loading.index, 0);
    assert!(loading.autoplay);
    assert_eq!(playback.position, Duration::from_secs(42));
    assert!(playback.shuffle);
    assert_eq!(playback.repeat_mode, RepeatMode::One);
}

#[test]
fn test_playlist_play_requires_audio() {
    let mut state = PlaybackState::new(None, &AppSettings::default());
    let queue = |id| PlaybackQueue {
        playlist_id: UserPlaylistId::Favorite { diss_id: id },
        tracks: vec![Arc::new(track("song"))],
        modified: false,
        continuation: None,
        shuffle_order: None,
    };
    let elapsed = Duration::from_millis(250);
    state.replace_queue(queue(1));
    state.position = Duration::from_secs(42);
    assert_eq!(state.take_played_playlist(Duration::ZERO), None);
    state.replace_queue(queue(2));
    assert_eq!(
        state.take_played_playlist(elapsed),
        Some(UserPlaylistId::Favorite { diss_id: 2 })
    );
    assert_eq!(state.take_played_playlist(elapsed), None);
    state.replace_queue(queue(3));
    state
        .queue
        .as_mut()
        .unwrap()
        .insert_external_track_after_current(None, Arc::new(track("search")));
    assert_eq!(state.take_played_playlist(elapsed), None);
}

#[test]
fn test_playback_snapshot() {
    let mut settings = AppSettings::default();
    settings.playback_quality = Quality::High;
    let mut playback = PlaybackState::new(None, &settings);
    playback.position = Duration::from_micros(123_456);
    assert!(playback.snapshot(123).is_none());
    playback.queue = Some(PlaybackQueue {
        playlist_id: UserPlaylistId::Search {
            query: "saved".to_owned(),
        },
        tracks: vec![Arc::new(track("first")), Arc::new(track("second"))],
        modified: true,
        continuation: Some(PersistedQueueContinuation::Guess),
        shuffle_order: None,
    });
    assert!(playback.snapshot(123).is_none());
    playback.current_track = Some(2);
    assert!(playback.snapshot(123).is_none());
    playback.current_track = Some(1);
    playback.load.start(1, false, Instant::now());

    let snapshot = playback.snapshot(123).expect("valid selected queue track");
    assert_eq!(snapshot.account_id, 123);
    assert_eq!(
        snapshot.playlist_id,
        UserPlaylistId::Search {
            query: "saved".to_owned()
        }
    );
    assert_eq!(snapshot.track_mid, "second");
    assert_eq!(snapshot.position_ms, 123);
    assert_eq!(mids(&snapshot.queue_tracks), vec!["first", "second"]);
    assert!(snapshot.queue_modified);
    assert_eq!(
        snapshot.queue_continuation,
        Some(PersistedQueueContinuation::Guess)
    );
    assert_eq!(playback.position, Duration::from_micros(123_456));
}

#[test]
fn test_shuffle_playback() {
    let mut playback = PlaybackState::new(None, &AppSettings::default());
    playback.replace_queue(PlaybackQueue {
        playlist_id: UserPlaylistId::Liked,
        tracks: ["A", "B", "C", "D"]
            .map(|mid| Arc::new(track(mid)))
            .to_vec(),
        modified: false,
        continuation: None,
        shuffle_order: None,
    });
    playback.current_track = Some(2);
    playback.set_shuffle(true);
    let order = playback
        .queue
        .as_ref()
        .unwrap()
        .shuffle_order
        .clone()
        .unwrap();
    assert_eq!(order[0], 2);
    let mut sorted = order.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, [0, 1, 2, 3]);
    assert_eq!(
        mids(&playback.queue.as_ref().unwrap().tracks),
        ["A", "B", "C", "D"]
    );
    assert_eq!(playback.previous_track(), None);

    for pair in order.windows(2) {
        assert_eq!(playback.next_track(true), Some(pair[1]));
        playback.current_track = Some(pair[1]);
        assert_eq!(playback.previous_track(), Some(pair[0]));
        playback.current_track = playback.previous_track();
        assert_eq!(playback.next_track(false), Some(pair[1]));
        playback.current_track = Some(pair[1]);
    }
    assert_eq!(playback.next_track(true), None);
    assert_eq!(playback.next_track(false), None);
    playback.repeat_mode = RepeatMode::All;
    for &index in &order {
        assert_eq!(playback.next_track(true), Some(index));
        playback.current_track = Some(index);
    }
    playback.current_track = Some(order[0]);
    assert_eq!(playback.previous_track(), order.last().copied());
    playback.repeat_mode = RepeatMode::One;
    assert_eq!(playback.next_track(true), Some(order[0]));
    assert_eq!(playback.next_track(false), Some(order[1]));
    playback.position = Duration::from_secs(3);
    assert_eq!(playback.previous_track(), playback.current_track);
}

#[test]
fn test_shuffle_toggle() {
    let mut playback = PlaybackState::new(None, &AppSettings::default());
    playback.replace_queue(PlaybackQueue {
        playlist_id: UserPlaylistId::Liked,
        tracks: ["A", "B", "C", "D"]
            .map(|mid| Arc::new(track(mid)))
            .to_vec(),
        modified: false,
        continuation: None,
        shuffle_order: None,
    });
    playback.current_track = Some(1);
    playback.position = Duration::from_secs(42);
    let (generation, _) = playback.load.start(1, false, Instant::now());
    playback.set_shuffle(true);
    let order = playback.queue.as_ref().unwrap().shuffle_order.clone();
    playback.set_shuffle(true);
    assert_eq!(playback.queue.as_ref().unwrap().shuffle_order, order);
    playback.set_shuffle(false);
    assert_eq!(playback.next_track(false), Some(2));
    assert!(playback.queue.as_ref().unwrap().shuffle_order.is_none());
    assert_eq!(playback.current_track, Some(1));
    assert_eq!(playback.position, Duration::from_secs(42));
    assert_eq!(playback.load.track.unwrap().index, 1);
    assert!(playback.load.is_current(generation));

    // 手动选曲定位到既有随机顺序；重新开启随机才从当前歌曲重新排列。
    playback.set_shuffle(true);
    playback.current_track = playback.next_track(false);
    playback.set_shuffle(false);
    playback.set_shuffle(true);
    assert_eq!(
        playback
            .queue
            .as_ref()
            .unwrap()
            .shuffle_order
            .as_ref()
            .unwrap()[0],
        playback.current_track.unwrap()
    );
    playback.position = Duration::ZERO;
    assert_eq!(playback.previous_track(), None);
}

#[gpui::test]
fn test_next_at_queue_end(cx: &mut TestAppContext) {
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
            account,
            preferences,
            lyrics,
            None,
            None,
            SingleFlight::default(),
        )
    });

    playback.update(cx, |playback, cx| {
        for shuffle in [false, true] {
            playback.state.shuffle = shuffle;
            playback.state.replace_queue(PlaybackQueue {
                playlist_id: UserPlaylistId::Liked,
                tracks: ["A", "B"].map(|mid| Arc::new(track(mid))).to_vec(),
                modified: false,
                continuation: None,
                shuffle_order: shuffle.then(|| vec![1, 0]),
            });
            let last = if shuffle { 0 } else { 1 };
            playback.state.current_track = Some(last);
            for loading in [false, true] {
                let generation = if loading {
                    playback.state.load.start(last, true, Instant::now()).0
                } else {
                    playback.state.load.invalidate()
                };
                playback.state.started = !loading;
                playback.state.position = Duration::from_secs(42);

                playback.play_next(false, cx);

                assert_eq!(playback.state.current_track, Some(last));
                assert_eq!(playback.state.position, Duration::from_secs(180));
                assert!(!playback.state.started);
                assert!(!playback.state.is_advancing());
                assert!(playback.state.load.track.is_none());
                assert!(!playback.state.load.is_current(generation));
            }
        }
    });
}

#[test]
fn test_shuffle_recommendations() {
    for continuation in [
        PersistedQueueContinuation::Radar {
            next_page: 2,
            has_more: true,
        },
        PersistedQueueContinuation::Radar {
            next_page: 2,
            has_more: false,
        },
        PersistedQueueContinuation::Guess,
    ] {
        let mut playback = PlaybackState::new(None, &AppSettings::default());
        playback.replace_queue(PlaybackQueue {
            playlist_id: UserPlaylistId::Recommendation {
                kind: RecommendationKind::Radar,
            },
            tracks: ["A", "B"].map(|mid| Arc::new(track(mid))).to_vec(),
            modified: false,
            continuation: Some(continuation),
            shuffle_order: None,
        });
        playback.current_track = Some(0);
        playback.set_shuffle(true);
        assert!(playback.queue.as_ref().unwrap().shuffle_order.is_none());
        assert_eq!(playback.next_track(true), Some(1));
        playback.current_track = Some(1);
        assert_eq!(playback.previous_track(), Some(0));
        assert_eq!(playback.next_track(true), None);
        playback.repeat_mode = RepeatMode::All;
        assert_eq!(
            playback.next_track(true),
            (!continuation.can_load_more()).then_some(0)
        );
    }
}

#[test]
fn test_shuffle_short_queue() {
    let mut playback = PlaybackState::new(None, &AppSettings::default());
    playback.replace_queue(PlaybackQueue {
        playlist_id: UserPlaylistId::Liked,
        tracks: Vec::new(),
        modified: false,
        continuation: None,
        shuffle_order: None,
    });
    playback.set_shuffle(true);
    assert_eq!(playback.next_track(true), None);
    assert_eq!(playback.previous_track(), None);
    playback
        .queue
        .as_mut()
        .unwrap()
        .append_tracks([Arc::new(track("A"))], None);
    playback.current_track = Some(0);
    assert_eq!(playback.next_track(true), None);
    assert_eq!(playback.previous_track(), None);
    playback.repeat_mode = RepeatMode::All;
    assert_eq!(playback.next_track(true), Some(0));
    assert_eq!(playback.previous_track(), Some(0));
}

#[test]
fn test_shuffle_insertion() {
    for (current, inserted, expected) in [
        (0, "E", vec!["C", "A", "E", "D", "B"]),
        (0, "D", vec!["C", "A", "D", "B"]),
        (2, "A", vec!["C", "A", "D", "B"]),
        (0, "A", vec!["C", "A", "D", "B"]),
    ] {
        let mut queue = PlaybackQueue {
            playlist_id: UserPlaylistId::Liked,
            tracks: ["A", "B", "C", "D"]
                .map(|mid| Arc::new(track(mid)))
                .to_vec(),
            modified: false,
            continuation: None,
            shuffle_order: Some(vec![2, 0, 3, 1]),
        };
        let index =
            queue.insert_external_track_after_current(Some(current), Arc::new(track(inserted)));
        assert_eq!(queue.tracks[index].mid, inserted);
        let actual = queue
            .shuffle_order
            .as_ref()
            .unwrap()
            .iter()
            .map(|&index| queue.tracks[index].mid.as_str())
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
        assert_eq!(actual.len(), queue.tracks.len());
    }
}

#[test]
fn test_shuffle_restore() {
    let mut settings = AppSettings::default();
    settings.shuffle = true;
    let mut playback = PlaybackState::new(None, &settings);
    playback.replace_queue(PlaybackQueue {
        playlist_id: UserPlaylistId::Liked,
        tracks: ["A", "B", "C", "D"]
            .map(|mid| Arc::new(track(mid)))
            .to_vec(),
        modified: false,
        continuation: None,
        shuffle_order: Some(vec![2, 0, 3, 1]),
    });
    playback.current_track = Some(3);
    playback.position = Duration::from_millis(1234);
    let snapshot = playback.snapshot(123).unwrap();
    let serialized = serde_json::to_string(&snapshot).unwrap();
    let mut restored = PlaybackState::new(None, &settings);
    let (index, resume_at) = restored
        .restore_queue(serde_json::from_str(&serialized).unwrap())
        .unwrap();
    restored.current_track = Some(index);
    assert_eq!(resume_at, Duration::from_millis(1234));
    assert_eq!(restored.track().unwrap().mid, "D");
    assert_eq!(restored.next_track(true), playback.next_track(true));
    assert_eq!(restored.previous_track(), playback.previous_track());
    assert_eq!(
        restored.queue.as_ref().unwrap().shuffle_order,
        Some(vec![2, 0, 3, 1])
    );

    let mut legacy = serde_json::to_value(&snapshot).unwrap();
    legacy
        .as_object_mut()
        .unwrap()
        .remove("queue_shuffle_order");
    restored
        .restore_queue(serde_json::from_value(legacy).unwrap())
        .unwrap();
    assert_eq!(restored.previous_track(), None);
    assert_eq!(
        restored
            .queue
            .as_ref()
            .unwrap()
            .shuffle_order
            .as_ref()
            .unwrap()[0],
        3
    );

    for order in [vec![0, 1, 2], vec![0, 0, 2, 3], vec![0, 1, 2, 4]] {
        let mut invalid = snapshot.clone();
        invalid.queue_shuffle_order = Some(order);
        restored.restore_queue(invalid).unwrap();
        let mut indices = restored
            .queue
            .as_ref()
            .unwrap()
            .shuffle_order
            .clone()
            .unwrap();
        assert_eq!(indices[0], index);
        indices.sort_unstable();
        assert_eq!(indices, [0, 1, 2, 3]);
    }

    settings.shuffle = false;
    let mut sequential = PlaybackState::new(None, &settings);
    let (index, _) = sequential.restore_queue(snapshot).unwrap();
    sequential.current_track = Some(index);
    assert!(sequential.queue.as_ref().unwrap().shuffle_order.is_none());
    assert_eq!(sequential.previous_track(), Some(2));
    assert_eq!(sequential.next_track(true), None);
}

#[test]
fn playback_load_preserves_intent_until_cleared() {
    for autoplay in [true, false] {
        let mut load = PlaybackLoad::default();
        let (original, _) = load.start(2, autoplay, Instant::now());

        // 同一首歌在加载中切换音质，索引未变也必须拒绝旧结果。
        let old_request = load.cancel.clone();
        let replacement = load.invalidate();
        assert!(old_request.is_cancelled());
        assert!(!load.cancel.is_cancelled());
        assert!(!load.is_current(original));
        assert!(load.is_current(replacement));
        let loading = load.track.unwrap();
        assert_eq!(loading.index, 2);
        assert_eq!(loading.autoplay, autoplay);

        load.clear();
        assert!(load.track.is_none());
        assert!(!load.is_current(original));
        assert!(load.is_current(replacement));
    }
}

#[test]
fn playback_load_rejects_requests_across_restarts() {
    let mut load = PlaybackLoad::default();
    let (original, _) = load.start(0, true, Instant::now());

    // 停止或退出先使请求失效，之后清理；下一次开始不能复用旧版本。
    load.invalidate();
    load.clear();
    assert!(!load.is_current(original));

    let (restarted, _) = load.start(0, false, Instant::now());
    assert!(!load.is_current(original));
    assert!(load.is_current(restarted));
    assert!(!load.track.unwrap().autoplay);
}

#[test]
fn test_audio_waits_for_current_track_presentation() {
    use tokio::sync::oneshot::error::TryRecvError;

    let mut load = PlaybackLoad::default();
    let (old, mut superseded) = load.start(0, true, Instant::now());
    assert_eq!(superseded.try_recv(), Err(TryRecvError::Empty));

    let (current, mut prepared) = load.start(1, true, Instant::now());
    assert_eq!(superseded.try_recv(), Err(TryRecvError::Closed));
    assert!(!load.is_current(old));
    load.present(old);
    assert_eq!(prepared.try_recv(), Err(TryRecvError::Empty));

    load.present(current);
    assert_eq!(prepared.try_recv(), Ok(()));
    assert!(load.is_current(current));
}

#[test]
fn horizontal_lyric_scroll_starts_at_the_anchor_and_stops_at_the_end() {
    assert_eq!(
        lyric_horizontal_scroll_offset(px(500.), px(600.), px(500.)),
        px(0.)
    );
    assert_eq!(
        lyric_horizontal_scroll_offset(px(1000.), px(600.), px(250.)),
        px(0.)
    );
    assert_eq!(
        lyric_horizontal_scroll_offset(px(1000.), px(600.), px(300.)),
        px(48.)
    );
    assert_eq!(
        lyric_horizontal_scroll_offset(px(1000.), px(600.), px(1000.)),
        px(400.)
    );
}

#[test]
fn lyric_row_fades_with_visible_height() {
    assert_eq!(lyric_visibility_opacity(0.1), 0.);
    assert_eq!(lyric_visibility_opacity(0.2), 0.);
    assert!((lyric_visibility_opacity(0.3) - 0.5).abs() < 1e-6);
    assert_eq!(lyric_visibility_opacity(0.4), 1.);
    assert_eq!(lyric_visibility_opacity(1.), 1.);
}

#[test]
fn lyric_frame_intervals_preserve_the_fastest_animation_requirement() {
    assert_eq!(
        combined_lyric_frame_interval(FrameRate::Fps30, FrameRate::Fps60),
        FrameRate::Fps60.frame_interval()
    );
    assert_eq!(
        combined_lyric_frame_interval(FrameRate::Display, FrameRate::Fps60),
        None
    );
    assert_eq!(
        combined_lyric_frame_interval(FrameRate::Fps30, FrameRate::Display),
        None
    );
}

#[test]
fn limited_frames_follow_one_stable_deadline() {
    let now = Instant::now();
    let interval = FrameRate::Fps30.frame_interval().unwrap();
    let mut next_frame = None;

    assert!(!frame_is_due(now, FrameRate::Fps30, &mut next_frame));
    assert_eq!(next_frame, Some(now + interval));
    assert!(!frame_is_due(
        now + Duration::from_millis(10),
        FrameRate::Fps30,
        &mut next_frame
    ));
    assert!(frame_is_due(
        now + interval,
        FrameRate::Fps30,
        &mut next_frame
    ));
    assert!(frame_is_due(
        now + interval,
        FrameRate::Display,
        &mut next_frame
    ));
    assert_eq!(next_frame, None);
}

#[test]
fn untimed_qrc_tail_extends_to_the_next_line() {
    let timing = (Duration::from_millis(100), Duration::from_millis(600));

    assert_eq!(
        adjacent_lyric_timing(
            Some(timing),
            None,
            Duration::ZERO,
            Duration::from_millis(900)
        ),
        (Duration::from_millis(600), Duration::from_millis(900))
    );
}

#[test]
fn untimed_qrc_text_between_words_uses_the_timing_gap() {
    let previous = (Duration::from_millis(100), Duration::from_millis(600));
    let next = (Duration::from_millis(900), Duration::from_millis(1_200));

    assert_eq!(
        adjacent_lyric_timing(
            Some(previous),
            Some(next),
            Duration::ZERO,
            Duration::from_millis(1_500)
        ),
        (Duration::from_millis(600), Duration::from_millis(900))
    );
}

#[test]
fn prefers_qrc_word_timing_and_preserves_lyric_parentheses() {
    let lyrics = parse_lyrics(
        r#"<?xml version="1.0" encoding="utf-8"?>
<QrcInfos><LyricInfo LyricCount="1"><Lyric_1 LyricType="1" LyricContent="[1000,700]青(1000,300)い(1300,150)空（そら）(1450,250)&#10;[2000,500]次(2000,500)"/></LyricInfo></QrcInfos>"#,
        Some("[00:01.000]蓝色天空\n[00:02.000]下一句"),
        None,
    );

    assert_eq!(lyrics.lines.len(), 2);
    assert_eq!(lyrics.lines[0].start, Duration::from_secs(1));
    assert_eq!(lyrics.lines[0].text, "青い空（そら）");
    assert_eq!(lyrics.lines[0].words.len(), 3);
    let progress = |index: usize, ms| {
        let word = &lyrics.lines[0].words[index];
        lyric_highlight_progress(word.start, word.end, Duration::from_millis(ms))
    };
    assert_eq!(progress(0, 999), 0.);
    assert!((progress(0, 1_100) - 1. / 3.).abs() < f32::EPSILON);
    assert_eq!(progress(2, 1_700), 1.);
    assert_eq!(lyrics.lines[0].translation.as_deref(), Some("蓝色天空"));
    assert_eq!(lyrics.active_index(Duration::from_millis(1_999)), Some(0));
    assert_eq!(lyrics.active_index(Duration::from_secs(2)), Some(1));
}

fn home() -> NavigationPage {
    NavigationPage::Home {
        scroll_offset: px(0.),
    }
}

fn playlist(diss_id: u64) -> NavigationPage {
    playlist_at_scroll_row(diss_id, 0)
}

fn playlist_at_scroll_row(diss_id: u64, scroll_row: usize) -> NavigationPage {
    playlist_at_scroll_position(diss_id, scroll_row, px(0.))
}

fn playlist_at_scroll_position(
    diss_id: u64,
    scroll_row: usize,
    offset_y: Pixels,
) -> NavigationPage {
    NavigationPage::Playlist {
        playlist: UserPlaylist {
            id: UserPlaylistId::Favorite { diss_id },
            title: format!("playlist-{diss_id}"),
            cover_url: None,
            description: String::new(),
            owner: String::new(),
            owner_avatar_url: None,
            track_count: 0,
        },
        scroll_position: PlaylistScrollPosition {
            row: scroll_row,
            offset_y,
        },
        resource: None,
    }
}

#[test]
fn test_page_resource_lifetime() {
    let mut cache = PageResourceCache::default();
    let search = cache.search(7, "same query");
    assert!(Arc::ptr_eq(&search, &cache.search(7, "same query")));
    assert!(!Arc::ptr_eq(&search, &cache.search(8, "same query")));
    let artist = cache.artist(7, "artist");
    assert!(Arc::ptr_eq(&artist, &cache.artist(7, "artist")));
    assert!(!Arc::ptr_eq(&artist, &cache.artist(8, "artist")));
    let weak = Arc::downgrade(&search);
    drop(search);
    cache.prune();
    assert!(weak.upgrade().is_none());
    assert!(Arc::ptr_eq(&artist, &cache.artist(7, "artist")));

    let NavigationPage::Playlist { playlist, .. } = playlist(1) else {
        unreachable!();
    };
    let stale = cache.playlist(7, playlist.clone(), false, PlaylistCachePolicy::Fresh);
    assert!(Arc::ptr_eq(
        &stale,
        &cache.playlist(7, playlist.clone(), false, PlaylistCachePolicy::AllowStale)
    ));
    let fresh = cache.playlist(7, playlist.clone(), false, PlaylistCachePolicy::Fresh);
    assert!(!Arc::ptr_eq(&stale, &fresh));
    fresh.lock().unwrap().fetched_at_secs = super::unix_timestamp_secs();
    assert!(Arc::ptr_eq(
        &fresh,
        &cache.playlist(7, playlist.clone(), false, PlaylistCachePolicy::Fresh)
    ));
    let forced = cache.playlist(7, playlist.clone(), true, PlaylistCachePolicy::AllowStale);
    assert!(!Arc::ptr_eq(&fresh, &forced));
    assert!(Arc::ptr_eq(
        &forced,
        &cache.cached_playlist(7, &playlist.id).unwrap()
    ));
    assert!(cache.cached_playlist(8, &playlist.id).is_none());
    // 更新索引不会清空历史页仍持有的旧资源。
    assert_eq!(fresh.lock().unwrap().playlist.id, playlist.id);
    let weak = Arc::downgrade(&forced);
    drop(forced);
    cache.prune();
    assert!(weak.upgrade().is_none());
    assert!(cache.cached_playlist(7, &playlist.id).is_none());
}

#[test]
fn new_navigation_after_back_clears_the_forward_branch() {
    let first = playlist(1);
    let second = playlist(2);
    let home = home();
    let mut history = NavigationHistory::default();

    history.record(Some(first.clone()), &home);
    let back = history.go_back(Some(home.clone())).unwrap();
    assert!(back.same_destination(&first));

    let forward = history.go_forward(Some(first.clone())).unwrap();
    assert!(forward.same_destination(&home));

    let back = history.go_back(Some(home)).unwrap();
    assert!(back.same_destination(&first));
    history.record(Some(first), &second);

    assert!(history.forward.is_empty());
    let back = history.go_back(Some(second)).unwrap();
    assert!(back.same_destination(&playlist(1)));
}

#[test]
fn new_navigation_can_claim_a_forward_resource_before_clearing_it() {
    let NavigationPage::Playlist { playlist, .. } = playlist(1) else {
        unreachable!();
    };
    let resource = Arc::new(std::sync::Mutex::new(PlaylistResource::empty(
        playlist.clone(),
    )));
    let weak = Arc::downgrade(&resource);
    let mut history = NavigationHistory {
        limit: DEFAULT_NAVIGATION_HISTORY_LIMIT,
        back: Vec::new(),
        forward: vec![NavigationPage::Playlist {
            playlist: playlist.clone(),
            scroll_position: PlaylistScrollPosition::top(),
            resource: Some(resource),
        }],
    };

    let claimed = weak.upgrade().expect("forward resource remains available");
    let target = NavigationPage::Playlist {
        playlist,
        scroll_position: PlaylistScrollPosition::top(),
        resource: Some(claimed),
    };
    history.record(Some(home()), &target);

    assert!(history.forward.is_empty());
    assert!(weak.upgrade().is_some());
}

#[test]
fn navigation_history_keeps_at_most_ten_pages_including_the_current_page() {
    let mut history = NavigationHistory::default();
    let mut current = home();
    for diss_id in 1..=DEFAULT_NAVIGATION_HISTORY_LIMIT as u64 + 2 {
        let target = playlist(diss_id);
        history.record(Some(current), &target);
        current = target;
    }

    assert_eq!(history.back.len() + 1, DEFAULT_NAVIGATION_HISTORY_LIMIT);
    assert!(history.back[0].same_destination(&playlist(3)));
}

#[test]
fn shrinking_navigation_history_limit_evicts_the_oldest_pages_immediately() {
    let mut history = NavigationHistory::new(4);
    let mut current = home();
    for diss_id in 1..=3 {
        let target = playlist(diss_id);
        history.record(Some(current), &target);
        current = target;
    }

    history.set_limit(2);

    assert_eq!(history.back.len() + history.forward.len() + 1, 2);
    assert!(history.back[0].same_destination(&playlist(2)));
}

#[test]
fn evicting_history_releases_its_shared_page_resource() {
    let resource = Arc::new(std::sync::Mutex::new(SearchResource::default()));
    let weak = Arc::downgrade(&resource);
    let mut current = NavigationPage::Search {
        query: "resource lifetime".to_owned(),
        category: SearchCategory::Songs,
        visible_counts: SearchVisibleCounts::default(),
        scroll_offsets: [px(0.); 4],
        resource: Some(resource.clone()),
    };
    drop(resource);

    let mut history = NavigationHistory::default();
    for diss_id in 1..=DEFAULT_NAVIGATION_HISTORY_LIMIT as u64 {
        let target = playlist(diss_id);
        history.record(Some(current), &target);
        current = target;
    }

    assert!(weak.upgrade().is_none());
}

#[test]
fn playlist_history_keeps_its_exact_scroll_position() {
    let playlist = playlist_at_scroll_position(1, 37, px(-18.));
    let mut history = NavigationHistory::default();

    history.record(Some(playlist), &home());
    let restored = history
        .go_back(Some(home()))
        .expect("playlist history entry");

    let NavigationPage::Playlist {
        scroll_position, ..
    } = restored
    else {
        panic!("restored playlist history entry");
    };
    assert_eq!(scroll_position.row, 37);
    assert_eq!(scroll_position.offset_y, px(-18.));
}

#[test]
fn playlist_scroll_waits_until_the_requested_row_is_loaded() {
    assert_eq!(resolved_playlist_scroll_row(120, 100, true), None);
    assert_eq!(resolved_playlist_scroll_row(120, 200, true), Some(120));
    assert_eq!(resolved_playlist_scroll_row(250, 200, false), Some(199));
}

#[test]
fn shared_playlist_ignores_a_late_duplicate_page() {
    let NavigationPage::Playlist { playlist, .. } = playlist(1) else {
        unreachable!();
    };
    let mut resource = PlaylistResource::empty(playlist.clone());
    resource.apply_page(
        playlist.clone(),
        vec![Arc::new(track("first"))],
        true,
        20,
        0,
    );
    resource.apply_page(
        playlist.clone(),
        vec![Arc::new(track("second"))],
        true,
        40,
        20,
    );
    resource.apply_page(playlist, vec![Arc::new(track("duplicate"))], false, 40, 20);

    assert_eq!(mids(&resource.tracks), ["first", "second"]);
    assert!(resource.has_more);
    assert_eq!(resource.next_offset, 40);
}

#[test]
fn test_chart_cover_preserved() {
    let mut playlist = UserPlaylist::liked();
    playlist.id = UserPlaylistId::Chart {
        top_id: 5,
        period: "2025_50".into(),
    };
    playlist.cover_url = Some("https://example.com/chart.jpg".into());
    let mut resource = PlaylistResource::empty(playlist.clone());
    playlist.cover_url = Some("https://example.com/2025_50.jpg".into());
    playlist.track_count = 2;

    for offset in 0..2 {
        resource.apply_page(
            playlist.clone(),
            vec![Arc::new(track(&offset.to_string()))],
            offset == 0,
            offset + 1,
            offset,
        );
        assert_eq!(
            resource.playlist.cover_url.as_deref(),
            Some("https://example.com/chart.jpg")
        );
    }
    assert_eq!(resource.playlist.id, playlist.id);
    assert_eq!(resource.playlist.track_count, 2);
    assert_eq!(mids(&resource.tracks), ["0", "1"]);
}

#[test]
fn playback_time_uses_compact_player_formatting() {
    assert_eq!(format_playback_time(Duration::from_secs(137)), "2:17");
    assert_eq!(format_playback_time(Duration::from_secs(3_661)), "1:01:01");
}

#[test]
fn playlist_title_length_accounts_for_wide_characters() {
    assert!(!playlist_title_is_long("123456789012345678901234"));
    assert!(playlist_title_is_long("1234567890123456789012345"));
    assert!(!playlist_title_is_long("一二三四五六七八九十一二"));
    assert!(playlist_title_is_long("一二三四五六七八九十一二三"));
}

#[test]
fn search_history_keeps_the_active_category_without_splitting_one_query() {
    let visible_counts = SearchVisibleCounts {
        albums: 60,
        ..Default::default()
    };
    let songs = NavigationPage::Search {
        query: "周杰伦".to_owned(),
        category: SearchCategory::Songs,
        visible_counts: SearchVisibleCounts::default(),
        scroll_offsets: [px(0.); 4],
        resource: None,
    };
    let albums = NavigationPage::Search {
        query: "周杰伦".to_owned(),
        category: SearchCategory::Albums,
        visible_counts,
        scroll_offsets: [px(-120.), px(-360.), px(-720.), px(-180.)],
        resource: None,
    };
    assert!(songs.same_destination(&albums));

    let target = playlist(42);
    let mut history = NavigationHistory::default();
    history.record(Some(albums.clone()), &target);
    let restored = history.go_back(Some(target)).expect("search history entry");
    assert!(matches!(
        restored,
        NavigationPage::Search {
            query,
            category: SearchCategory::Albums,
            visible_counts,
            scroll_offsets,
            ..
        } if query == "周杰伦"
            && visible_counts.albums == 60
            && scroll_offsets == [px(-120.), px(-360.), px(-720.), px(-180.)]
    ));
}

#[test]
fn search_history_keeps_scroll_offsets_between_queries() {
    let previous = NavigationPage::Search {
        query: "milet".to_owned(),
        category: SearchCategory::Playlists,
        visible_counts: SearchVisibleCounts::default(),
        scroll_offsets: [px(-128.), px(-480.), px(-256.), px(-64.)],
        resource: None,
    };
    let next = NavigationPage::Search {
        query: "许嵩".to_owned(),
        category: SearchCategory::Songs,
        visible_counts: SearchVisibleCounts::default(),
        scroll_offsets: [px(0.); 4],
        resource: None,
    };
    let mut history = NavigationHistory::default();
    history.record(Some(previous), &next);
    let restored = history.go_back(Some(next)).expect("previous search");
    assert!(matches!(
        &restored,
        NavigationPage::Search { category: SearchCategory::Playlists, scroll_offsets, .. }
            if *scroll_offsets == [px(-128.), px(-480.), px(-256.), px(-64.)]
    ));
    let restored = history.go_forward(Some(restored)).expect("new search");
    assert!(matches!(
        restored,
        NavigationPage::Search { query, scroll_offsets, .. }
            if query == "许嵩" && scroll_offsets == [px(0.); 4]
    ));
}

#[test]
fn search_results_survive_paging_errors() {
    let mut resource = SearchResource {
        loading: true,
        ..Default::default()
    };
    resource.apply_results(Err(anyhow::anyhow!("offline")));
    assert!(!resource.loading && resource.results.is_none());
    assert_eq!(resource.error.as_deref(), Some("搜索失败：offline"));

    resource.loading = true;
    resource.apply_results(Ok(SearchResults {
        songs: SearchPage {
            items: vec![track("A")],
            has_more: true,
            next_offset: 1,
        },
        artists: SearchPage {
            items: vec![],
            has_more: false,
            next_offset: 0,
        },
        albums: SearchPage {
            items: vec![],
            has_more: true,
            next_offset: 0,
        },
        playlists: SearchPage {
            items: vec![],
            has_more: false,
            next_offset: 0,
        },
    }));
    assert!(!resource.loading && resource.error.is_none());

    resource.loading_more[SearchCategory::Songs.index()] = true;
    resource.loading_more[SearchCategory::Albums.index()] = true;
    resource.apply_more_results(
        SearchCategory::Albums,
        Err(anyhow::anyhow!("timeout").context("albums")),
    );
    assert!(!resource.loading_more[SearchCategory::Albums.index()]);
    assert!(resource.loading_more[SearchCategory::Songs.index()]);

    resource.apply_more_results(
        SearchCategory::Songs,
        Ok(SearchMoreResults::Songs(SearchPage {
            items: vec![track("B")],
            has_more: false,
            next_offset: 7,
        })),
    );
    let results = resource.results.as_ref().unwrap();
    assert_eq!(mids(&results.songs.items), ["A", "B"]);
    assert_eq!(results.songs.next_offset, 7);
    assert!(!results.songs.has_more);
    assert!(results.albums.items.is_empty() && results.albums.has_more);
    assert!(!resource.loading_more[SearchCategory::Songs.index()]);
    assert_eq!(
        resource.error.as_deref(),
        Some("继续加载搜索结果失败：albums: timeout")
    );
}

#[test]
fn artist_results_keep_independent_pages() {
    let album = SearchAlbum {
        mid: "album".to_owned(),
        title: "album".to_owned(),
        cover_url: None,
        artist: String::new(),
    };
    let first_page = PlaylistPage {
        playlist: UserPlaylist::liked(),
        tracks: vec![track("A")],
        total: 3,
        has_more: true,
        next_offset: 4,
    };
    let mut resource = ArtistResource {
        songs_loading: true,
        albums_loading: true,
        ..Default::default()
    };
    resource.apply_songs(Ok(first_page.clone()));
    assert!(!resource.songs_loading && resource.albums_loading);
    resource.apply_albums(
        0,
        Ok(SearchPage {
            items: vec![album.clone()],
            has_more: true,
            next_offset: 1,
        }),
    );
    assert!(!resource.albums_loading);

    resource.songs_loading = true;
    resource.albums_loading_more = true;
    resource.apply_songs(Err(anyhow::anyhow!("offline").context("songs")));
    let songs = resource.songs.as_ref().unwrap();
    assert_eq!(mids(&songs.items), ["A"]);
    assert_eq!(songs.next_offset, 4);
    assert!(songs.has_more);
    assert_eq!(resource.track_count, 3);
    assert!(!resource.songs_loading && resource.albums_loading_more);

    resource.apply_albums(
        1,
        Ok(SearchPage {
            items: vec![album],
            has_more: false,
            next_offset: 9,
        }),
    );
    let albums = resource.albums.as_ref().unwrap();
    assert_eq!(albums.items.len(), 2);
    assert_eq!(albums.next_offset, 9);
    assert!(!albums.has_more && !resource.albums_loading_more);
    assert_eq!(
        resource.song_error.as_deref(),
        Some("加载艺人歌曲失败：songs: offline")
    );

    resource.songs_loading = true;
    resource.song_error = None;
    resource.apply_songs(Ok(PlaylistPage {
        tracks: vec![track("B")],
        total: 6,
        has_more: false,
        next_offset: 9,
        ..first_page.clone()
    }));
    let songs = resource.songs.as_ref().unwrap();
    assert_eq!(mids(&songs.items), ["B"]);
    assert_eq!(songs.next_offset, 9);
    assert!(!songs.has_more && !resource.songs_loading);
    assert_eq!(resource.track_count, 6);

    resource.apply_songs(Ok(first_page));
    assert_eq!(mids(&resource.songs.as_ref().unwrap().items), ["A"]);
    assert_eq!(resource.albums.as_ref().unwrap().items.len(), 2);
}

#[test]
fn search_categories_follow_the_product_order() {
    assert_eq!(
        SearchCategory::ALL.map(SearchCategory::label),
        ["单曲", "歌单", "专辑", "艺人"]
    );
}

#[test]
fn queue_playback_markers_follow_page_order() {
    let queue = PlaybackQueue {
        playlist_id: UserPlaylistId::Liked,
        tracks: vec![Arc::new(track("A")), Arc::new(track("B"))],
        modified: false,
        continuation: None,
        shuffle_order: None,
    };
    let reordered = vec![Arc::new(track("B")), Arc::new(track("A"))];
    assert_eq!(
        queue.playback_indices_in(&reordered, Some(0), Some(1)),
        (Some(1), Some(0))
    );

    let another_page = vec![Arc::new(track("C")), Arc::new(track("B"))];
    assert_eq!(
        queue.playback_indices_in(&another_page, Some(0), Some(1)),
        (None, Some(1))
    );
}

#[test]
fn queue_append_preserves_order_and_existing_tracks() {
    let mut queue = PlaybackQueue {
        playlist_id: UserPlaylistId::Liked,
        tracks: vec![Arc::new(track("A")), Arc::new(track("B"))],
        modified: false,
        continuation: None,
        shuffle_order: Some(vec![1, 0]),
    };
    let mut duplicate = track("B");
    duplicate.title = "different metadata".to_owned();
    let mut repeated_new = track("C");
    repeated_new.title = "later duplicate".to_owned();

    let first_added = queue.append_tracks(
        [
            Arc::new(duplicate),
            Arc::new(track("C")),
            Arc::new(repeated_new),
            Arc::new(track("D")),
        ],
        Some(1),
    );

    assert_eq!(first_added, Some(2));
    assert_eq!(mids(&queue.tracks), ["A", "B", "C", "D"]);
    assert_eq!(queue.tracks[1].title, "B");
    assert_eq!(queue.tracks[2].title, "C");
    let order = queue.shuffle_order.as_ref().unwrap().clone();
    // 当前歌曲及之前已播的部分不变，新增歌曲与未播部分混合洗牌。
    assert_eq!(order[0], 1);
    let mut unplayed = order[1..].to_vec();
    unplayed.sort_unstable();
    assert_eq!(unplayed, [0, 2, 3]);
    assert_eq!(
        canonical_queue_track_index(&queue, &UserPlaylistId::Liked, &queue.tracks, "D"),
        Some(3)
    );

    // 重复批次没有续播起点，也不能改变已有歌曲的顺序。
    assert_eq!(queue.append_tracks([Arc::new(track("C"))], Some(1)), None);
    assert_eq!(queue.append_tracks([], Some(1)), None);
    assert_eq!(mids(&queue.tracks), ["A", "B", "C", "D"]);
    assert_eq!(queue.shuffle_order.as_ref().unwrap(), &order);
}

#[test]
fn search_insertion_prevents_reusing_the_source_playlist_queue() {
    let playlist_id = UserPlaylistId::Liked;
    let mut queue = PlaybackQueue {
        playlist_id: playlist_id.clone(),
        tracks: vec![Arc::new(track("A")), Arc::new(track("B"))],
        modified: false,
        continuation: None,
        shuffle_order: None,
    };

    let inserted = queue.insert_external_track_after_current(Some(0), Arc::new(track("search")));

    assert_eq!(inserted, 1);
    assert_eq!(mids(&queue.tracks), ["A", "search", "B"]);
    assert!(queue.modified);
    let moved = queue.insert_external_track_after_current(Some(1), Arc::new(track("A")));
    assert_eq!(moved, 1);
    assert_eq!(mids(&queue.tracks), ["search", "A", "B"]);
    assert_eq!(
        canonical_queue_track_index(&queue, &playlist_id, &queue.tracks, "B"),
        None
    );
}

#[test]
fn test_daily_queue_refresh() {
    let queue = PlaybackQueue {
        playlist_id: UserPlaylistId::Daily,
        tracks: vec![Arc::new(track("A")), Arc::new(track("B"))],
        modified: false,
        continuation: None,
        shuffle_order: None,
    };
    assert_eq!(
        canonical_queue_track_index(&queue, &UserPlaylistId::Daily, &queue.tracks, "B"),
        Some(1)
    );
    let today = vec![Arc::new(track("B")), Arc::new(track("C"))];
    assert_eq!(
        canonical_queue_track_index(&queue, &UserPlaylistId::Daily, &today, "B"),
        None
    );
}
