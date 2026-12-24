use std::collections::HashSet;

use anyhow::{Context as _, Result, bail, ensure};
use reqwest::header::{COOKIE, REFERER};
use serde::Deserialize;
use serde_json::{Value, json};

use super::response::{
    bool_field, bool_value, find_array_recursively, find_object_recursively, find_string_in_object,
    find_string_recursively, first_field, integer_field, integer_value, string_field,
};
use super::search::parse_search_album;
use super::{Platform, ProtocolClient};
use crate::account::is_credential_rejected;
use crate::signing::hash33;
use crate::{
    CredentialSession, PlaylistPage, QqCredential, RadarTrackPage, SearchArtist, SearchPage, Track,
    UserPlaylist, UserPlaylistId, UserProfile,
};

const PROFILE_URL: &str = "https://c6.y.qq.com/rsc/fcgi-bin/fcg_get_profile_homepage.fcg";

impl ProtocolClient {
    pub(crate) async fn ensure_encrypted_uin(
        &self,
        mut credential: QqCredential,
    ) -> Result<QqCredential> {
        if credential.encrypted_uin.trim().is_empty() {
            credential.encrypted_uin = self
                .fetch_encrypted_uin(&credential)
                .await
                .context("无法补全“已点赞的歌曲”所需的用户标识")?;
        }
        Ok(credential)
    }

    pub async fn logout(&self, credential: &QqCredential) -> Result<()> {
        self.call_with_credential(
            "music.login.LoginServer",
            "Logout",
            json!({}),
            credential,
            Platform::Desktop,
        )
        .await
        .map(|_| ())
    }

    pub async fn validate_credential(&self, credential: &CredentialSession) -> Result<()> {
        self.call(
            "music.UserInfo.userInfoServer",
            "GetLoginUserInfo",
            json!({}),
            credential,
            Platform::Desktop,
        )
        .await
        .map(|_| ())
    }

    pub async fn user_profile(&self, credential: &CredentialSession) -> Result<UserProfile> {
        let current = credential.ensure_fresh().await?;
        let primary = match self
            .call_with_session(
                "music.UserInfo.userInfoServer",
                "GetLoginUserInfo",
                json!({}),
                credential,
                &current,
                Platform::Desktop,
            )
            .await
        {
            Ok(profile) => Some(profile),
            Err(error) if is_credential_rejected(&error) => return Err(error),
            Err(_) => None,
        };
        // 是否请求旧资料接口沿用字段存在性判断；空白值在显示字段选择时处理。
        let nickname =
            |profile: &Value| find_string_recursively(profile, &["nickname", "nick", "userName"]);
        let avatar = |profile: &Value| {
            find_string_recursively(
                profile,
                &[
                    "avatarUrl",
                    "headurl",
                    "headUrl",
                    "headpic",
                    "headPic",
                    "logo",
                ],
            )
        };
        let primary_name = primary.as_ref().and_then(nickname);
        let primary_avatar = primary.as_ref().and_then(avatar);
        let legacy = if primary_name.is_some() && primary_avatar.is_some() {
            None
        } else {
            self.fetch_legacy_profile(&current).await.ok()
        };
        let nonempty = |value: &String| !value.trim().is_empty();
        let nickname = primary_name
            .filter(nonempty)
            .or_else(|| legacy.as_ref().and_then(nickname).filter(nonempty))
            .unwrap_or_else(|| "QQ 音乐用户".to_owned());
        let avatar_url = primary_avatar
            .filter(nonempty)
            .or_else(|| legacy.as_ref().and_then(avatar).filter(nonempty))
            .map(force_https)
            .or_else(|| {
                Some(format!(
                    "https://q1.qlogo.cn/g?b=qq&nk={}&s=100",
                    current.music_id
                ))
            });
        let id = [primary.as_ref(), legacy.as_ref()]
            .into_iter()
            .flatten()
            .find_map(|profile| {
                find_string_recursively(profile, &["str_musicid", "musicid", "music_id", "uin"])
                    .filter(|value| value != "0")
            })
            .unwrap_or_else(|| current.music_id.to_string());

        Ok(UserProfile {
            id,
            nickname,
            avatar_url,
        })
    }

    pub async fn user_playlists(
        &self,
        credential: &CredentialSession,
    ) -> Result<Vec<UserPlaylist>> {
        let current = credential.ensure_fresh().await?;
        let (liked_data, created_data, favorites) = tokio::try_join!(
            async {
                self.playlist_data(credential, &UserPlaylistId::Liked, 0, 1)
                    .await
                    .context("无法读取“已点赞的歌曲”概要")
            },
            async {
                self.call_with_session(
                    "music.musicasset.PlaylistBaseRead",
                    "GetPlaylistByUin",
                    json!({ "uin": current.music_id.to_string() }),
                    credential,
                    &current,
                    Platform::Desktop,
                )
                .await
                .context("无法加载用户创建的 QQ 音乐歌单")
            },
            self.favorite_playlists(credential, &current),
        )?;
        let mut liked = playlist_from_detail(&liked_data, UserPlaylist::liked());
        liked.track_count =
            integer_field(&liked_data, &["total_song_num", "total"]).unwrap_or_default();

        let created = find_array_recursively(&created_data, &["v_playlist", "playlist"])
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter_map(parse_created_playlist)
            .collect::<Vec<_>>();

        let mut seen = HashSet::new();
        let mut playlists = Vec::with_capacity(1 + created.len() + favorites.len());
        seen.insert(liked.id.clone());
        playlists.push(liked);
        for playlist in created.into_iter().chain(favorites) {
            if seen.insert(playlist.id.clone()) {
                playlists.push(playlist);
            }
        }
        Ok(playlists)
    }

