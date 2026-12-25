use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Context, EventEmitter, Font, Image, ImageFormat,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Pixels, Point, Render,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, TextAlign, Window, div,
    img, linear_color_stop, linear_gradient, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    ActiveTheme as _, IndexPath, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    list::{ListDelegate, ListItem, ListState},
    menu::{ContextMenuExt as _, PopupMenuItem},
    scroll::Scrollbar,
    spinner::Spinner,
    table::{Column, TableDelegate, TableState},
    v_flex,
};
use hashbrown::HashMap;
use lyrune_api::{SearchAlbum, SearchArtist, Track, UserPlaylist, UserPlaylistId};
use tokio::sync::mpsc;

use crate::design::{TEXT_BASE, TEXT_SM, TEXT_XS, text_scale};
use crate::http::cached_image_source;
use crate::icons::{MediaIcon, media_icon_hsla};
use crate::settings::{LibraryPreferences, LibrarySort};

#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
pub enum TrackTableEvent {
    Artist(SearchArtist),
    Album(SearchAlbum),
    Unlike(Track),
    Playlist(UserPlaylist),
}

pub enum SearchCard {
    Artist(Arc<SearchArtist>),
    Album(Arc<SearchAlbum>),
    Playlist(Arc<UserPlaylist>),
}

pub const CARD_GRID_GAP: Pixels = px(16.);
pub const TRACK_COVER_SIZE: Pixels = px(44.);

pub fn card_grid_columns(available_width: Pixels, compact: bool) -> usize {
    let min_card_width = if compact { px(148.) } else { px(164.) };
    let columns = (available_width + CARD_GRID_GAP) / (min_card_width + CARD_GRID_GAP);
    (columns.floor() as usize).max(1)
}

pub fn card_width_for_columns(available_width: Pixels, columns: usize) -> Pixels {
    (available_width - CARD_GRID_GAP * (columns - 1) as f32) / columns as f32
}

pub struct SearchCardGridDelegate {
    cards: Vec<SearchCard>,
    columns: usize,
    card_width: Pixels,
    card_height: Pixels,
    cover_size: Pixels,
    scale_factor: f32,
    has_more: bool,
    loading_more: bool,
    event_sender: mpsc::UnboundedSender<TrackTableEvent>,
    load_more_sender: mpsc::Sender<()>,
}

impl SearchCardGridDelegate {
    pub fn new(
        event_sender: mpsc::UnboundedSender<TrackTableEvent>,
        load_more_sender: mpsc::Sender<()>,
    ) -> Self {
        Self {
            cards: Vec::new(),
            columns: 1,
            card_width: px(0.),
            card_height: px(0.),
            cover_size: px(0.),
            scale_factor: 1.,
            has_more: false,
            loading_more: false,
            event_sender,
            load_more_sender,
        }
    }

    pub fn set_cards(
        &mut self,
        cards: Option<Vec<SearchCard>>,
        available_width: Pixels,
        caption_height: Pixels,
        has_more: bool,
        loading_more: bool,
        window: &Window,
    ) -> bool {
        let compact = window.viewport_size().width < px(1120.);
        let columns = card_grid_columns(available_width, compact);
        let card_width = card_width_for_columns(available_width, columns);
        let cover_size = card_width - px(16.);
        let card_height = cover_size + caption_height;
        let scale_factor = window.scale_factor();
        // None 保留已同步的数据，布局与分页状态仍可独立更新。
        let cards_changed = cards.as_ref().is_some_and(|cards| {
            self.cards.len() != cards.len()
                || self
                    .cards
                    .iter()
                    .zip(cards)
                    .any(|(current, next)| match (current, next) {
                        (SearchCard::Artist(current), SearchCard::Artist(next)) => {
                            !Arc::ptr_eq(current, next)
                        }
                        (SearchCard::Album(current), SearchCard::Album(next)) => {
                            !Arc::ptr_eq(current, next)
                        }
                        (SearchCard::Playlist(current), SearchCard::Playlist(next)) => {
                            !Arc::ptr_eq(current, next)
                        }
                        _ => true,
                    })
        });
        let changed = cards_changed
            || self.columns != columns
            || self.card_width != card_width
            || self.card_height != card_height
            || self.cover_size != cover_size
            || self.scale_factor != scale_factor
            || self.has_more != has_more
            || self.loading_more != loading_more;
        if let Some(cards) = cards {
            self.cards = cards;
        }
        self.columns = columns;
        self.card_width = card_width;
        self.card_height = card_height;
        self.cover_size = cover_size;
        self.scale_factor = scale_factor;
        self.has_more = has_more;
        self.loading_more = loading_more;
        changed
    }

    fn render_cover(
        &self,
        url: Option<String>,
        icon: MediaIcon,
        radius: Pixels,
        window: &Window,
        cx: &Context<ListState<Self>>,
    ) -> AnyElement {
        match url {
            Some(url) => img(cached_image_source(
                url,
                self.cover_size,
                window.scale_factor(),
            ))
            .size(self.cover_size)
            .flex_shrink_0()
            .rounded(radius)
            .into_any_element(),
            None => div()
                .size(self.cover_size)
                .flex_shrink_0()
                .rounded(radius)
                .bg(cx.theme().muted)
                .flex()
                .items_center()
                .justify_center()
                .child(media_icon_hsla(
                    icon,
                    cx.theme().muted_foreground,
                    self.cover_size * 0.38,
                ))
                .into_any_element(),
        }
    }

