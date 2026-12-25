//! 用户歌单、分页浏览与喜欢状态。页面资源和播放队列可共享分页请求，但各自保存状态。

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, IndexPath, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    table::DataTable,
    tooltip::Tooltip,
    v_flex,
};
use lyrune_api::{
    CredentialSession, PlaylistPage, ProtocolClient, SearchArtist, Track, UserPlaylist,
    UserPlaylistId, UserProfile,
};
use lyrune_audio::AudioPlayer;

use super::browser::BrowserView;
use super::navigation::{
    MainContent, NavigationPage, PlaylistCachePolicy, PlaylistScrollPosition,
    SharedPlaylistResource, lock_resource, resolved_playlist_scroll_row, share_items,
    update_liked_playlist_resource,
};
use super::navigation_view::LibraryAction;
use super::{
    LIBRARY_CACHE_TTL, PAGE_SIZE, detail_page_header, page_horizontal_padding, unix_timestamp_secs,
};
use crate::http::cached_image_source;
use crate::icons::{MediaIcon, media_icon};
use crate::library::{FavoriteTarget, PinAction, playlist_cover};
use crate::runtime::RUNTIME;
use crate::settings::PersistedLibraryView;
use crate::singleflight::SingleFlight;

pub(super) fn playlist_title_is_long(title: &str) -> bool {
    title
        .chars()
        .map(|character| if character.is_ascii() { 1 } else { 2 })
        .sum::<usize>()
        > 24
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct PlaylistPageKey {
    pub(super) account_id: u64,
    pub(super) playlist_id: UserPlaylistId,
    pub(super) offset: u64,
}

// 页面补页和播放队列补全会请求同一页；账号、歌单、offset 共同确定 SingleFlight 身份。
pub(super) async fn request_playlist_page(
    requests: SingleFlight<PlaylistPageKey, PlaylistPage>,
    client: ProtocolClient,
    credential: CredentialSession,
    playlist: UserPlaylist,
    offset: u64,
    force: bool,
) -> anyhow::Result<PlaylistPage> {
    let account_id = credential
        .snapshot()
        .context("QQ 音乐登录凭据已注销")?
        .music_id;
    let key = PlaylistPageKey {
        account_id,
        playlist_id: playlist.id.clone(),
        offset,
    };
    requests
        .run(key, force, move || async move {
            tokio::time::timeout(
                Duration::from_secs(30),
                client.playlist_page(&credential, &playlist, offset, PAGE_SIZE),
            )
            .await
            .context("QQ 音乐歌单分页请求等待超过 30 秒")?
        })
        .await
}

#[derive(Default)]
pub(super) struct PlaylistPageState {
    pub(super) selected_index: Option<usize>,
    pub(super) selected: Option<UserPlaylist>,
    pub(super) resource: Option<SharedPlaylistResource>,
    pub(super) pending_scroll_position: Option<PlaylistScrollPosition>,
    pub(super) force_refresh: bool,
}

impl BrowserView {
    pub(super) fn load_library(&mut self, force_refresh: bool, cx: &mut Context<Self>) {
        let Some(credential) = self.account.read(cx).credential.clone() else {
            return;
        };
        let Some(account_id) = credential.snapshot().map(|credential| credential.music_id) else {
            return;
        };
        self.playlist_list.update(cx, |list, cx| {
            list.delegate_mut().preferences = self
                .preferences
                .read(cx)
                .settings
                .library_preferences
                .get(&account_id)
                .cloned()
                .unwrap_or_default();
        });
        App::notify(cx, self.sidebar_view.entity_id());
        if !force_refresh
            && let Some((profile, playlists)) = self.library_cache.fresh_directory(
                account_id,
                unix_timestamp_secs(),
                LIBRARY_CACHE_TTL,
            )
        {
            self.library_loading = false;
            self.apply_library(account_id, profile, playlists, false, cx);
            self.account
                .update(cx, |account, cx| account.validate_cached_credential(cx));
            return;
        }
        let Some(client) = self.protocol_client.clone() else {
            self.notify_error("QQ 音乐客户端不可用", cx);
            cx.notify();
            return;
        };
        self.library_generation = self.library_generation.wrapping_add(1);
        let generation = self.library_generation;
        self.library_loading = true;
        cx.notify();
        let task = RUNTIME.spawn(async move {
            tokio::time::timeout(Duration::from_secs(30), async {
                tokio::try_join!(
                    client.user_profile(&credential),
                    client.user_playlists(&credential)
                )
            })
            .await
            .context("QQ 音乐用户资料和歌单请求等待超过 30 秒")?
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = task.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.library_generation != generation {
                    return;
                }
                this.library_loading = false;
                match result {
                    Ok((profile, playlists)) => {
                        this.library_cache.replace_directory(
                            account_id,
                            profile.clone(),
                            playlists.clone(),
                            unix_timestamp_secs(),
                        );
                        this.apply_library(account_id, profile, playlists, force_refresh, cx);
                    }
                    Err(error) => {
                        this.notify_error(format!("加载 QQ 音乐资料失败：{error:#}"), cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn apply_library(
        &mut self,
        account_id: u64,
        profile: UserProfile,
        playlists: Vec<UserPlaylist>,
        force_refresh: bool,
        cx: &mut Context<Self>,
    ) {
        self.account.update(cx, |account, cx| {
            account.profile = Some(profile);
            cx.notify();
        });
        let count = playlists.len();
        let viewed_index = self
            .preferences
            .read(cx)
            .settings
            .last_library_view
            .as_ref()
            .filter(|view| view.account_id == account_id)
            .and_then(|view| {
                playlists
                    .iter()
                    .position(|playlist| playlist.id == view.playlist_id)
            });
        let playback_restore = self
            .playback
            .read(cx)
            .state
            .pending_restore
            .clone()
            .filter(|restore| restore.account_id == account_id);
        if self.playback.read(cx).state.pending_restore.is_some() && playback_restore.is_none() {
            self.playback
                .update(cx, |playback, cx| playback.clear_persisted_playback(cx));
        }
        self.playlist_list.update(cx, |list, cx| {
            list.delegate_mut().set_playlists(playlists);
            cx.notify();
        });
        self.load_albums_and_artists(cx);
        if count > 0 && self.main_content == MainContent::Playlist {
            self.select_playlist_with_refresh(
                viewed_index.unwrap_or(0),
                force_refresh,
                false,
                None,
                cx,
            );
        } else if count == 0 {
            cx.notify();
        }
        if let Some(restore) = playback_restore {
            self.playback.update(cx, |playback, cx| {
                playback.restore_playback_queue(restore, cx)
            });
        }
    }

    fn load_albums_and_artists(&self, cx: &mut Context<Self>) {
        let Some(credential) = self.account.read(cx).credential.clone() else {
            return;
        };
        let Some(client) = self.protocol_client.clone() else {
            return;
        };
        let generation = self.library_generation;
        let task = RUNTIME.spawn(async move {
            let timeout = Duration::from_secs(30);
            tokio::join!(
                tokio::time::timeout(timeout, client.favorite_albums(&credential)),
                tokio::time::timeout(timeout, client.followed_artists(&credential)),
            )
        });
        cx.spawn(async move |this, cx| {
            let Ok((albums, artists)) = task.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.library_generation != generation {
                    return;
                }
                let albums = albums
                    .context("收藏专辑请求等待超过 30 秒")
                    .and_then(|result| result);
                let artists = artists
                    .context("关注歌手请求等待超过 30 秒")
                    .and_then(|result| result);
                if let Err(error) = &albums {
                    this.notify_error(format!("加载收藏的专辑失败：{error:#}"), cx);
                }
                if let Err(error) = &artists {
                    this.notify_error(format!("加载关注的歌手失败：{error:#}"), cx);
                }
                this.playlist_list.update(cx, |list, cx| {
                    if let Ok(albums) = albums {
                        list.delegate_mut().set_favorite_albums(albums);
                    }
                    if let Ok(artists) = artists {
                        list.delegate_mut().set_followed_artists(artists);
                    }
                    cx.notify();
                });
                let _ = this
                    .window_handle
                    .update(cx, |_, window, cx| this.sync_playlist_selection(window, cx));
                if matches!(
                    this.current_library_id(),
                    Some(UserPlaylistId::Artist { .. } | UserPlaylistId::Album { .. })
                ) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn handle_library_action(
        &mut self,
        action: &LibraryAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let LibraryAction::Select(index) = action {
            self.select_playlist(*index, window, cx);
            return;
        }
        if let LibraryAction::Sort(sort) = action
            && self.playlist_list.read(cx).delegate().preferences.sort == *sort
        {
            return;
        }
        self.playlist_list.update(cx, |list, cx| {
            let delegate = list.delegate_mut();
            match action {
                LibraryAction::Filter(filter) => delegate.set_filter(*filter),
                LibraryAction::Sort(sort) => delegate.apply_sort(*sort),
                LibraryAction::Pin(action) => delegate.apply_pin(action),
                LibraryAction::Query(query) => delegate.set_query(query),
                LibraryAction::Select(_) => unreachable!(),
            }
            if !matches!(action, LibraryAction::Pin(PinAction::Move { .. })) {
                list.scroll_to_item(IndexPath::new(0), ScrollStrategy::Top, window, cx);
            }
        });
        if matches!(action, LibraryAction::Sort(_) | LibraryAction::Pin(_)) {
            self.save_library_preferences(cx);
        }
        if !matches!(action, LibraryAction::Query(_)) {
            App::notify(cx, self.sidebar_view.entity_id());
        }
        self.sync_playlist_selection(window, cx);
    }

    fn save_library_preferences(&self, cx: &mut App) {
        if let Some(account_id) = self.account.read(cx).id() {
            self.preferences.update(cx, |preferences, cx| {
                let settings = &self.playlist_list.read(cx).delegate().preferences;
                preferences
                    .settings
                    .library_preferences
                    .insert(account_id, settings.clone());
                preferences.save();
            });
        }
    }

    pub(super) fn record_library_play(&self, id: &UserPlaylistId, cx: &mut App) {
        if self
            .playlist_list
            .update(cx, |list, _| list.delegate_mut().record_play(id))
        {
            self.save_library_preferences(cx);
        }
    }

    pub(super) fn select_playlist(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(UserPlaylist {
            id: UserPlaylistId::Artist { mid },
            title,
            cover_url,
            ..
        }) = self.playlist_list.read(cx).delegate().playlist(index)
        {
            let artist = SearchArtist {
                mid: mid.clone(),
                name: title.clone(),
                cover_url: cover_url.clone(),
            };
            self.open_search_artist(artist, window, cx);
            return;
        }
        self.select_playlist_with_refresh(index, false, true, Some(window), cx);
        self.sync_playlist_selection(window, cx);
    }

    fn select_playlist_with_refresh(
        &mut self,
        index: usize,
        force_refresh: bool,
        record_navigation: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let playlist = self
            .playlist_list
            .read(cx)
            .delegate()
            .playlist(index)
            .cloned();
        let Some(playlist) = playlist else {
            return;
        };

        if let Some(account_id) = self.account.read(cx).id() {
            let view = PersistedLibraryView {
                account_id,
                playlist_id: playlist.id.clone(),
            };
            self.preferences.update(cx, |preferences, _| {
                if preferences.settings.last_library_view.as_ref() != Some(&view) {
                    preferences.settings.last_library_view = Some(view);
                    preferences.save();
                }
            });
        }

        let resource = self.page_resource_cache.playlist(
            self.account.read(cx).id().unwrap_or(0),
            playlist.clone(),
            force_refresh,
            PlaylistCachePolicy::Fresh,
        );
        if record_navigation {
            let target = NavigationPage::Playlist {
                playlist: playlist.clone(),
                scroll_position: PlaylistScrollPosition::top(),
                resource: Some(resource.clone()),
            };
            let current = self.current_navigation_page(cx);
            if let Some(window) = window {
                self.record_navigation(current, &target, window, cx);
            } else {
                self.navigation_history.record(current, &target);
            }
        }
        self.open_playlist(
            playlist,
            Some(index),
            force_refresh,
            PlaylistCachePolicy::Fresh,
            PlaylistScrollPosition::top(),
            Some(resource),
            cx,
        );
    }

    pub(super) fn open_home_playlist(
        &mut self,
        playlist: UserPlaylist,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let force_refresh = playlist.id == UserPlaylistId::Daily;
        let resource = self.page_resource_cache.playlist(
            self.account.read(cx).id().unwrap_or(0),
            playlist.clone(),
            force_refresh,
            PlaylistCachePolicy::Fresh,
        );
        let target = NavigationPage::Playlist {
            playlist: playlist.clone(),
            scroll_position: PlaylistScrollPosition::top(),
            resource: Some(resource.clone()),
        };
        let current = self.current_navigation_page(cx);
        self.record_navigation(current, &target, window, cx);
        self.open_playlist(
            playlist,
            None,
            force_refresh,
            PlaylistCachePolicy::Fresh,
            PlaylistScrollPosition::top(),
            Some(resource),
            cx,
        );
        self.sync_playlist_selection(window, cx);
    }

    pub(super) fn restore_pending_playlist_scroll(&mut self, cx: &mut Context<Self>) {
        let Some(position) = self.playlist.pending_scroll_position else {
            return;
        };
        let target_row = {
            let table = self.track_table.read(cx);
            resolved_playlist_scroll_row(
                position.row,
                table.delegate().tracks().len(),
                table.delegate().has_more(),
            )
        };
        // 历史位置可能超出当前已加载页，等补页完成后再恢复，避免提前钳制到末行。
        let Some(target_row) = target_row else {
            return;
        };
        self.playlist.pending_scroll_position = None;
        self.track_table.update(cx, |table, cx| {
            if target_row == position.row {
                let scroll_state = &mut *table.vertical_scroll_handle.0.borrow_mut();
                scroll_state.deferred_scroll_to_item = None;
                let current_offset = scroll_state.base_handle.offset();
                scroll_state
                    .base_handle
                    .set_offset(point(current_offset.x, position.offset_y));
            } else {
                table.scroll_to_row(target_row, cx);
            }
            cx.notify();
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_playlist(
        &mut self,
        playlist: UserPlaylist,
        selected_index: Option<usize>,
        force_refresh: bool,
        cache_policy: PlaylistCachePolicy,
        scroll_position: PlaylistScrollPosition,
        resource: Option<SharedPlaylistResource>,
        cx: &mut Context<Self>,
    ) {
        self.main_content = MainContent::Playlist;
        self.search.resource = None;
        self.artist.resource = None;

        self.playlist.force_refresh = force_refresh;
        self.playlist.selected_index = selected_index;
        self.playlist.pending_scroll_position = Some(scroll_position);
        if let Some(index) = selected_index {
            self.playlist_list.update(cx, |list, cx| {
                list.delegate_mut().set_selected(index);
                cx.notify();
            });
        }
        self.track_table.update(cx, |table, cx| {
            table.clear_selection(cx);
            table.delegate_mut().reset(&playlist.id);
            table.refresh(cx);
            cx.notify();
        });
        let resource = resource.unwrap_or_else(|| {
            self.page_resource_cache.playlist(
                self.account.read(cx).id().unwrap_or(0),
                playlist.clone(),
                force_refresh,
                cache_policy,
            )
        });
        let (playlist, tracks, has_more, loading, loaded) = {
            let mut state = lock_resource(&resource);
            if matches!(playlist.id, UserPlaylistId::Chart { .. }) {
                state.playlist.cover_url = playlist.cover_url;
            }
            (
                state.playlist.clone(),
                state.tracks.clone(),
                state.has_more,
                state.loading,
                state.fetched_at_secs != 0,
            )
        };
        self.playlist.resource = Some(resource);
        self.playlist.selected = Some(playlist.clone());
        if let Some(index) = self.playlist.selected_index {
            self.playlist_list.update(cx, |list, cx| {
                list.delegate_mut().update_playlist(index, playlist.clone());
                cx.notify();
            });
        }
        self.track_table.update(cx, |table, cx| {
            table.delegate_mut().set_tracks(tracks, has_more, loading);
            cx.notify();
        });
        self.restore_pending_playlist_scroll(cx);
        self.sync_table_playback_state(cx);
        cx.notify();
        self.page_resource_cache.prune();
        if !loaded || self.playlist.pending_scroll_position.is_some() {
            self.load_playlist_page(cx);
        }
    }

    pub(super) fn load_playlist_page(&mut self, cx: &mut Context<Self>) {
        let Some(credential) = self.account.read(cx).credential.clone() else {
            return;
        };
        let Some(resource) = self.playlist.resource.clone() else {
            return;
        };
        let Some(client) = self.protocol_client.clone() else {
            self.notify_error("QQ 音乐客户端不可用", cx);
            cx.notify();
            return;
        };

        let (playlist, offset) = {
            let mut state = lock_resource(&resource);
            if state.loading || !state.has_more {
                return;
            }
            state.loading = true;
            (state.playlist.clone(), state.next_offset)
        };
        let force_refresh = offset == 0 && self.playlist.force_refresh;
        self.playlist.force_refresh = false;
        let requests = self.playlist_page_requests.clone();
        self.track_table.update(cx, |table, cx| {
            table.delegate_mut().set_loading(true);
            cx.notify();
        });

        let task = RUNTIME.spawn(request_playlist_page(
            requests,
            client,
            credential,
            playlist,
            offset,
            force_refresh,
        ));

        cx.spawn(async move |this, cx| {
            let Ok(result) = task.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let active = this
                    .playlist
                    .resource
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &resource));
                let displayed = this.track_table.read(cx).delegate().tracks().len();
                let mut state = lock_resource(&resource);
                state.loading = false;
                let append = offset != 0 && state.tracks.len() == displayed;
                let error = match result {
                    Ok(page) => {
                        state.apply_page(
                            page.playlist,
                            share_items(page.tracks),
                            page.has_more,
                            page.next_offset,
                            offset,
                        );
                        None
                    }
                    Err(error) => Some(format!("加载歌单失败：{error:#}")),
                };
                let snapshot = active.then(|| {
                    let start = if append { displayed } else { 0 };
                    (
                        state.playlist.clone(),
                        state.tracks[start..].to_vec(),
                        state.has_more,
                    )
                });
                drop(state);
                if let Some((playlist, tracks, has_more)) = snapshot {
                    this.playlist.selected = Some(playlist.clone());
                    if let Some(index) = this.playlist.selected_index {
                        let reordered = this.playlist_list.update(cx, |list, cx| {
                            let reordered = list.delegate_mut().update_playlist(index, playlist);
                            cx.notify();
                            reordered
                        });
                        if reordered {
                            let _ = this.window_handle.update(cx, |_, window, cx| {
                                this.sync_playlist_selection(window, cx)
                            });
                        }
                    }
                    this.track_table.update(cx, |table, cx| {
                        if append {
                            table.delegate_mut().append_tracks(tracks, has_more);
                        } else {
                            table.delegate_mut().set_tracks(tracks, has_more, false);
                        }
                        cx.notify();
                    });
                    if let Some(error) = error {
                        this.notify_error(error, cx);
                    }
                    this.restore_pending_playlist_scroll(cx);
                    if this.playlist.pending_scroll_position.is_some() {
                        this.load_playlist_page(cx);
                    }
                    this.sync_table_playback_state(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn select_track(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let (tracks, has_more) = {
            let table = self.track_table.read(cx);
            (
                table.delegate().tracks().to_vec(),
                table.delegate().has_more(),
            )
        };
        let Some(playlist) = self.playlist.selected.clone() else {
            return;
        };
        self.select_playlist_track(playlist, tracks, has_more, index, cx);
    }

    pub(super) fn sync_table_playback_state(&mut self, cx: &mut Context<Self>) {
        let playback = &self.playback.read(cx).state;
        let (playing, loading) =
            playback.playback_indices_in(self.track_table.read(cx).delegate().tracks());
        let playback_active = playback
            .audio
            .as_deref()
            .is_some_and(AudioPlayer::is_playing);
        self.track_table.update(cx, |table, cx| {
            if table
                .delegate_mut()
                .set_playback_state(playing, loading, playback_active)
            {
                cx.notify();
            }
        });
    }

    fn current_library_id(&self) -> Option<UserPlaylistId> {
        match self.main_content {
            MainContent::Playlist => self.playlist.selected.as_ref().map(|item| item.id.clone()),
            MainContent::Artist => {
                self.artist
                    .selected
                    .as_ref()
                    .map(|artist| UserPlaylistId::Artist {
                        mid: artist.mid.clone(),
                    })
            }
            _ => None,
        }
    }

    pub(super) fn sync_playlist_selection(&self, window: &mut Window, cx: &mut App) {
        let id = self.current_library_id();
        self.playlist_list.update(cx, |list, cx| {
            let path = id
                .as_ref()
                .and_then(|id| list.delegate().library_index(id))
                .and_then(|index| list.delegate().index_path(index));
            list.set_selected_index(path, window, cx);
        });
    }

    pub(super) fn favorite_button(
        &self,
        id: &UserPlaylistId,
        cx: &mut Context<Self>,
    ) -> Option<Button> {
        let (target, favorite) = self.playlist_list.read(cx).delegate().favorite_state(id)?;
        let theme = cx.theme();
        let loading = self.pending_playlist_favorites.contains(&target);
        let action = target.action(!favorite);
        let icon = if favorite {
            IconName::Check
        } else {
            IconName::Plus
        };
        let button = Button::new("favorite-playlist")
            .outline()
            .rounded(px(999.))
            .h(px(36.))
            .p_0()
            .bg(theme.transparent)
            .border_color(theme.secondary_foreground.opacity(0.55))
            .accessibility_label(target.action(true))
            .toggled(favorite)
            .loading(loading)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_playlist_favorite(cx)));

        Some(match target {
            FavoriteTarget::Artist(_) => {
                let button = button.w(rems(6.5));
                if loading {
                    button
                } else if favorite {
                    button
                        .icon(Icon::new(icon).text_color(theme.primary))
                        .label("关注中")
                        .tooltip(action)
                } else {
                    button.icon(icon).label(action)
                }
            }
            FavoriteTarget::Playlist(_) | FavoriteTarget::Album(_) => button
                .large()
                .w(px(36.))
                .icon(icon)
                .tooltip(action)
                .when(favorite, |button| {
                    button.primary().border_color(theme.primary)
                }),
        })
    }

    fn toggle_playlist_favorite(&mut self, cx: &mut Context<Self>) {
        let selected = match self.main_content {
            MainContent::Artist => self
                .artist
                .selected
                .clone()
                .map(SearchArtist::into_playlist),
            MainContent::Playlist => self.playlist.selected.clone(),
            _ => None,
        };
        let Some(playlist) = selected else {
            return;
        };
        let Some((target, was_favorite)) = self
            .playlist_list
            .read(cx)
            .delegate()
            .favorite_state(&playlist.id)
        else {
            return;
        };
        let Some(credential) = self.account.read(cx).credential.clone() else {
            return;
        };
        let Some(account_id) = self.account.read(cx).id() else {
            return;
        };
        let Some(client) = self.protocol_client.clone() else {
            self.notify_error("QQ 音乐客户端不可用", cx);
            return;
        };
        if !self.pending_playlist_favorites.insert(target.clone()) {
            return;
        }
        cx.notify();

        let favorite = !was_favorite;
        let generation = self.library_generation;
        let request_target = target.clone();
        let task = RUNTIME.spawn(async move {
            match request_target {
                FavoriteTarget::Playlist(diss_id) => {
                    client
                        .set_playlist_favorite(&credential, diss_id, favorite)
                        .await
                }
                FavoriteTarget::Album(mid) => {
                    client.set_album_favorite(&credential, &mid, favorite).await
                }
                FavoriteTarget::Artist(mid) => {
                    client
                        .set_artist_followed(&credential, &mid, favorite)
                        .await
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .context("更新音乐库任务失败")
                .and_then(|result| result);
            let _ = this.update(cx, |this, cx| {
                if this.library_generation != generation
                    || this.account.read(cx).id() != Some(account_id)
                {
                    return;
                }
                this.pending_playlist_favorites.remove(&target);
                match result {
                    Ok(()) => this.apply_playlist_favorite(account_id, playlist, favorite, cx),
                    Err(error) => {
                        let action = target.action(favorite);
                        this.notify_error(
                            format!("{action}“{}”失败：{error:#}", playlist.title),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn apply_playlist_favorite(
        &mut self,
        account_id: u64,
        playlist: UserPlaylist,
        favorite: bool,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            playlist.id,
            UserPlaylistId::Favorite { .. } | UserPlaylistId::Recommended { .. }
        ) {
            self.library_cache.invalidate_directory(account_id);
        }
        let current = self.current_library_id();
        self.playlist.selected_index = self.playlist_list.update(cx, |list, cx| {
            let delegate = list.delegate_mut();
            delegate.set_playlist_favorite(playlist, favorite);
            cx.notify();
            current
                .as_ref()
                .filter(|_| self.main_content == MainContent::Playlist)
                .and_then(|id| delegate.position(id))
        });
        self.save_library_preferences(cx);
        let _ = self.window_handle.update(cx, |_, window, cx| {
            self.sync_playlist_selection(window, cx);
        });
    }

    pub(super) fn ensure_track_like_state(&mut self, mid: String, cx: &mut Context<Self>) {
        if self.liked_tracks.contains_key(&mid) || self.liked_state_loading.contains(&mid) {
            return;
        }
        let Some(credential) = self.account.read(cx).credential.clone() else {
            return;
        };
        let Some(account_id) = credential.snapshot().map(|credential| credential.music_id) else {
            return;
        };
        let liked = self
            .page_resource_cache
            .cached_playlist(account_id, &UserPlaylistId::Liked)
            .and_then(|resource| {
                let state = lock_resource(&resource);
                if !state.is_fresh(unix_timestamp_secs()) || state.fetched_at_secs == 0 {
                    None
                } else if state.tracks.iter().any(|track| track.mid == mid) {
                    Some(true)
                } else if state.has_more {
                    None
                } else {
                    Some(false)
                }
            });
        if let Some(liked) = liked {
            self.liked_tracks.insert(mid, liked);
            cx.notify();
            return;
        }
        let Some(client) = self.protocol_client.clone() else {
            return;
        };
        self.liked_state_loading.insert(mid.clone());
        let request_mid = mid.clone();
        let task =
            RUNTIME.spawn(async move { client.track_liked(&credential, &request_mid).await });

        cx.spawn(async move |this, cx| {
            let Ok(result) = task.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.account.read(cx).id() != Some(account_id) {
                    return;
                }
                this.liked_state_loading.remove(&mid);
                match result {
                    Ok(liked) => {
                        this.liked_tracks.entry(mid).or_insert(liked);
                    }
                    Err(error) => {
                        if this
                            .playback
                            .read(cx)
                            .state
                            .track()
                            .is_some_and(|track| track.mid == mid)
                        {
                            this.notify_error(format!("读取当前歌曲的喜欢状态失败：{error:#}"), cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn toggle_current_track_liked(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.playback.read(cx).state.track().cloned() else {
            return;
        };
        let Some(liked) = self.liked_tracks.get(&track.mid).copied() else {
            self.ensure_track_like_state(track.mid.clone(), cx);
            return;
        };
        self.set_track_liked(track, !liked, cx);
    }

    pub(super) fn unlike_track(&mut self, track: Track, cx: &mut Context<Self>) {
        if self.liked_toggle_loading.contains(&track.mid) {
            return;
        }
        self.liked_tracks.insert(track.mid.clone(), true);
        self.set_track_liked(track, false, cx);
    }

    fn set_track_liked(&mut self, track: Track, liked: bool, cx: &mut Context<Self>) {
        let mid = track.mid.clone();
        if self.liked_toggle_loading.contains(&mid) {
            return;
        }
        let Some(credential) = self.account.read(cx).credential.clone() else {
            return;
        };
        let Some(account_id) = credential.snapshot().map(|credential| credential.music_id) else {
            return;
        };
        let Some(client) = self.protocol_client.clone() else {
            self.notify_error("QQ 音乐客户端不可用", cx);
            cx.notify();
            return;
        };
        if track.song_id.is_none() {
            self.notify_error(
                format!("歌曲“{}”缺少数字 ID，暂时无法修改喜欢状态", track.title),
                cx,
            );
            cx.notify();
            return;
        }
        let previous = self.liked_tracks.insert(mid.clone(), liked);
        self.liked_toggle_loading.insert(mid.clone());
        cx.notify();

        let request_track = track.clone();
        let task = RUNTIME.spawn(async move {
            client
                .set_track_liked(&credential, &request_track, liked)
                .await
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = task.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.liked_toggle_loading.remove(&mid);
                if this.account.read(cx).id().is_none_or(|id| id != account_id) {
                    return;
                }
                match result {
                    Ok(()) => {
                        this.apply_track_liked(account_id, track.clone(), liked, cx);
                    }
                    Err(error) => {
                        if this.liked_tracks.get(&mid) == Some(&liked) {
                            if let Some(previous) = previous {
                                this.liked_tracks.insert(mid.clone(), previous);
                            } else {
                                this.liked_tracks.remove(&mid);
                            }
                        }
                        this.notify_error(
                            format!(
                                "{}失败：{error:#}",
                                if liked {
                                    "喜欢歌曲"
                                } else {
                                    "取消喜欢"
                                }
                            ),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_track_liked(
        &mut self,
        account_id: u64,
        track: Track,
        liked: bool,
        cx: &mut Context<Self>,
    ) {
        self.library_cache
            .update_liked_track_count(account_id, liked);
        self.playlist_list.update(cx, |list, cx| {
            list.delegate_mut().update_liked_track_count(liked);
            cx.notify();
        });
        let cached_resource = self
            .page_resource_cache
            .cached_playlist(account_id, &UserPlaylistId::Liked);
        let active_resource = self.playlist.resource.as_ref().and_then(|resource| {
            (lock_resource(resource).playlist.id == UserPlaylistId::Liked).then(|| resource.clone())
        });
        // 喜欢歌单可能同时被当前页和多条历史记录持有；逐个更新，并按 Arc 身份去重。
        let mut resources = self
            .navigation_history
            .playlist_resources(&UserPlaylistId::Liked);
        for resource in active_resource.iter().chain(cached_resource.iter()) {
            if !resources
                .iter()
                .any(|current| Arc::ptr_eq(current, resource))
            {
                resources.push(resource.clone());
            }
        }
        let mut active_snapshot = None;
        for resource in resources {
            let snapshot = update_liked_playlist_resource(&resource, &track, liked);
            if active_resource
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &resource))
            {
                active_snapshot = snapshot;
            }
        }
        let Some((playlist, tracks, has_more)) = active_snapshot else {
            return;
        };
        self.playlist.selected = Some(playlist);
        self.track_table.update(cx, |table, cx| {
            table.delegate_mut().set_tracks(tracks, has_more, false);
            table.clear_selection(cx);
            cx.notify();
        });
        self.sync_table_playback_state(cx);
    }

    fn render_playlist_header(
        &mut self,
        compact: bool,
        narrow: bool,
        scale_factor: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let Some(playlist) = self.playlist.selected.clone() else {
            return div()
                .h(px(220.))
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.muted_foreground)
                .child("从左侧选择一个歌单")
                .into_any_element();
        };
        let cover_size = if narrow {
            px(112.)
        } else if compact {
            px(142.)
        } else {
            px(176.)
        };
        let cover = div()
            .rounded(px(18.))
            .shadow_md()
            .when(playlist.id == UserPlaylistId::Daily, |cover| {
                cover.bg(theme.background)
            })
            .child(playlist_cover(
                &playlist,
                cover_size,
                px(18.),
                scale_factor,
                cx,
            ));
        let owned_by_profile = matches!(
            &playlist.id,
            UserPlaylistId::Liked | UserPlaylistId::Created { .. }
        );
        let owner = (!playlist.owner.is_empty())
            .then(|| playlist.owner.clone())
            .or_else(|| {
                if owned_by_profile {
                    self.account
                        .read(cx)
                        .profile
                        .as_ref()
                        .map(|profile| profile.nickname.clone())
                } else {
                    None
                }
            });
        let owner_avatar_url = playlist.owner_avatar_url.clone().or_else(|| {
            owned_by_profile
                .then(|| self.account.read(cx).profile.as_ref()?.avatar_url.clone())
                .flatten()
        });
        let owner_identity = owner.zip(owner_avatar_url);
        let has_tracks = !self.track_table.read(cx).delegate().tracks().is_empty();
        let favorite_button = self.favorite_button(&playlist.id, cx);
        let title_size = if playlist_title_is_long(&playlist.title) {
            if narrow {
                px(22.)
            } else if compact {
                px(28.)
            } else {
                px(36.)
            }
        } else if narrow {
            px(28.)
        } else if compact {
            px(34.)
        } else {
            px(44.)
        };
        let title_line_height = if narrow {
            px(36.)
        } else if compact {
            px(44.)
        } else {
            px(56.)
        };
        let chart_period = matches!(playlist.id, UserPlaylistId::Chart { .. })
            .then(|| self.render_chart_period(&playlist, cx));
        let has_metadata = owner_identity.is_some() || chart_period.is_some();
        let title = SharedString::from(playlist.title);
        let text = StyledText::new(title.clone());
        let layout = text.layout().clone();
        let title = InteractiveText::new("playlist-title", text).tooltip(move |_, window, cx| {
            (layout.text() != title.as_str()).then(|| {
                Tooltip::new(title.clone())
                    .max_w(px(400.))
                    .build(window, cx)
            })
        });
        detail_page_header(compact, narrow)
            .child(
                h_flex()
                    .w_full()
                    .items_end()
                    .gap(if narrow {
                        px(16.)
                    } else if compact {
                        px(20.)
                    } else {
                        px(28.)
                    })
                    .child(cover)
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .gap_2()
                            .child(
                                h_flex().child(
                                    div()
                                        .px_2()
                                        .py_1()
                                        .rounded(px(999.))
                                        .bg(theme.muted)
                                        .text_xs()
                                        .font_medium()
                                        .text_color(theme.muted_foreground)
                                        .child(match &playlist.id {
                                            UserPlaylistId::Artist { .. } => "歌手",
                                            UserPlaylistId::Album { .. } => "专辑",
                                            UserPlaylistId::Chart { .. } => "排行榜",
                                            _ => "歌单",
                                        }),
                                ),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .w_full()
                                    .h(title_line_height)
                                    .truncate()
                                    .text_size(title_size)
                                    .line_height(title_line_height)
                                    .font_semibold()
                                    .child(title),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_2()
                                    .text_sm()
                                    .font_medium()
                                    .when_some(owner_identity, |this, (owner, url)| {
                                        this.child(
                                            img(cached_image_source(url, px(18.), scale_factor))
                                                .size(px(18.))
                                                .flex_shrink_0()
                                                .rounded(px(999.)),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .max_w(if narrow { px(120.) } else { px(200.) })
                                                .truncate()
                                                .child(owner),
                                        )
                                    })
                                    .when_some(chart_period, |metadata, period| {
                                        metadata.child(period)
                                    })
                                    .child(
                                        div()
                                            .font_normal()
                                            .text_color(theme.secondary_foreground)
                                            .child(format!(
                                                "{}{} 首歌曲",
                                                if has_metadata { "· " } else { "" },
                                                playlist.track_count
                                            )),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .pt_2()
                                    .gap_3()
                                    .child(
                                        Button::new("play-all")
                                            .primary()
                                            .rounded(px(999.))
                                            .h(px(44.))
                                            .min_w(px(44.))
                                            .px_4()
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .text_color(theme.primary_foreground)
                                                    .child(media_icon(
                                                        MediaIcon::Play,
                                                        self.preferences
                                                            .read(cx)
                                                            .color_theme
                                                            .palette()
                                                            .primary_foreground,
                                                        px(17.),
                                                    ))
                                                    .child("播放全部"),
                                            )
                                            .when(!has_tracks, |button| {
                                                button.bg(theme.button_primary)
                                            })
                                            .disabled(!has_tracks)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.select_track(None, cx)
                                            })),
                                    )
                                    .children(favorite_button),
                            ),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_playlist_content(
        &mut self,
        compact: bool,
        narrow: bool,
        scale_factor: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let header = if let Some(playlist) = self.playlist.selected.as_ref()
            && matches!(playlist.id, UserPlaylistId::Artist { .. })
        {
            div()
                .px(page_horizontal_padding(narrow))
                .child(self.render_artist_collection_header(
                    Some(&playlist.title),
                    playlist.cover_url.clone(),
                    "歌曲",
                    scale_factor,
                    cx,
                ))
                .into_any_element()
        } else {
            self.render_playlist_header(compact, narrow, scale_factor, cx)
        };
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(theme.background)
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px(page_horizontal_padding(narrow))
                    .pb_4()
                    .child(
                        div()
                            .size_full()
                            .overflow_hidden()
                            .bg(theme.background)
                            .child(
                                DataTable::new(&self.track_table)
                                    .bordered(false)
                                    .stripe(false)
                                    .header_row_height(px(36.))
                                    .with_size(px(64.)),
                            ),
                    ),
            )
            .into_any_element()
    }
}