    async fn favorite_playlists(
        &self,
        credential: &CredentialSession,
        current: &QqCredential,
    ) -> Result<Vec<UserPlaylist>> {
        let mut favorites = Vec::new();
        let mut offset = 0_u64;
        loop {
            let data = self
                .call_with_session(
                    "music.musicasset.PlaylistFavRead",
                    "CgiGetPlaylistFavInfo",
                    json!({
                        "uin": current.encrypted_uin,
                        "offset": offset,
                        "size": 100,
                    }),
                    credential,
                    current,
                    Platform::Desktop,
                )
                .await
                .context("无法加载用户收藏的 QQ 音乐歌单")?;
            let page = find_array_recursively(&data, &["v_list", "playlist"])
                .map(Vec::as_slice)
                .unwrap_or_default();
            favorites.extend(page.iter().filter_map(parse_favorite_playlist));
            let has_more = bool_field(&data, &["hasmore", "has_more"]).unwrap_or(false);
            if !has_more || page.is_empty() {
                break;
            }
            offset = offset.saturating_add(page.len() as u64);
        }

        Ok(favorites)
    }

    pub async fn favorite_albums(
        &self,
        credential: &CredentialSession,
    ) -> Result<Vec<UserPlaylist>> {
        let current = credential.ensure_fresh().await?;
        let mut albums = Vec::new();
        let mut seen = HashSet::new();
        let mut offset = 0_u64;
        loop {
            let data = self
                .call_with_session(
                    "music.musicasset.AlbumFavRead",
                    "CgiGetAlbumFavInfo",
                    json!({ "euin": current.encrypted_uin, "offset": offset, "size": 100 }),
                    credential,
                    &current,
                    Platform::Desktop,
                )
                .await
                .context("无法加载用户收藏的 QQ 音乐专辑")?;
            let page = data["v_list"]
                .as_array()
                .context("专辑收藏响应缺少 v_list")?;
            albums.extend(
                page.iter()
                    .filter_map(parse_favorite_album)
                    .filter(|album| seen.insert(album.id.clone())),
            );
            if page.is_empty() || !bool_field(&data, &["hasmore"]).unwrap_or(false) {
                break;
            }
            offset = offset.saturating_add(page.len() as u64);
        }
        Ok(albums)
    }

    pub async fn followed_artists(
        &self,
        credential: &CredentialSession,
    ) -> Result<Vec<SearchArtist>> {
        let current = credential.ensure_fresh().await?;
        let mut artists = Vec::new();
        let mut seen = HashSet::new();
        let mut offset = 0_u64;
        loop {
            let data = self
                .call_with_session(
                    "music.concern.RelationList",
                    "GetFollowSingerList",
                    json!({ "HostUin": current.encrypted_uin, "From": offset, "Size": 100 }),
                    credential,
                    &current,
                    Platform::Desktop,
                )
                .await
                .context("无法加载 QQ 音乐关注的歌手")?;
            let page = data["List"].as_array().context("关注歌手响应缺少 List")?;
            artists.extend(
                page.iter()
                    .filter_map(parse_followed_artist)
                    .filter(|artist| seen.insert(artist.mid.clone())),
            );
            if page.is_empty() || !bool_field(&data, &["HasMore"]).unwrap_or(false) {
                break;
            }
            offset = offset.saturating_add(page.len() as u64);
        }
        Ok(artists)
    }

    pub async fn set_artist_followed(
        &self,
        credential: &CredentialSession,
        mid: &str,
        followed: bool,
    ) -> Result<()> {
        ensure!(!mid.trim().is_empty(), "关注歌手需要有效的歌手 MID");
        let data = self
            .call(
                "Concern.ConcernSystemServer",
                "cgi_concern_user_v2",
                json!({
                    "opertype": if followed { 0 } else { 1 },
                    "source": 0,
                    "encrypt_singerid": 1,
                    "userinfo": { "usertype": 1, "userid": mid },
                }),
                credential,
                Platform::Desktop,
            )
            .await
            .with_context(|| format!("无法修改歌手 {mid} 的关注状态"))?;
        let code = data["code"]
            .as_i64()
            .context("关注歌手响应缺少有效的 code")?;
        ensure!(code == 0, "QQ 音乐关注歌手接口返回错误码 {code}");
        Ok(())
    }

    pub async fn set_album_favorite(
        &self,
        credential: &CredentialSession,
        mid: &str,
        favorite: bool,
    ) -> Result<()> {
        let detail = self
            .call(
                "music.musichallAlbum.AlbumInfoServer",
                "GetAlbumDetail",
                json!({ "albumMId": mid }),
                credential,
                Platform::Desktop,
            )
            .await
            .with_context(|| format!("无法查询专辑 {mid} 的数字 ID"))?;
        let album_id = integer_field(&detail["basicInfo"], &["albumID"])
            .filter(|id| *id != 0)
            .with_context(|| format!("专辑 {mid} 缺少有效的数字 ID"))?;
        let method = if favorite {
            "FavAlbum"
        } else {
            "CancelFavAlbum"
        };
        let data = self
            .call(
                "music.musicasset.AlbumFavWrite",
                method,
                json!({ "v_albumId": [album_id] }),
                credential,
                Platform::Desktop,
            )
            .await
            .with_context(|| format!("无法修改专辑 {album_id} 的收藏状态"))?;
        check_favorite_result(&data, "v_failedAlbumId")
    }

    pub async fn set_playlist_favorite(
        &self,
        credential: &CredentialSession,
        diss_id: u64,
        favorite: bool,
    ) -> Result<()> {
        ensure!(diss_id != 0, "收藏歌单需要有效的歌单 ID");
        let current = credential.ensure_fresh().await?;
        let method = if favorite {
            "FavPlaylist"
        } else {
            "CancelFavPlaylist"
        };
        let data = self
            .call_with_session(
                "music.musicasset.PlaylistFavWrite",
                method,
                json!({
                    "uin": current.music_id.to_string(),
                    "v_playlistId": [diss_id],
                }),
                credential,
                &current,
                Platform::Desktop,
            )
            .await
            .with_context(|| format!("无法修改歌单 {diss_id} 的收藏状态"))?;
        check_favorite_result(&data, "v_failedPlaylistId")
    }

    pub async fn recommended_playlists(
        &self,
        credential: &CredentialSession,
        offset: u64,
        limit: u64,
    ) -> Result<SearchPage<UserPlaylist>> {
        let limit = limit.clamp(1, 100);
        let data = self
            .call(
                "music.playlist.PlaylistSquare",
                "GetRecommendFeed",
                json!({
                    "From": offset,
                    "Size": limit,
                }),
                credential,
                Platform::Desktop,
            )
            .await
            .context("无法加载 QQ 音乐推荐歌单")?;
        parse_recommended_playlist_page(&data, offset)
    }