    fn render_card(
        &self,
        card: &SearchCard,
        index: usize,
        window: &Window,
        cx: &Context<ListState<Self>>,
    ) -> AnyElement {
        let scale = text_scale(cx);
        let theme = cx.theme().clone();
        let event_sender = self.event_sender.clone();
        match card {
            SearchCard::Artist(artist) => {
                let artist = artist.clone();
                let title = artist.name.clone();
                let cover = self.render_cover(
                    artist.cover_url.clone(),
                    MediaIcon::Artist,
                    px(999.),
                    window,
                    cx,
                );
                Button::new(format!("search-artist-{index}"))
                    .ghost()
                    .w(self.card_width)
                    .h(self.card_height)
                    .p_2()
                    .rounded(px(12.))
                    .tooltip(title.clone())
                    .child(
                        v_flex()
                            .size_full()
                            .items_center()
                            .gap_3()
                            .child(cover)
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_center()
                                    .text_size(TEXT_SM * scale.body)
                                    .font_medium()
                                    .text_color(theme.foreground)
                                    .child(title),
                            ),
                    )
                    .on_click(move |_, _, cx| {
                        let _ = event_sender.send(TrackTableEvent::Artist(artist.as_ref().clone()));
                        cx.stop_propagation();
                    })
                    .into_any_element()
            }
            SearchCard::Album(album) => {
                let album = album.clone();
                let title = album.title.clone();
                let subtitle = album.artist.clone();
                let cover = self.render_cover(
                    album.cover_url.clone(),
                    MediaIcon::Album,
                    px(12.),
                    window,
                    cx,
                );
                Button::new(format!("search-album-{index}"))
                    .debug_selector(move || format!("search-album-{index}"))
                    .ghost()
                    .w(self.card_width)
                    .h(self.card_height)
                    .p_2()
                    .rounded(px(12.))
                    .tooltip(title.clone())
                    .child(
                        v_flex()
                            .size_full()
                            .items_start()
                            .gap_2()
                            .child(cover)
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(TEXT_SM * scale.body)
                                    .font_medium()
                                    .text_color(theme.foreground)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(TEXT_XS * scale.small)
                                    .text_color(theme.muted_foreground)
                                    .child(subtitle),
                            ),
                    )
                    .on_click(move |_, _, cx| {
                        let _ = event_sender.send(TrackTableEvent::Album(album.as_ref().clone()));
                        cx.stop_propagation();
                    })
                    .into_any_element()
            }
            SearchCard::Playlist(playlist) => {
                let playlist = playlist.clone();
                let title = playlist.title.clone();
                let subtitle = if playlist.owner.is_empty() {
                    "QQ 音乐歌单".to_owned()
                } else {
                    playlist.owner.clone()
                };
                let cover = self.render_cover(
                    playlist.cover_url.clone(),
                    MediaIcon::Playlist,
                    px(12.),
                    window,
                    cx,
                );
                Button::new(format!("search-playlist-{index}"))
                    .ghost()
                    .w(self.card_width)
                    .h(self.card_height)
                    .p_2()
                    .rounded(px(12.))
                    .tooltip(title.clone())
                    .child(
                        v_flex()
                            .size_full()
                            .items_start()
                            .gap_2()
                            .child(cover)
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(TEXT_SM * scale.body)
                                    .font_medium()
                                    .text_color(theme.foreground)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(TEXT_XS * scale.small)
                                    .text_color(theme.muted_foreground)
                                    .child(subtitle),
                            ),
                    )
                    .on_click(move |_, _, cx| {
                        let _ =
                            event_sender.send(TrackTableEvent::Playlist(playlist.as_ref().clone()));
                        cx.stop_propagation();
                    })
                    .into_any_element()
            }
        }
    }
}

impl ListDelegate for SearchCardGridDelegate {
    type Item = ListItem;

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.cards.len().div_ceil(self.columns.max(1))
    }

    fn render_item(
        &mut self,
        index: IndexPath,
        window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let start = index.row * self.columns.max(1);
        let cards = self.cards[start..self.cards.len().min(start + self.columns)]
            .iter()
            .enumerate()
            .map(|(offset, card)| {
                self.render_card(card, start + offset, window, cx)
                    .into_any_element()
            });
        Some(
            ListItem::new(("search-card-row", index.row))
                .disabled(true)
                .h(self.card_height + CARD_GRID_GAP)
                .p_0()
                .items_start()
                .child(
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap(CARD_GRID_GAP)
                        .children(cards),
                ),
        )
    }

    fn set_selected_index(
        &mut self,
        _: Option<IndexPath>,
        _: &mut Window,
        _: &mut Context<ListState<Self>>,
    ) {
    }

    fn has_more(&self, _: &App) -> bool {
        self.has_more && !self.loading_more
    }

    fn load_more_threshold(&self) -> usize {
        2
    }

    fn load_more(&mut self, _: &mut Window, _: &mut Context<ListState<Self>>) {
        if self.has_more && !self.loading_more && self.load_more_sender.try_send(()).is_ok() {
            self.loading_more = true;
        }
    }

    fn render_section_footer(
        &mut self,
        _: usize,
        _: &mut Window,
        _: &mut Context<ListState<Self>>,
    ) -> Option<impl IntoElement> {
        self.loading_more.then(|| {
            h_flex()
                .w_full()
                .h(px(52.))
                .justify_center()
                .child(Spinner::new().with_size(px(18.)))
        })
    }
}

pub fn sidebar_inset(window: &Window) -> Pixels {
    if window.viewport_size().width < px(900.) {
        px(20.)
    } else {
        px(24.)
    }
}

#[derive(Clone)]
pub enum PinAction {
    Toggle(UserPlaylistId),
    Move {
        source: UserPlaylistId,
        target: UserPlaylistId,
    },
}

impl EventEmitter<PinAction> for ListState<PlaylistListDelegate> {}

struct DraggedPin {
    id: UserPlaylistId,
    row: usize,
}

struct PinPreview {
    title: SharedString,
    font: Font,
    offset: Point<Pixels>,
}

impl Render for PinPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .pl(self.offset.x + px(12.))
            .pt(self.offset.y + px(8.))
            .child(
                h_flex()
                    .max_w(px(220.))
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .rounded(theme.radius)
                    .shadow_md()
                    .border_1()
                    .border_color(theme.primary.opacity(0.25))
                    .bg(theme.popover.blend(theme.primary.opacity(0.08)))
                    .font(self.font.clone())
                    .text_size(TEXT_SM * text_scale(cx).body)
                    .text_color(theme.popover_foreground)
                    .child(media_icon_hsla(MediaIcon::Pin, theme.primary, px(15.)))
                    .child(div().min_w_0().truncate().child(self.title.clone())),
            )
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum FavoriteTarget {
    Playlist(u64),
    Album(String),
    Artist(String),
}