    pub async fn radar_tracks(
        &self,
        credential: &CredentialSession,
        page: u64,
    ) -> Result<RadarTrackPage> {
        let page = page.max(1);
        let data = self
            .call(
                "music.recommend.TrackRelationServer",
                "GetRadarSong",
                json!({
                    "Page": page,
                    "ReqType": 0,
                    "FavSongs": [],
                    "EntranceSongs": [],
                }),
                credential,
                Platform::Desktop,
            )
            .await
            .context("无法加载 QQ 音乐专属雷达")?;
        let tracks = recommendation_tracks(&data, &["VecSongs", "vecSongs"])
            .context("QQ 音乐专属雷达数据格式发生了变化")?;
        let has_more =
            bool_field(&data, &["HasMore", "hasMore", "has_more"]).unwrap_or(!tracks.is_empty());
        Ok(RadarTrackPage {
            tracks,
            has_more,
            next_page: page.saturating_add(1),
        })
    }

    pub async fn guess_tracks(
        &self,
        credential: &CredentialSession,
        limit: u64,
    ) -> Result<Vec<Track>> {
        let data = self
            .call(
                "music.radioProxy.MbTrackRadioSvr",
                "get_radio_track",
                json!({
                    "id": 99,
                    "num": limit.clamp(1, 30),
                    "from": 0,
                    "scene": 0,
                    "song_ids": [],
                }),
                credential,
                Platform::Desktop,
            )
            .await
            .context("无法加载 QQ 音乐猜你喜欢")?;
        recommendation_tracks(&data, &["Tracks", "tracks"])
            .context("QQ 音乐猜你喜欢数据格式发生了变化")
    }

    pub async fn playlist_page(
        &self,
        credential: &CredentialSession,
        playlist: &UserPlaylist,
        offset: u64,
        limit: u64,
    ) -> Result<PlaylistPage> {
        let limit = limit.clamp(1, 100);
        let data = match &playlist.id {
            UserPlaylistId::Daily => {
                // 每日推荐属于当前账号的系统目录；按推荐流中的歌单 ID 读取可能只返回部分歌曲。
                let data = self.call(
                    "music.srfDissInfo.aiDissInfo", "uniform_get_Dissinfo",
                    json!({ "dirid": 202, "optype": 3, "tag": 1, "userinfo": 0, "pic_dpi": 300 }),
                    credential, Platform::Desktop,
                ).await.context("无法加载 QQ 音乐每日 30 首")?;
                return parse_daily_page(data, playlist);
            }
            UserPlaylistId::Chart { top_id, period } => {
                return self
                    .chart_page(credential, *top_id, period, offset, limit)
                    .await;
            }
            UserPlaylistId::Artist { mid } => {
                self.call(
                    "music.musichallSong.SongListInter",
                    "GetSingerSongList",
                    json!({
                        "singerMid": mid,
                        "begin": offset,
                        "num": limit,
                        "order": 1,
                    }),
                    credential,
                    Platform::Desktop,
                )
                .await
            }
            UserPlaylistId::Album { mid } => {
                self.call(
                    "music.musichallAlbum.AlbumSongList",
                    "GetAlbumSongList",
                    json!({
                        "albumMid": mid,
                        "begin": offset,
                        "num": limit,
                        "order": 2,
                    }),
                    credential,
                    Platform::Desktop,
                )
                .await
            }
            UserPlaylistId::Search { .. } => {
                bail!("搜索播放队列只能从本地缓存恢复")
            }
            UserPlaylistId::Recommendation { .. } => {
                bail!("推荐播放队列不使用歌单详情接口")
            }
            _ => {
                self.playlist_data(credential, &playlist.id, offset, limit)
                    .await
            }
        }
        .with_context(|| format!("无法加载 QQ 音乐媒体集合“{}”", playlist.title))?;
        parse_playlist_page(&data, playlist, offset)
    }

    pub async fn track_liked(&self, credential: &CredentialSession, mid: &str) -> Result<bool> {
        let data = self
            .call(
                "music.musicasset.SongFavRead",
                "IsSongFanByMid",
                json!({ "v_songMid": [mid] }),
                credential,
                Platform::Desktop,
            )
            .await
            .with_context(|| format!("无法读取歌曲 {mid} 的喜欢状态"))?;
        parse_track_liked(&data, mid).context("QQ 音乐喜欢状态响应格式发生了变化")
    }

    pub async fn set_track_liked(
        &self,
        credential: &CredentialSession,
        track: &Track,
        liked: bool,
    ) -> Result<()> {
        let song_id = track
            .song_id
            .with_context(|| format!("歌曲“{}”缺少数字 ID，无法修改喜欢状态", track.title))?;
        let method = if liked { "AddSonglist" } else { "DelSonglist" };
        let data = self
            .call(
                "music.musicasset.PlaylistDetailWrite",
                method,
                json!({
                    "dirId": 201,
                    "bFmtUtf8": true,
                    "v_songInfo": [{
                        "songId": song_id,
                    }],
                }),
                credential,
                Platform::Desktop,
            )
            .await
            .with_context(|| {
                format!(
                    "无法{}歌曲“{}”",
                    if liked { "喜欢" } else { "取消喜欢" },
                    track.title
                )
            })?;
        let ret_code = integer_field(&data, &["retCode", "ret_code"]).unwrap_or_default();
        if ret_code != 0 {
            bail!("QQ 音乐歌单写入接口返回错误码 {ret_code}");
        }
        Ok(())
    }