impl FavoriteTarget {
    pub fn action(&self, add: bool) -> &'static str {
        match (self, add) {
            (Self::Artist(_), true) => "关注",
            (Self::Artist(_), false) => "取消关注",
            (Self::Album(_), true) => "收藏专辑",
            (Self::Playlist(_), true) => "收藏歌单",
            (_, false) => "取消收藏",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LibraryFilter {
    All,
    Playlists,
    Created,
    Favorites,
    Albums,
    Artists,
}

pub struct PlaylistListDelegate {
    playlists: Vec<UserPlaylist>,
    visible: Vec<usize>,
    recent_order: Vec<UserPlaylistId>,
    query: String,
    pub filter: LibraryFilter,
    pub preferences: LibraryPreferences,
    selected_index: Option<IndexPath>,
    albums_loaded: bool,
    artists_loaded: bool,
}

impl PlaylistListDelegate {
    pub fn new() -> Self {
        Self {
            playlists: Vec::new(),
            visible: Vec::new(),
            recent_order: Vec::new(),
            query: String::new(),
            filter: LibraryFilter::All,
            preferences: LibraryPreferences::default(),
            selected_index: None,
            albums_loaded: false,
            artists_loaded: false,
        }
    }

    pub fn set_playlists(&mut self, playlists: Vec<UserPlaylist>) {
        self.playlists = playlists;
        self.selected_index = None;
        self.albums_loaded = false;
        self.artists_loaded = false;
        self.apply_sort(self.preferences.sort);
    }

    pub fn apply_sort(&mut self, sort: LibrarySort) {
        self.preferences.sort = sort;
        match sort {
            LibrarySort::Recent => self
                .recent_order
                .clone_from(&self.preferences.recently_played),
            LibrarySort::Name => self.recent_order.clear(),
        }
        self.rebuild_visible();
    }

    pub fn set_favorite_albums(&mut self, albums: Vec<UserPlaylist>) {
        self.playlists.extend(albums);
        self.albums_loaded = true;
        self.rebuild_visible();
    }

    pub fn set_followed_artists(&mut self, artists: Vec<SearchArtist>) {
        self.playlists
            .extend(artists.into_iter().map(SearchArtist::into_playlist));
        self.artists_loaded = true;
        self.rebuild_visible();
    }

    pub fn set_filter(&mut self, filter: LibraryFilter) {
        self.filter = filter;
        self.rebuild_visible();
    }

    pub fn set_query(&mut self, query: &str) {
        self.query = query.trim().to_lowercase();
        self.rebuild_visible();
    }

    pub fn apply_pin(&mut self, action: &PinAction) {
        let pinned = &mut self.preferences.pinned;
        match action {
            PinAction::Toggle(id) => {
                if let Some(index) = pinned.iter().position(|item| item == id) {
                    pinned.remove(index);
                } else if self.playlists.iter().any(|item| item.id == *id) {
                    pinned.push(id.clone());
                }
            }
            PinAction::Move { source, target } => {
                let (Some(from), Some(to)) = (
                    pinned.iter().position(|item| item == source),
                    pinned.iter().position(|item| item == target),
                ) else {
                    return;
                };
                let item = pinned.remove(from);
                pinned.insert(to, item);
            }
        }
        self.rebuild_visible();
    }

    pub fn record_play(&mut self, id: &UserPlaylistId) -> bool {
        let Some(index) = self.library_index(id) else {
            return false;
        };
        let id = &self.playlists[index].id;
        if self.preferences.recently_played.first() == Some(id) {
            return false;
        }
        self.preferences.recently_played.retain(|item| item != id);
        self.preferences.recently_played.insert(0, id.clone());
        true
    }

    fn rebuild_visible(&mut self) {
        let preferences = &self.preferences;
        let playlists = &self.playlists;
        let query = &self.query;
        self.visible.clear();
        self.visible
            .extend(playlists.iter().enumerate().filter_map(|(index, item)| {
                let matches = match self.filter {
                    LibraryFilter::All => true,
                    LibraryFilter::Playlists => matches!(
                        item.id,
                        UserPlaylistId::Liked
                            | UserPlaylistId::Created { .. }
                            | UserPlaylistId::Favorite { .. }
                    ),
                    LibraryFilter::Created => matches!(item.id, UserPlaylistId::Created { .. }),
                    LibraryFilter::Favorites => matches!(item.id, UserPlaylistId::Favorite { .. }),
                    LibraryFilter::Albums => matches!(item.id, UserPlaylistId::Album { .. }),
                    LibraryFilter::Artists => matches!(item.id, UserPlaylistId::Artist { .. }),
                };
                (matches
                    && (query.is_empty()
                        || item.title.to_lowercase().contains(query)
                        || item.owner.to_lowercase().contains(query)))
                .then_some(index)
            }));
        let mut order = HashMap::new();
        for (rank, id) in preferences
            .pinned
            .iter()
            .chain(&self.recent_order)
            .enumerate()
        {
            order.entry(id).or_insert(rank);
        }
        self.visible.sort_by_cached_key(|&index| {
            let item = &playlists[index];
            let rank = order.get(&item.id).copied();
            let name = (rank.is_none() && preferences.sort == LibrarySort::Name)
                .then(|| item.title.to_lowercase());
            (rank.unwrap_or(usize::MAX), name)
        });
    }

    pub fn playlist_index(&self, path: IndexPath) -> Option<usize> {
        self.visible.get(path.row).copied()
    }

    pub fn index_path(&self, index: usize) -> Option<IndexPath> {
        self.visible
            .iter()
            .position(|&i| i == index)
            .map(IndexPath::new)
    }

    pub fn library_index(&self, id: &UserPlaylistId) -> Option<usize> {
        if let UserPlaylistId::Recommended { diss_id } = id {
            return self.position(&UserPlaylistId::Favorite { diss_id: *diss_id });
        }
        self.position(id)
    }

    pub fn position(&self, id: &UserPlaylistId) -> Option<usize> {
        self.playlists
            .iter()
            .position(|playlist| playlist.id == *id)
    }

    pub fn favorite_state(&self, id: &UserPlaylistId) -> Option<(FavoriteTarget, bool)> {
        if let UserPlaylistId::Artist { mid } = id {
            return self.artists_loaded.then(|| {
                (
                    FavoriteTarget::Artist(mid.clone()),
                    self.position(id).is_some(),
                )
            });
        }
        if let UserPlaylistId::Album { mid } = id {
            return self.albums_loaded.then(|| {
                (
                    FavoriteTarget::Album(mid.clone()),
                    self.position(id).is_some(),
                )
            });
        }
        let (UserPlaylistId::Recommended { diss_id } | UserPlaylistId::Favorite { diss_id }) = *id
        else {
            return None;
        };
        if self.playlists.is_empty() || diss_id == 0 {
            return None;
        }
        for playlist in &self.playlists {
            match playlist.id {
                UserPlaylistId::Created { tid, .. } if tid == diss_id => return None,
                UserPlaylistId::Favorite { diss_id: id } if id == diss_id => {
                    return Some((FavoriteTarget::Playlist(diss_id), true));
                }
                _ => {}
            }
        }
        Some((FavoriteTarget::Playlist(diss_id), false))
    }

    pub fn set_playlist_favorite(&mut self, mut playlist: UserPlaylist, favorite: bool) {
        if let UserPlaylistId::Recommended { diss_id } = playlist.id {
            playlist.id = UserPlaylistId::Favorite { diss_id };
        }
        self.playlists.retain(|item| item.id != playlist.id);
        if favorite {
            let index = match playlist.id {
                UserPlaylistId::Favorite { .. } => self.playlists.partition_point(|item| {
                    !matches!(
                        item.id,
                        UserPlaylistId::Album { .. } | UserPlaylistId::Artist { .. }
                    )
                }),
                UserPlaylistId::Album { .. } => self
                    .playlists
                    .partition_point(|item| !matches!(item.id, UserPlaylistId::Artist { .. })),
                _ => self.playlists.len(),
            };
            self.playlists.insert(index, playlist);
        } else {
            self.preferences.pinned.retain(|id| *id != playlist.id);
            self.recent_order.retain(|id| *id != playlist.id);
            self.preferences
                .recently_played
                .retain(|id| *id != playlist.id);
        }
        self.rebuild_visible();
    }

    pub fn update_playlist(&mut self, index: usize, playlist: UserPlaylist) -> bool {
        let Some(current) = self.playlists.get_mut(index) else {
            return false;
        };
        let reorder = (current.title != playlist.title
            && self.preferences.sort == LibrarySort::Name)
            || (!self.query.is_empty()
                && (current.title != playlist.title || current.owner != playlist.owner));
        *current = playlist;
        if reorder {
            self.rebuild_visible();
        }
        reorder
    }

    pub fn update_liked_track_count(&mut self, liked: bool) {
        if let Some(playlist) = self
            .playlists
            .iter_mut()
            .find(|playlist| playlist.id == UserPlaylistId::Liked)
        {
            playlist.track_count = if liked {
                playlist.track_count.saturating_add(1)
            } else {
                playlist.track_count.saturating_sub(1)
            };
        }
    }

    pub fn set_selected(&mut self, index: usize) {
        self.selected_index = self.index_path(index);
    }

    pub fn playlist(&self, index: usize) -> Option<&UserPlaylist> {
        self.playlists.get(index)
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }
}

impl ListDelegate for PlaylistListDelegate {
    type Item = ListItem;

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.visible.len()
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        let message = if !self.query.is_empty() {
            "未找到匹配的内容"
        } else {
            match self.filter {
                LibraryFilter::Albums if self.albums_loaded => "还没有收藏的专辑",
                LibraryFilter::Artists if self.artists_loaded => "还没有关注的艺人",
                LibraryFilter::Created => "还没有创建的歌单",
                LibraryFilter::Favorites => "还没有收藏的歌单",
                _ => "暂无内容",
            }
        };
        div()
            .w_full()
            .pt_6()
            .text_center()
            .text_size(TEXT_SM * text_scale(cx).body)
            .text_color(cx.theme().secondary_foreground)
            .child(message)
    }

    fn set_selected_index(
        &mut self,
        index: Option<IndexPath>,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        self.selected_index = index;
        cx.notify();
    }

    fn render_item(
        &mut self,
        index: IndexPath,
        window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let scale = text_scale(cx);
        let row = self.playlist_index(index)?;
        let playlist = self.playlists.get(row)?;
        let selected = self.selected_index == Some(index);
        let artist = matches!(playlist.id, UserPlaylistId::Artist { .. });
        let id = playlist.id.clone();
        let pinned = self.preferences.pinned.contains(&id);
        let draggable = pinned
            && self.visible.get(1).is_some_and(|&second| {
                self.preferences.pinned.contains(&self.playlists[second].id)
            });
        let title = SharedString::from(playlist.title.clone());
        let list = cx.entity();
        let mixed = self.filter == LibraryFilter::All;
        let subtitle = match playlist.id {
            UserPlaylistId::Artist { .. } => "艺人".to_owned(),
            UserPlaylistId::Created { .. } if mixed => "歌单 · 我创建的".to_owned(),
            UserPlaylistId::Created { .. } => format!("我创建的 · {} 首", playlist.track_count),
            UserPlaylistId::Liked if mixed => format!("歌单 · {} 首", playlist.track_count),
            UserPlaylistId::Liked => format!("{} 首", playlist.track_count),
            _ => {
                let kind = if matches!(playlist.id, UserPlaylistId::Album { .. }) {
                    "专辑"
                } else {
                    "歌单"
                };
                if playlist.owner.is_empty() {
                    kind.to_owned()
                } else if mixed {
                    format!("{kind} · {}", playlist.owner)
                } else {
                    playlist.owner.clone()
                }
            }
        };
        let radius = if artist { px(22.) } else { px(9.) };
        let cover = playlist_cover(playlist, px(44.), radius, window.scale_factor(), cx);
        let narrow = window.viewport_size().width < px(900.);
        let theme = cx.theme();

        Some(
            ListItem::new(("playlist", row))
                .h(px(60.))
                .p_0()
                .rounded(px(9.))
                .child(
                    h_flex()
                        .w_full()
                        .h(px(60.))
                        .min_w_0()
                        .pl(sidebar_inset(window) - Scrollbar::width())
                        .pr(px(8.))
                        .rounded(px(9.))
                        .when(selected, |item| {
                            item.debug_selector(|| "sidebar-selection-background".into())
                                .bg(theme.sidebar.blend(theme.primary.opacity(0.16)))
                                .text_color(theme.foreground.blend(theme.primary.opacity(0.55)))
                        })
                        .child(cover)
                        .child(
                            v_flex()
                                .debug_selector(move || format!("sidebar-playlist-{row}"))
                                .text_size(TEXT_BASE * scale.body)
                                .ml(px(12.))
                                .mr(if narrow { px(5.) } else { px(7.) })
                                .min_w_0()
                                .flex_1()
                                .gap_0p5()
                                .child(div().w_full().truncate().font_medium().child(title.clone()))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_1()
                                        .text_size(TEXT_XS * scale.small)
                                        .text_color(theme.secondary_foreground)
                                        .when(pinned, |row| {
                                            row.child(media_icon_hsla(
                                                MediaIcon::Pin,
                                                theme.primary,
                                                px(13.),
                                            ))
                                        })
                                        .child(div().flex_1().min_w_0().truncate().child(subtitle)),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .w(px(3.))
                                .h(px(24.))
                                .rounded_full()
                                .when(selected, |bar| {
                                    bar.debug_selector(|| "sidebar-selection".into())
                                        .bg(theme.primary)
                                }),
                        )
                        .id(("library-item", row))
                        .when(draggable, |item| {
                            let target = id.clone();
                            let font = window.text_style().font();
                            let indicator = div().absolute().inset_0().border_color(theme.primary);
                            item.cursor_default()
                                .child(indicator.drag_over::<DraggedPin>(
                                    move |style, drag, _, _| {
                                        if drag.row < index.row {
                                            style.border_b_2()
                                        } else if drag.row > index.row {
                                            style.border_t_2()
                                        } else {
                                            style
                                        }
                                    },
                                ))
                                .on_drag(
                                    DraggedPin {
                                        id: id.clone(),
                                        row: index.row,
                                    },
                                    move |_, offset, _, cx| {
                                        cx.new(|_| PinPreview {
                                            title: title.clone(),
                                            font: font.clone(),
                                            offset,
                                        })
                                    },
                                )
                                .on_drop(cx.listener(move |_, drag: &DraggedPin, _, cx| {
                                    if drag.id != target {
                                        cx.emit(PinAction::Move {
                                            source: drag.id.clone(),
                                            target: target.clone(),
                                        });
                                    }
                                }))
                        })
                        .context_menu(move |menu, window, _| {
                            let id = id.clone();
                            menu.item(
                                PopupMenuItem::new(if pinned { "取消置顶" } else { "置顶" })
                                    .on_click(window.listener_for(&list, move |_, _, _, cx| {
                                        cx.emit(PinAction::Toggle(id.clone()))
                                    })),
                            )
                        }),
                ),
        )
    }
}

pub fn playlist_cover(
    playlist: &UserPlaylist,
    size: Pixels,
    radius: Pixels,
    scale_factor: f32,
    cx: &App,
) -> AnyElement {
    if playlist.id == UserPlaylistId::Liked {
        let radius_percent = (f32::from(radius) / f32::from(size) * 100.).clamp(0., 50.);
        let color = |color: gpui::Hsla| {
            let rgba: u32 = color.to_rgb().into();
            format!("#{rgba:08x}")
        };
        let (transform, fill) = if size <= px(44.) {
            ("translate(12 15) scale(.76)", "white")
        } else {
            ("translate(32.5 33.9) scale(.35)", "none")
        };
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
<defs><clipPath id="cover"><rect width="100" height="100" rx="{radius_percent}"/></clipPath></defs>
<g clip-path="url(#cover)">
<rect width="100" height="100" fill="{}"/>
<circle cx="82" cy="12" r="36" fill="{}" fill-opacity="0.28"/>
<circle cx="14" cy="104" r="34" fill="{}" fill-opacity="0.22"/>
</g>
<path d="M50 73 27 52C10 37 20 19 36 22c7 1 11 7 14 12 3-5 7-11 14-12 16-3 26 15 9 30Z" transform="{transform}" vector-effect="non-scaling-stroke" fill="{fill}" stroke="{}" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"/>
</svg>"#,
            color(cx.theme().ring),
            color(cx.theme().primary),
            color(cx.theme().danger),
            color(cx.theme().foreground),
        );
        return img(Arc::new(Image::from_bytes(
            ImageFormat::Svg,
            svg.into_bytes(),
        )))
        .size(size)
        .flex_shrink_0()
        .rounded(radius)
        .into_any_element();
    }