    async fn playlist_data(
        &self,
        credential: &CredentialSession,
        id: &UserPlaylistId,
        offset: u64,
        limit: u64,
    ) -> Result<Value> {
        let current = credential.ensure_fresh().await?;
        let (diss_id, dir_id, encrypted_uin) = match id {
            UserPlaylistId::Liked => (0, 201, Some(current.encrypted_uin.as_str())),
            UserPlaylistId::Created { tid, .. } => (*tid, 0, None),
            UserPlaylistId::Favorite { diss_id } | UserPlaylistId::Recommended { diss_id } => {
                (*diss_id, 0, None)
            }
            UserPlaylistId::Artist { .. }
            | UserPlaylistId::Daily
            | UserPlaylistId::Chart { .. }
            | UserPlaylistId::Album { .. }
            | UserPlaylistId::Search { .. }
            | UserPlaylistId::Recommendation { .. } => {
                bail!("该媒体集合不使用歌单详情接口")
            }
        };
        let mut param = json!({
            "disstid": diss_id,
            "dirid": dir_id,
            "tag": 1,
            "song_begin": offset,
            "song_num": limit.clamp(1, 100),
            "userinfo": 1,
            "orderlist": 1,
            "onlysonglist": 0,
        });
        if let Some(encrypted_uin) = encrypted_uin {
            param
                .as_object_mut()
                .expect("playlist params are always an object")
                .insert("enc_host_uin".to_owned(), encrypted_uin.into());
        }
        self.call_with_session(
            "music.srfDissInfo.DissInfo",
            "CgiGetDiss",
            param,
            credential,
            &current,
            Platform::Desktop,
        )
        .await
    }

    async fn fetch_encrypted_uin(&self, credential: &QqCredential) -> Result<String> {
        let response = self.fetch_legacy_profile(credential).await?;
        find_string_recursively(&response, &["encryptUin", "encrypt_uin"])
            .filter(|value| !value.trim().is_empty())
            .context("QQ 音乐用户资料没有包含加密用户标识")
    }

    async fn fetch_legacy_profile(&self, credential: &QqCredential) -> Result<Value> {
        self.client
            .get(PROFILE_URL)
            .header(COOKIE, credential.cookie())
            .header(REFERER, "https://y.qq.com/")
            .query(&[
                ("ct", "19".to_owned()),
                ("cv", "2201".to_owned()),
                ("format", "json".to_owned()),
                ("cid", "205360838".to_owned()),
                ("userid", credential.music_id.to_string()),
                ("uin", credential.music_id.to_string()),
                ("g_tk", hash33(&credential.music_key).to_string()),
                ("guid", credential.client_guid.clone()),
            ])
            .send()
            .await
            .context("QQ 音乐用户资料请求失败")?
            .error_for_status()
            .context("QQ 音乐用户资料接口拒绝了请求")?
            .json::<Value>()
            .await
            .context("QQ 音乐用户资料不是有效 JSON")
    }
}

fn parse_daily_page(data: Value, playlist: &UserPlaylist) -> Result<PlaylistPage> {
    #[derive(Deserialize)]
    struct DailySongs {
        #[serde(default)]
        code: i64,
        #[serde(default)]
        subcode: i64,
        #[serde(default)]
        songlist: Vec<Value>,
    }
    let data: DailySongs = serde_json::from_value(data).context("每日 30 首响应格式无效")?;
    ensure!(
        data.code == 0 && data.subcode == 0,
        "每日 30 首返回错误码 {} / {}",
        data.code,
        data.subcode
    );
    ensure!(!data.songlist.is_empty(), "QQ 音乐尚未返回今日推荐歌曲");
    let tracks = data
        .songlist
        .iter()
        .map(parse_track)
        .collect::<Result<Vec<_>>>()?;
    let total = tracks.len() as u64;
    let mut playlist = playlist.clone();
    playlist.track_count = total;
    Ok(PlaylistPage {
        playlist,
        tracks,
        total,
        has_more: false,
        next_offset: total,
    })
}

// 分页游标按服务端原始条目数前进；过滤无 mid 的歌曲不能改变分页位置。
fn parse_playlist_page(data: &Value, playlist: &UserPlaylist, offset: u64) -> Result<PlaylistPage> {
    let songs = find_array_recursively(data, &["songlist", "song_list"])
        .map(Vec::as_slice)
        .unwrap_or_default();
    let tracks = songs
        .iter()
        .filter(|value| {
            let value = value
                .get("songInfo")
                .or_else(|| value.get("track"))
                .or_else(|| value.get("Track"))
                .unwrap_or(value);
            string_field(value, &["mid", "songmid"]).is_some_and(|mid| !mid.is_empty())
        })
        .map(parse_track)
        .collect::<Result<Vec<_>>>()
        .with_context(|| format!("QQ 音乐歌单“{}”的数据格式发生了变化", playlist.title))?;
    let total = integer_field(data, &["total_song_num", "total", "totalNum", "total_num"])
        .unwrap_or_else(|| offset.saturating_add(songs.len() as u64));
    let next_offset = offset.saturating_add(songs.len() as u64);
    let has_more = bool_field(data, &["hasmore", "has_more"]).unwrap_or(next_offset < total)
        && !songs.is_empty();

    let mut resolved_playlist = playlist_from_detail(data, playlist.clone());
    if resolved_playlist.track_count == 0 {
        resolved_playlist.track_count = total;
    }
    Ok(PlaylistPage {
        playlist: resolved_playlist,
        tracks,
        total,
        has_more,
        next_offset,
    })
}