    if playlist.id == UserPlaylistId::Daily {
        return div()
            .size(size)
            .flex_shrink_0()
            .rounded(radius)
            .bg(linear_gradient(
                110.,
                linear_color_stop(cx.theme().primary.opacity(0.08), 0.),
                linear_color_stop(cx.theme().primary.opacity(0.22), 1.),
            ))
            .text_size(size * 0.48)
            .font_bold()
            .text_color(cx.theme().primary.opacity(0.55))
            .flex()
            .items_center()
            .justify_center()
            .child("30")
            .into_any_element();
    }

    if let Some(url) = playlist.cover_url.clone() {
        return img(cached_image_source(url, size, scale_factor))
            .size(size)
            .flex_shrink_0()
            .rounded(radius)
            .into_any_element();
    }

    div()
        .size(size)
        .flex_shrink_0()
        .rounded(radius)
        .bg(cx.theme().muted)
        .text_color(cx.theme().secondary_foreground)
        .flex()
        .items_center()
        .justify_center()
        .child(media_icon_hsla(
            if matches!(playlist.id, UserPlaylistId::Artist { .. }) {
                MediaIcon::Artist
            } else {
                MediaIcon::Folder
            },
            cx.theme().secondary_foreground,
            size * 0.38,
        ))
        .into_any_element()
}

pub struct TrackTableDelegate {
    columns: Vec<Column>,
    header_height: Pixels,
    tracks: Vec<Arc<Track>>,
    loading: bool,
    has_more: bool,
    playing_index: Option<usize>,
    loading_index: Option<usize>,
    playback_active: bool,
    show_liked_actions: bool,
    show_covers: bool,
    available_width: Pixels,
    load_more_sender: mpsc::Sender<()>,
    event_sender: mpsc::UnboundedSender<TrackTableEvent>,
}

impl TrackTableDelegate {
    pub fn new(
        load_more_sender: mpsc::Sender<()>,
        event_sender: mpsc::UnboundedSender<TrackTableEvent>,
    ) -> Self {
        Self {
            columns: track_columns(px(792.)),
            header_height: px(36.),
            tracks: Vec::new(),
            loading: false,
            has_more: false,
            playing_index: None,
            loading_index: None,
            playback_active: false,
            show_liked_actions: false,
            show_covers: true,
            available_width: px(792.),
            load_more_sender,
            event_sender,
        }
    }

    fn render_artists(&self, row_ix: usize, track: &Track, cx: &App) -> AnyElement {
        if track.artist_details.is_empty() {
            return div()
                .w_full()
                .truncate()
                .text_size(TEXT_XS * text_scale(cx).small)
                .text_color(cx.theme().secondary_foreground)
                .child(track.artists.clone())
                .into_any_element();
        }

        let mut links = Vec::with_capacity(track.artist_details.len() * 2 - 1);
        for (index, artist) in track.artist_details.iter().cloned().enumerate() {
            if index > 0 {
                links.push(
                    div()
                        .flex_shrink_0()
                        .text_color(cx.theme().muted_foreground)
                        .child(" / ")
                        .into_any_element(),
                );
            }
            let sender = self.event_sender.clone();
            let name = artist.name.clone();
            let hover_color = cx.theme().primary;
            links.push(
                div()
                    .id(format!("track-artist-{row_ix}-{index}"))
                    .flex_shrink_0()
                    .cursor_pointer()
                    .text_color(cx.theme().secondary_foreground)
                    .hover(move |style| style.text_color(hover_color))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        let _ = sender.send(TrackTableEvent::Artist(artist.clone()));
                    })
                    .child(name)
                    .into_any_element(),
            );
        }

        h_flex()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .text_size(TEXT_XS * text_scale(cx).small)
            .children(links)
            .into_any_element()
    }

    pub fn reset(&mut self, playlist_id: &UserPlaylistId) {
        self.tracks.clear();
        self.loading = true;
        self.has_more = false;
        self.playing_index = None;
        self.loading_index = None;
        self.playback_active = false;
        self.show_liked_actions = *playlist_id == UserPlaylistId::Liked;
        self.show_covers = !matches!(playlist_id, UserPlaylistId::Album { .. });
        self.columns = track_columns(self.available_width);
    }

    pub fn set_tracks(&mut self, tracks: Vec<Arc<Track>>, has_more: bool, loading: bool) {
        self.tracks = tracks;
        self.loading = loading;
        self.has_more = has_more;
    }

    pub fn append_tracks(&mut self, tracks: Vec<Arc<Track>>, has_more: bool) {
        self.tracks.extend(tracks);
        self.loading = false;
        self.has_more = has_more;
    }

    pub fn set_loading(&mut self, loading: bool) -> bool {
        let changed = self.loading != loading;
        self.loading = loading;
        changed
    }

    pub fn set_playback_state(
        &mut self,
        playing_index: Option<usize>,
        loading_index: Option<usize>,
        playback_active: bool,
    ) -> bool {
        let changed = self.playing_index != playing_index
            || self.loading_index != loading_index
            || self.playback_active != playback_active;
        self.playing_index = playing_index;
        self.loading_index = loading_index;
        self.playback_active = playback_active;
        changed
    }

    pub fn set_width(&mut self, available_width: Pixels) -> bool {
        if self.available_width == available_width {
            return false;
        }
        self.available_width = available_width;
        self.columns = track_columns(available_width);
        true
    }

    pub fn tracks(&self) -> &[Arc<Track>] {
        &self.tracks
    }

    pub fn without_header(mut self) -> Self {
        self.header_height = px(0.);
        self
    }

    pub fn has_more(&self) -> bool {
        self.has_more
    }

    pub fn clear(&mut self) {
        self.tracks.clear();
        self.loading = false;
        self.has_more = false;
        self.playing_index = None;
        self.loading_index = None;
        self.playback_active = false;
        self.show_liked_actions = false;
        self.show_covers = true;
        self.columns = track_columns(self.available_width);
    }
}