// 不同端点复用歌曲数据但包装和字段名不同；保留首个存在字段优先的规则。
pub(super) fn parse_track(value: &Value) -> Result<Track> {
    let wrapper = value;
    let value = wrapper
        .get("songInfo")
        .or_else(|| value.get("track"))
        .or_else(|| value.get("Track"))
        .unwrap_or(value);
    let mid = string_field(value, &["mid", "songmid"])
        .filter(|value| !value.is_empty())
        .context("歌曲缺少 mid")?;
    let title = string_field(value, &["title", "name"])
        .filter(|value| !value.is_empty())
        .context("歌曲缺少标题")?;

    let file = value.get("file").unwrap_or(&Value::Null);
    let media_mid =
        string_field(file, &["media_mid", "mediaMid"]).filter(|value| !value.is_empty());
    let standard_size_bytes = integer_field(file, &["size_128mp3", "size128"]);
    let high_size_bytes = integer_field(file, &["size_320mp3", "size320"]);
    let lossless_size_bytes = integer_field(file, &["size_flac", "sizeflac"]);
    let hi_res_size_bytes = integer_field(file, &["size_hires", "sizeHires"]);
    let sizes = first_field(file, &["size_new", "sizeNew"]).and_then(Value::as_array);
    let [
        master_size_bytes,
        atmos_stereo_size_bytes,
        atmos_surround_size_bytes,
    ] = [0, 1, 2].map(|index| integer_value(sizes?.get(index)?));
    let artist_values = value
        .get("singer")
        .or_else(|| value.get("singers"))
        .and_then(Value::as_array);
    let artists = artist_names(artist_values);
    let artist_details = artist_values
        .map(|artists| {
            artists
                .iter()
                .filter_map(|artist| {
                    let mid =
                        string_field(artist, &["singerMID", "singerMid", "singer_mid", "mid"])
                            .filter(|mid| !mid.trim().is_empty())?;
                    let name = string_field(artist, &["name", "title", "singerName"])
                        .filter(|name| !name.trim().is_empty())?;
                    let cover_url = string_field(artist, &["singerPic", "picUrl", "pic"])
                        .filter(|url| !url.trim().is_empty())
                        .map(force_https)
                        .or_else(|| singer_cover_url(&mid));
                    Some(SearchArtist {
                        mid,
                        name,
                        cover_url,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let album = value.get("album").unwrap_or(&Value::Null);
    let album_name = string_field(album, &["name", "title"]).unwrap_or_default();
    let album_mid = string_field(album, &["mid", "pmid", "albumMid", "albummid"])
        .or_else(|| string_field(value, &["albumMid", "albummid"]))
        .unwrap_or_default();
    let cover_url = string_field(album, &["coverUrl", "picUrl", "picurl"])
        .filter(|value| !value.is_empty())
        .map(force_https)
        .or_else(|| album_cover_url(&album_mid));

    Ok(Track {
        song_id: integer_field(value, &["id", "songid", "songId"]),
        singer_id: artist_values
            .and_then(|artists| artists.first())
            .and_then(|artist| integer_field(artist, &["id", "singerID", "singerId"])),
        song_type: integer_field(value, &["type", "songtype", "songType"]).unwrap_or_default(),
        mid,
        media_mid,
        standard_size_bytes,
        high_size_bytes,
        lossless_size_bytes,
        hi_res_size_bytes,
        atmos_stereo_size_bytes,
        atmos_surround_size_bytes,
        master_size_bytes,
        title,
        artists,
        artist_details,
        album: album_name,
        album_mid,
        cover_url,
        duration_seconds: integer_field(value, &["interval"]).unwrap_or_default(),
    })
}

fn recommendation_tracks(data: &Value, keys: &[&str]) -> Result<Vec<Track>> {
    let values = find_array_recursively(data, keys).context("推荐结果缺少歌曲列表")?;
    values.iter().map(parse_track).collect()
}

fn artist_names(artists: Option<&Vec<Value>>) -> String {
    artists
        .into_iter()
        .flatten()
        .filter_map(|artist| string_field(artist, &["name", "title"]))
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join(" / ")
}

fn parse_followed_artist(value: &Value) -> Option<SearchArtist> {
    let mid = string_field(value, &["MID"]).filter(|mid| !mid.trim().is_empty())?;
    let name = string_field(value, &["Name"]).filter(|name| !name.trim().is_empty())?;
    let cover_url = string_field(value, &["AvatarUrl"])
        .filter(|url| !url.trim().is_empty())
        .map(force_https);
    Some(SearchArtist {
        mid,
        name,
        cover_url,
    })
}

fn parse_favorite_album(value: &Value) -> Option<UserPlaylist> {
    let mut album = parse_search_album(value).ok()?.into_playlist();
    album.owner = artist_names(value["v_singer"].as_array());
    album.track_count = integer_field(value, &["songnum"]).unwrap_or_default();
    Some(album)
}

fn parse_created_playlist(value: &Value) -> Option<UserPlaylist> {
    let tid = integer_field(value, &["tid", "id", "dissid"])?;
    let dir_id = integer_field(value, &["dirId", "dirid"]).unwrap_or_default();
    if dir_id == 201 {
        return None;
    }
    parse_playlist_summary(value, UserPlaylistId::Created { tid, dir_id })
}

fn parse_favorite_playlist(value: &Value) -> Option<UserPlaylist> {
    let diss_id = integer_field(value, &["dissid", "tid", "id"])?;
    parse_playlist_summary(value, UserPlaylistId::Favorite { diss_id })
}

fn parse_recommended_playlist_page(data: &Value, offset: u64) -> Result<SearchPage<UserPlaylist>> {
    let entries = data
        .get("List")
        .and_then(Value::as_array)
        .context("推荐歌单结果缺少 List")?;
    let mut seen = HashSet::new();
    let items = entries
        .iter()
        .filter_map(|entry| {
            entry
                .get("Playlist")
                .and_then(|playlist| playlist.get("basic"))
        })
        .filter_map(parse_recommended_playlist)
        .filter(|playlist| seen.insert(playlist.id.clone()))
        .collect::<Vec<_>>();
    // 服务端游标可能跨过过滤/去重的条目，不能用最终 items 数量替代。
    let next_offset = integer_field(data, &["FromLimit", "fromLimit", "from_limit"])
        .unwrap_or_else(|| offset.saturating_add(entries.len() as u64));
    let has_more =
        bool_field(data, &["HasMore", "hasMore", "has_more"]).unwrap_or(!items.is_empty());
    Ok(SearchPage {
        items,
        has_more,
        next_offset,
    })
}

fn parse_recommended_playlist(value: &Value) -> Option<UserPlaylist> {
    let diss_id = integer_field(value, &["tid", "dissid", "dissId", "id"])?;
    let title = string_field(value, &["title", "dissname", "dissName", "name"])
        .filter(|title| !title.trim().is_empty())?;
    let cover_url = value
        .get("cover")
        .and_then(|cover| string_field(cover, &["default_url", "defaultUrl", "url"]))
        .or_else(|| string_field(value, &["imgurl", "imgUrl", "picUrl", "logo"]))
        .filter(|url| !url.trim().is_empty())
        .map(force_https);
    Some(UserPlaylist {
        id: UserPlaylistId::Recommended { diss_id },
        title,
        cover_url,
        description: string_field(value, &["desc", "description", "subtitle"]).unwrap_or_default(),
        owner: playlist_owner_name(value).unwrap_or_default(),
        owner_avatar_url: playlist_owner_avatar_url(value),
        track_count: integer_field(
            value,
            &[
                "song_cnt",
                "songNum",
                "songnum",
                "song_count",
                "total_song_num",
            ],
        )
        .unwrap_or_default(),
    })
}

fn parse_playlist_summary(value: &Value, id: UserPlaylistId) -> Option<UserPlaylist> {
    let title = string_field(value, &["dirName", "dirname", "dissname", "title", "name"])
        .filter(|value| !value.trim().is_empty())?;
    let cover_url = string_field(
        value,
        &["bigpicUrl", "picUrl", "picurl", "coverUrl", "logo"],
    )
    .filter(|value| !value.trim().is_empty())
    .map(force_https);
    Some(UserPlaylist {
        id,
        title,
        cover_url,
        description: string_field(value, &["desc", "description"]).unwrap_or_default(),
        owner: playlist_owner_name(value).unwrap_or_default(),
        owner_avatar_url: playlist_owner_avatar_url(value),
        track_count: integer_field(value, &["songNum", "songnum", "total_song_num"])
            .unwrap_or_default(),
    })
}

fn playlist_from_detail(data: &Value, fallback: UserPlaylist) -> UserPlaylist {
    let Some(info) = find_object_recursively(data, &["dirinfo", "info"]) else {
        return fallback;
    };
    let mut playlist =
        parse_playlist_summary(info, fallback.id.clone()).unwrap_or_else(|| fallback.clone());
    playlist.title = fallback.title;
    playlist.cover_url = fallback.cover_url.or(playlist.cover_url);
    if playlist.description.is_empty() {
        playlist.description = fallback.description;
    }
    if playlist.owner.is_empty() {
        playlist.owner = playlist_owner_name(data).unwrap_or(fallback.owner);
    }
    if playlist.owner_avatar_url.is_none() {
        playlist.owner_avatar_url = playlist_owner_avatar_url(data).or(fallback.owner_avatar_url);
    }
    if playlist.track_count == 0 {
        playlist.track_count = fallback.track_count;
    }
    playlist
}

pub(super) fn playlist_owner_name(value: &Value) -> Option<String> {
    const DIRECT_KEYS: &[&str] = &[
        "creatorName",
        "creator_name",
        "host_nick",
        "hostname",
        "nickname",
        "nick",
    ];
    const CREATOR_KEYS: &[&str] = &["name", "nickname", "nick", "host_nick", "hostname"];

    string_field(value, DIRECT_KEYS)
        .filter(|name| !name.trim().is_empty())
        .or_else(|| {
            find_object_recursively(value, &["creator", "creatorInfo", "creator_info"])
                .and_then(|creator| find_string_in_object(creator, CREATOR_KEYS))
                .filter(|name| !name.trim().is_empty())
        })
}

pub(super) fn playlist_owner_avatar_url(value: &Value) -> Option<String> {
    const AVATAR_KEYS: &[&str] = &[
        "avatar",
        "avatarUrl",
        "avatarurl",
        "avatar_url",
        "headurl",
        "headUrl",
        "head_url",
        "headpic",
        "headPic",
        "creatorAvatar",
        "creatorAvatarUrl",
    ];

    string_field(value, AVATAR_KEYS)
        .filter(|url| !url.trim().is_empty())
        .or_else(|| {
            find_object_recursively(value, &["creator", "creatorInfo", "creator_info"])
                .and_then(|creator| find_string_in_object(creator, AVATAR_KEYS))
                .filter(|url| !url.trim().is_empty())
        })
        .map(force_https)
}

pub(super) fn album_cover_url(album_mid: &str) -> Option<String> {
    (!album_mid.trim().is_empty()).then(|| {
        format!(
            "https://y.gtimg.cn/music/photo_new/T002R300x300M000{}.jpg?max_age=2592000",
            album_mid.trim()
        )
    })
}

pub(super) fn singer_cover_url(singer_mid: &str) -> Option<String> {
    (!singer_mid.trim().is_empty()).then(|| {
        format!(
            "https://y.gtimg.cn/music/photo_new/T001R300x300M000{}.jpg?max_age=2592000",
            singer_mid.trim()
        )
    })
}

pub(super) fn force_https(url: String) -> String {
    url.strip_prefix("http://")
        .map(|url| format!("https://{url}"))
        .or_else(|| url.strip_prefix("//").map(|url| format!("https://{url}")))
        .unwrap_or(url)
}

fn check_favorite_result(data: &Value, failed_key: &str) -> Result<()> {
    let result = integer_field(data, &["result"]).context("收藏响应缺少有效的 result")?;
    ensure!(result == 0, "QQ 音乐收藏接口返回错误码 {result}");
    let failed = &data[failed_key];
    ensure!(
        failed
            .as_array()
            .with_context(|| format!("收藏响应缺少有效的 {failed_key}"))?
            .is_empty(),
        "QQ 音乐未能修改收藏状态，失败的 ID 为 {failed}"
    );
    Ok(())
}

fn parse_track_liked(value: &Value, mid: &str) -> Option<bool> {
    value
        .get("m_fan")
        .and_then(Value::as_object)
        .and_then(|liked| liked.get(mid))
        .and_then(bool_value)
}

#[cfg(test)]
mod tests {
    use super::super::playback::playback_filename;
    use super::*;
    use crate::Quality;

    #[test]
    fn test_playlist_filtering_and_cursor() {
        let playlist = UserPlaylist::liked();
        let page = parse_playlist_page(&json!({
            "songlist": [{"title": "missing mid"}, {"songInfo": {"mid": "song", "title": "Song"}}, null],
            "total_song_num": 100
        }), &playlist, 20).unwrap();
        assert_eq!(
            (
                page.tracks.len(),
                page.next_offset,
                page.total,
                page.has_more
            ),
            (1, 23, 100, true)
        );

        let error = parse_playlist_page(
            &json!({
                "songlist": [{"mid": "song"}]
            }),
            &playlist,
            0,
        )
        .unwrap_err();
        assert!(format!("{error:#}").ends_with("歌曲缺少标题"));
        assert!(parse_track(&json!({"mid": null, "songmid": "other", "title": "Song"})).is_err());
    }

    #[test]
    fn parses_liked_track_and_preserves_media_mid() {
        let track = parse_track(&json!({
            "type": 13,
            "mid": "song-mid",
            "title": "A Song",
            "interval": 245,
            "singer": [
                { "name": "Artist A", "mid": "artist-a" },
                { "name": "Artist B", "mid": "artist-b" }
            ],
            "album": { "name": "Album", "mid": "album-mid" },
            "file": { "media_mid": "different-media-mid" }
        }))
        .unwrap();

        assert_eq!(track.mid, "song-mid");
        assert_eq!(track.song_type, 13);
        assert_eq!(track.media_mid.as_deref(), Some("different-media-mid"));
        assert_eq!(track.artists, "Artist A / Artist B");
        assert_eq!(
            track
                .artist_details
                .iter()
                .map(|artist| artist.mid.as_str())
                .collect::<Vec<_>>(),
            ["artist-a", "artist-b"]
        );
        let mut persisted_track = serde_json::to_value(&track).unwrap();
        persisted_track
            .as_object_mut()
            .unwrap()
            .remove("artist_details");
        let restored_track: Track = serde_json::from_value(persisted_track).unwrap();
        assert!(restored_track.artist_details.is_empty());
        assert_eq!(
            playback_filename(&track, Quality::High),
            "M800different-media-mid.mp3"
        );

        let track_without_media_mid = parse_track(&json!({
            "mid": "song-mid",
            "title": "A Song"
        }))
        .unwrap();
        assert_eq!(track_without_media_mid.media_mid, None);
        assert_eq!(
            playback_filename(&track_without_media_mid, Quality::High),
            "M800song-midsong-mid.mp3"
        );
    }

    #[test]
    fn test_followed_artist() {
        let artist = parse_followed_artist(&json!({
            "MID": "artist-mid", "EncUin": "account", "Name": "Artist",
            "AvatarUrl": "http://example.test/artist.jpg"
        }))
        .unwrap();
        assert_eq!(artist.mid, "artist-mid");
        assert_eq!(artist.name, "Artist");
        assert_eq!(
            artist.cover_url.as_deref(),
            Some("https://example.test/artist.jpg")
        );
        assert!(parse_followed_artist(&json!({"MID": "", "Name": "Unknown"})).is_none());
    }

    #[test]
    fn test_favorite_album() {
        let album = parse_favorite_album(&json!({
            "id": 12, "mid": "album-mid", "name": "Album", "songnum": 7,
            "v_singer": [{"name": "A"}, {"name": "B"}]
        }))
        .unwrap();
        assert_eq!(
            album.id,
            UserPlaylistId::Album {
                mid: "album-mid".into()
            }
        );
        assert_eq!(album.owner, "A / B");
        assert_eq!(album.track_count, 7);
    }

    #[test]
    fn test_favorite_result() {
        for key in ["v_failedPlaylistId", "v_failedAlbumId"] {
            assert!(check_favorite_result(&json!({"result": 0, (key): []}), key).is_ok());
            for data in [
                json!({"result": 1, (key): []}),
                json!({"result": 0, (key): [4_270_386_076_u64]}),
                json!({"result": 0}),
            ] {
                assert!(check_favorite_result(&data, key).is_err());
            }
        }
    }

    #[test]
    fn parses_track_liked_response() {
        assert_eq!(
            parse_track_liked(&json!({ "m_fan": { "song-mid": true } }), "song-mid"),
            Some(true)
        );
        assert_eq!(
            parse_track_liked(&json!({ "m_fan": { "song-mid": 0 } }), "song-mid"),
            Some(false)
        );
    }

    #[test]
    fn parses_recommendation_track_wrappers_and_list_casing() {
        let radar = recommendation_tracks(
            &json!({
                "VecSongs": [{
                    "Track": {
                        "mid": "radar-mid",
                        "title": "Radar Song",
                        "interval": 180
                    }
                }]
            }),
            &["VecSongs", "vecSongs"],
        )
        .unwrap();
        assert_eq!(radar[0].mid, "radar-mid");

        let guess = recommendation_tracks(
            &json!({
                "tracks": [{
                    "track": {
                        "mid": "guess-mid",
                        "title": "Guess Song",
                        "interval": 200
                    }
                }]
            }),
            &["Tracks", "tracks"],
        )
        .unwrap();
        assert_eq!(guess[0].mid, "guess-mid");
    }

    #[test]
    fn only_zero_file_metadata_rules_out_a_quality() {
        let missing = parse_track(&json!({
            "mid": "missing-files",
            "title": "Missing Files",
            "file": {
                "size_128mp3": 0,
                "size_320mp3": 0,
                "size_flac": 0,
                "size_hires": 0,
                "size_new": [0, 0, 0]
            }
        }))
        .unwrap();
        let available = parse_track(&json!({
            "mid": "available-files",
            "title": "Available Files",
            "file": {
                "size_128mp3": 4_000_000,
                "size_320mp3": 10_000_000,
                "size_flac": 30_000_000,
                "size_hires": 42_000_000,
                "size_new": [80_000_000, 50_000_000, 70_000_000]
            }
        }))
        .unwrap();
        let unknown = parse_track(&json!({
            "mid": "unknown-files",
            "title": "Unknown Files"
        }))
        .unwrap();

        for quality in Quality::ALL {
            assert!(!missing.metadata_allows_quality(quality));
            assert!(available.metadata_allows_quality(quality));
            assert!(unknown.metadata_allows_quality(quality));
        }
    }

    #[test]
    fn test_preferred_quality_from_metadata() {
        let mut track = parse_track(&json!({
            "mid": "song",
            "title": "Song",
            "file": { "size_flac": 30_000_000, "size_new": [0, 0, 0] }
        }))
        .unwrap();
        // 缺失的 Hi-Res 大小不是零，不能因无损有缓存就提前降级。
        assert_eq!(
            track.preferred_quality_from_metadata(Quality::Master),
            Some(Quality::HiRes)
        );
        track.hi_res_size_bytes = Some(0);
        assert_eq!(
            track.preferred_quality_from_metadata(Quality::Master),
            Some(Quality::Lossless)
        );
        assert_eq!(
            track.preferred_quality_from_metadata(Quality::High),
            Some(Quality::High)
        );
    }

    #[test]
    fn maps_advanced_quality_sizes_from_size_new_indices() {
        let track = parse_track(&json!({
            "mid": "advanced-files",
            "title": "Advanced Files",
            "file": {
                "size_new": [80_000_000, 0, 70_000_000]
            }
        }))
        .unwrap();

        assert_eq!(track.master_size_bytes, Some(80_000_000));
        assert_eq!(track.atmos_stereo_size_bytes, Some(0));
        assert_eq!(track.atmos_surround_size_bytes, Some(70_000_000));
        assert!(track.metadata_allows_quality(Quality::Master));
        assert!(!track.metadata_allows_quality(Quality::AtmosStereo));
        assert!(track.metadata_allows_quality(Quality::AtmosSurround));
    }

    #[test]
    fn normalizes_qq_image_urls_to_https() {
        assert_eq!(
            force_https("//y.gtimg.cn/music/photo.jpg".to_owned()),
            "https://y.gtimg.cn/music/photo.jpg"
        );
        assert_eq!(
            force_https("http://y.gtimg.cn/music/photo.jpg".to_owned()),
            "https://y.gtimg.cn/music/photo.jpg"
        );
    }

    #[test]
    fn playlist_detail_preserves_the_summary_title() {
        let fallback = UserPlaylist {
            id: UserPlaylistId::Created { tid: 30, dir_id: 0 },
            title: "amtoaer的每日30首".to_owned(),
            cover_url: None,
            description: String::new(),
            owner: "amtoaer".to_owned(),
            owner_avatar_url: None,
            track_count: 30,
        };

        let playlist = playlist_from_detail(
            &json!({
                "dirinfo": {
                    "dirName": "的今日私享",
                    "desc": "每日更新",
                    "songNum": 30
                }
            }),
            fallback,
        );

        assert_eq!(playlist.title, "amtoaer的每日30首");
        assert_eq!(playlist.description, "每日更新");
        assert_eq!(playlist.track_count, 30);
    }

    #[test]
    fn test_daily_page() {
        let playlist = UserPlaylist {
            id: UserPlaylistId::Daily,
            title: "每日 30 首".to_owned(),
            ..UserPlaylist::liked()
        };
        let page = parse_daily_page(
            json!({"code": 0, "subcode": 0, "total": 99,
                "songlist": [{"mid": "A", "title": "Song A"}, {"mid": "B", "title": "Song B"}]
            }),
            &playlist,
        )
        .unwrap();
        assert_eq!(page.playlist.id, UserPlaylistId::Daily);
        assert_eq!(page.playlist.title, "每日 30 首");
        assert_eq!(page.playlist.track_count, 2);
        assert_eq!(page.total, 2);
        assert_eq!(page.next_offset, 2);
        assert!(!page.has_more);
        assert_eq!(page.tracks[1].mid, "B");
        assert!(parse_daily_page(json!({"code": 100}), &playlist).is_err());
        assert!(parse_daily_page(json!({"songlist": []}), &playlist).is_err());
    }

    #[test]
    fn playlist_detail_only_fills_a_missing_summary_cover() {
        let detail = json!({
            "dirinfo": {
                "dirName": "今日歌单",
                "bigpicUrl": "http://example.test/detail.jpg"
            }
        });
        let mut summary = UserPlaylist {
            id: UserPlaylistId::Recommended { diss_id: 30 },
            title: "今日歌单".to_owned(),
            cover_url: Some("https://example.test/summary.jpg".to_owned()),
            description: String::new(),
            owner: String::new(),
            owner_avatar_url: None,
            track_count: 30,
        };

        let playlist = playlist_from_detail(&detail, summary.clone());
        assert_eq!(
            playlist.cover_url.as_deref(),
            Some("https://example.test/summary.jpg")
        );

        summary.cover_url = None;
        let playlist = playlist_from_detail(&detail, summary);
        assert_eq!(
            playlist.cover_url.as_deref(),
            Some("https://example.test/detail.jpg")
        );
    }

    #[test]
    fn parses_recommended_playlist_page_and_server_cursor() {
        let page = parse_recommended_playlist_page(
            &json!({
                "List": [{
                    "Playlist": {
                        "basic": {
                            "tid": "4270386076",
                            "title": "每日30首",
                            "cover": { "default_url": "http://example.test/daily.jpg" },
                            "creator": {
                                "nick": "amtoaer",
                                "head_url": "http://example.test/avatar.jpg"
                            },
                            "song_cnt": 30
                        }
                    }
                }],
                "HasMore": 1,
                "FromLimit": 10
            }),
            0,
        )
        .unwrap();

        assert_eq!(page.items.len(), 1);
        assert_eq!(
            page.items[0].id,
            UserPlaylistId::Recommended {
                diss_id: 4_270_386_076
            }
        );
        assert_eq!(page.items[0].title, "每日30首");
        assert_eq!(
            page.items[0].cover_url.as_deref(),
            Some("https://example.test/daily.jpg")
        );
        assert_eq!(page.items[0].owner, "amtoaer");
        assert_eq!(page.items[0].track_count, 30);
        assert!(page.has_more);
        assert_eq!(page.next_offset, 10);
    }

    #[test]
    fn extracts_encrypted_uin_from_nested_response() {
        let value = json!({
            "profile": {
                "creator": {
                    "encrypt_uin": "opaque-user-id"
                }
            }
        });
        assert_eq!(
            find_string_recursively(&value, &["encryptUin", "encrypt_uin"]),
            Some("opaque-user-id".to_owned())
        );
    }
}