impl TableDelegate for TrackTableDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.tracks.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        self.columns[col_ix].clone()
    }

    fn render_header(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<gpui::Div> {
        div()
            .id("track-table-header")
            .debug_selector(|| "track-table-header".into())
            .h(self.header_height)
            .overflow_hidden()
            .when(self.header_height > px(0.), |this| {
                this.border_b_1().border_color(cx.theme().border)
            })
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let is_duration = self.columns[col_ix].key.as_ref() == "duration";
        let content = if is_duration {
            media_icon_hsla(MediaIcon::Clock, cx.theme().muted_foreground, px(18.))
        } else {
            self.columns[col_ix].name.clone().into_any_element()
        };
        h_flex()
            .size_full()
            .when(self.columns[col_ix].align == TextAlign::Right, |this| {
                this.justify_end().text_right()
            })
            .when(is_duration, |this| this.pr(px(8.)))
            .child(
                div()
                    .debug_selector(move || format!("track-table-heading-{col_ix}"))
                    .text_size(TEXT_BASE * text_scale(cx).body)
                    .child(content),
            )
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> Stateful<gpui::Div> {
        div()
            .id(("track-row", row_ix))
            .debug_selector(move || format!("track-row-{row_ix}"))
            .group(format!("track-row-{row_ix}"))
            .mx_1()
            .border_b_0()
            .rounded(px(9.))
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let scale = text_scale(cx);
        let Some(track) = self.tracks.get(row_ix).cloned() else {
            return div().into_any_element();
        };
        let key = self.columns[col_ix].key.as_ref();
        match key {
            "number" => {
                if self.loading_index == Some(row_ix) {
                    h_flex()
                        .w_full()
                        .h_full()
                        .text_color(cx.theme().primary)
                        .child(media_icon_hsla(
                            MediaIcon::Loading,
                            cx.theme().primary,
                            px(16.),
                        ))
                        .into_any_element()
                } else if self.playing_index == Some(row_ix) {
                    h_flex()
                        .w_full()
                        .h_full()
                        .text_color(cx.theme().primary)
                        .child(media_icon_hsla(
                            if self.playback_active {
                                MediaIcon::Pause
                            } else {
                                MediaIcon::Play
                            },
                            cx.theme().primary,
                            px(17.),
                        ))
                        .into_any_element()
                } else {
                    let group = format!("track-row-{row_ix}");
                    h_flex()
                        .relative()
                        .w_full()
                        .h_full()
                        .text_color(cx.theme().muted_foreground)
                        .child(
                            div()
                                .debug_selector(move || format!("track-number-{row_ix}"))
                                .group_hover(group.clone(), |style| style.opacity(0.))
                                .text_size(TEXT_BASE * scale.small)
                                .child((row_ix + 1).to_string()),
                        )
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .opacity(0.)
                                .group_hover(group, |style| style.opacity(1.))
                                .child(media_icon_hsla(
                                    MediaIcon::Play,
                                    cx.theme().foreground,
                                    px(16.),
                                )),
                        )
                        .into_any_element()
                }
            }
            "title" => {
                let cover = self.show_covers.then(|| match track.cover_url.clone() {
                    Some(url) => img(cached_image_source(
                        url,
                        TRACK_COVER_SIZE,
                        window.scale_factor(),
                    ))
                    .size(TRACK_COVER_SIZE)
                    .flex_shrink_0()
                    .rounded(px(9.))
                    .into_any_element(),
                    None => div()
                        .debug_selector(move || format!("track-cover-{row_ix}"))
                        .size(TRACK_COVER_SIZE)
                        .flex_shrink_0()
                        .rounded(px(9.))
                        .bg(cx.theme().muted)
                        .text_color(cx.theme().muted_foreground)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(media_icon_hsla(
                            MediaIcon::Play,
                            cx.theme().muted_foreground,
                            px(17.),
                        ))
                        .into_any_element(),
                });
                h_flex()
                    .debug_selector(move || format!("track-title-{row_ix}"))
                    .text_size(TEXT_BASE * scale.body)
                    .w_full()
                    .h_full()
                    .min_w_0()
                    .gap_3()
                    .children(cover)
                    .child(
                        v_flex()
                            .debug_selector(move || format!("track-metadata-{row_ix}"))
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .font_medium()
                                    .text_color(if self.playing_index == Some(row_ix) {
                                        cx.theme().primary
                                    } else {
                                        cx.theme().foreground
                                    })
                                    .child(track.title.clone()),
                            )
                            .child(self.render_artists(row_ix, &track, cx)),
                    )
                    .into_any_element()
            }
            "album" => {
                let album = if track.album.is_empty() {
                    "—".to_owned()
                } else {
                    track.album.clone()
                };
                let album_link = (!track.album_mid.trim().is_empty()
                    && !track.album.trim().is_empty())
                .then(|| SearchAlbum {
                    mid: track.album_mid.clone(),
                    title: track.album.clone(),
                    cover_url: track.cover_url.clone(),
                    artist: track.artists.clone(),
                });
                h_flex()
                    .id(("track-album", row_ix))
                    .text_size(TEXT_BASE * scale.body)
                    .w_full()
                    .h_full()
                    .truncate()
                    .text_color(cx.theme().secondary_foreground)
                    .when_some(album_link, |this, album| {
                        let sender = self.event_sender.clone();
                        let hover_color = cx.theme().primary;
                        this.cursor_pointer()
                            .hover(move |style| style.text_color(hover_color))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                let _ = sender.send(TrackTableEvent::Album(album.clone()));
                            })
                    })
                    .child(album)
                    .into_any_element()
            }
            "duration" => {
                let group = format!("track-row-{row_ix}");
                let sender = self.event_sender.clone();
                let hover_background = cx.theme().muted;
                let duration = format_duration(track.duration_seconds);
                h_flex()
                    .debug_selector(move || format!("track-duration-{row_ix}"))
                    .text_size(TEXT_BASE * scale.small)
                    .w_full()
                    .h_full()
                    .justify_end()
                    .text_right()
                    .text_color(cx.theme().muted_foreground)
                    .when(self.show_liked_actions, |cell| {
                        cell.justify_between().child(
                            div()
                                .id(("unlike-track", row_ix))
                                .size(px(28.))
                                .flex_shrink_0()
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .opacity(0.)
                                .group_hover(group, |style| style.opacity(1.))
                                .cursor_pointer()
                                .hover(move |style| style.bg(hover_background))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    let _ = sender
                                        .send(TrackTableEvent::Unlike(track.as_ref().clone()));
                                })
                                .child(media_icon_hsla(
                                    MediaIcon::HeartFilled,
                                    cx.theme().danger,
                                    px(16.),
                                )),
                        )
                    })
                    .child(duration)
                    .into_any_element()
            }
            _ => div().into_any_element(),
        }
    }

    fn render_last_empty_col(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        // 为纵向滚动条留位；计算列宽时扣除同一宽度，避免横向溢出。
        div().w(Scrollbar::width()).h_full().flex_shrink_0()
    }

    fn loading(&self, _: &App) -> bool {
        self.loading && self.tracks.is_empty()
    }

    fn has_more(&self, _: &App) -> bool {
        self.has_more && !self.loading
    }

    fn load_more(&mut self, _: &mut Window, _: &mut Context<TableState<Self>>) {
        if self.has_more && !self.loading && self.load_more_sender.try_send(()).is_ok() {
            self.loading = true;
        }
    }
}

fn track_columns(available_width: Pixels) -> Vec<Column> {
    let compact = available_width < px(792.);
    let flexible_width = available_width - px(48. + 84.) - Scrollbar::width();
    let title_width = if compact {
        flexible_width
    } else {
        available_width * 0.5 - px(48.)
    };
    let mut columns = vec![
        Column::new("number", "#")
            .width(px(48.))
            .resizable(false)
            .movable(false),
        Column::new("title", "标题")
            .width(title_width)
            .min_width(px(240.))
            .resizable(false),
    ];
    if !compact {
        columns.push(
            Column::new("album", "专辑")
                .width(flexible_width - title_width)
                .min_width(px(136.))
                .resizable(false),
        );
    }
    columns.push(
        Column::new("duration", "时长")
            .width(px(84.))
            .min_width(px(72.))
            .text_right()
            .resizable(false)
            .movable(false),
    );
    columns
}

pub fn format_duration(seconds: u64) -> String {
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_library_order_and_search() {
        let mut list = PlaylistListDelegate::new();
        let playlist = UserPlaylist {
            id: UserPlaylistId::Favorite { diss_id: 21 },
            title: "Zebra".into(),
            owner: "Creator".into(),
            ..UserPlaylist::liked()
        };
        let album = UserPlaylist {
            id: UserPlaylistId::Album { mid: "21".into() },
            title: "apple".into(),
            ..UserPlaylist::liked()
        };
        let artist = SearchArtist {
            mid: "21".into(),
            name: "Blue".into(),
            cover_url: None,
        };
        let artist_id = UserPlaylistId::Artist {
            mid: artist.mid.clone(),
        };
        list.set_playlists(vec![UserPlaylist::liked(), playlist.clone()]);
        list.set_favorite_albums(vec![album.clone()]);
        list.set_followed_artists(vec![artist.clone()]);
        list.record_play(&artist_id);
        list.record_play(&UserPlaylistId::Recommended { diss_id: 21 });
        list.record_play(&album.id);
        assert_eq!(list.visible, [0, 1, 2, 3]);
        list.apply_pin(&PinAction::Toggle(artist_id.clone()));
        assert_eq!(list.visible, [0, 3, 1, 2]);
        list.apply_sort(LibrarySort::Name);
        assert_eq!(list.visible, [0, 3, 2, 1]);
        list.apply_pin(&PinAction::Toggle(artist_id.clone()));
        assert_eq!(list.visible, [0, 2, 3, 1]);
        list.set_query("  CREATOR ");
        assert_eq!(list.visible, [1]);
        assert_eq!(
            list.favorite_state(&album.id),
            Some((FavoriteTarget::Album("21".into()), true))
        );
        list.set_query("blue");
        assert_eq!(list.visible, [3]);
        list.apply_sort(LibrarySort::Recent);
        list.set_query("");
        assert_eq!(list.visible, [0, 2, 1, 3]);
        list.record_play(&artist_id);
        list.set_query("");
        assert_eq!(list.visible, [0, 2, 1, 3]);
        list.set_filter(LibraryFilter::Albums);
        list.set_playlists(vec![UserPlaylist::liked(), playlist.clone()]);
        list.set_favorite_albums(vec![album.clone()]);
        assert_eq!(list.visible, [2]);
        let mut restored = PlaylistListDelegate::new();
        restored.preferences = list.preferences.clone();
        restored.set_playlists(vec![UserPlaylist::liked(), playlist]);
        restored.set_favorite_albums(vec![album.clone()]);
        restored.set_followed_artists(vec![artist]);
        assert_eq!(restored.visible, [0, 3, 2, 1]);
        list.apply_pin(&PinAction::Toggle(album.id.clone()));
        list.set_playlist_favorite(album.clone(), false);
        assert!(!list.preferences.pinned.contains(&album.id));
        assert!(!list.preferences.recently_played.contains(&album.id));
    }

    #[test]
    fn test_album_favorites_in_sidebar() {
        let mut list = PlaylistListDelegate::new();
        list.set_playlists(vec![UserPlaylist::liked()]);
        let album = UserPlaylist {
            id: UserPlaylistId::Album { mid: "21".into() },
            ..UserPlaylist::liked()
        };
        let playlist = UserPlaylist {
            id: UserPlaylistId::Recommended { diss_id: 21 },
            ..UserPlaylist::liked()
        };
        assert_eq!(list.favorite_state(&album.id), None);
        list.set_favorite_albums(vec![album.clone()]);
        assert_eq!(
            list.favorite_state(&album.id),
            Some((FavoriteTarget::Album("21".into()), true))
        );
        assert_eq!(
            list.favorite_state(&playlist.id),
            Some((FavoriteTarget::Playlist(21), false))
        );

        list.set_playlist_favorite(playlist, true);
        assert_eq!(list.index_path(2), Some(IndexPath::new(2)));
        assert_eq!(list.playlist(2).unwrap().id, album.id);
        list.set_playlist_favorite(album.clone(), false);
        assert_eq!(
            list.favorite_state(&album.id),
            Some((FavoriteTarget::Album("21".into()), false))
        );
        assert!(list.playlist(2).is_none());
        list.set_playlist_favorite(album.clone(), true);
        assert_eq!(list.playlist(2).unwrap().id, album.id);
    }
}
