//! 音源解析、解码准备和播放控制；队列组成在 queue，外部状态同步在 playback_sync。

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use gpui::{Context, Entity, EventEmitter};
use lyrune_api::{CredentialSession, PlaybackOption, PlaylistPage, ProtocolClient, Quality, Track};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::cache::{AudioCache, PreparedStream};
use crate::player::{AudioPlayer, PreparedPlayback};
use crate::runtime::RUNTIME;
use crate::settings::{
    AppSettings, CdnCacheStore, PersistedPlayback, PersistedQueueContinuation, RepeatMode,
};

use super::account::Account;
use super::lyrics_loading::LyricsCache;
use super::navigation::SharedPlaylistResource;
#[cfg(target_os = "linux")]
use super::playback_sync::{duration_micros, mpris_track_id};
use super::playlists::PlaylistPageKey;
use super::preferences::Preferences;
use super::queue::PlaybackQueue;
use crate::singleflight::SingleFlight;
#[cfg(target_os = "linux")]
use crate::{inhibit::InhibitHandle, mpris::MprisHandle};

const CDN_REFRESH_RETRY: Duration = Duration::from_secs(60);
const TRACK_PRESENTATION_TIMEOUT: Duration = Duration::from_millis(450);
const MIN_REPORT_DURATION: Duration = Duration::from_secs(5);

enum SourceEnd {
    Reload,
    Finish,
}

struct ListeningSession {
    track: Arc<Track>,
    credential: CredentialSession,
    pending_recent_id: Option<u64>,
    played: Duration,
}

impl ListeningSession {
    fn new(track: Arc<Track>, credential: CredentialSession) -> Self {
        Self {
            pending_recent_id: track.song_id.filter(|&id| id != 0),
            track,
            credential,
            played: Duration::ZERO,
        }
    }
}

pub(crate) struct Playback {
    pub(super) state: PlaybackState,
    reports: TaskTracker,
    report_cancel: CancellationToken,
    pub(super) account: Entity<Account>,
    pub(super) preferences: Entity<Preferences>,
    pub(super) lyrics: Entity<LyricsCache>,
    pub(super) audio_cache: Option<AudioCache>,
    cdn_maintenance: Option<JoinHandle<()>>,
    audio_cache_maintenance: Option<JoinHandle<()>>,
    pub(super) protocol_client: Option<ProtocolClient>,
    pub(super) playlist_page_requests: SingleFlight<PlaylistPageKey, PlaylistPage>,
    pub(super) background_tick_wake: Option<mpsc::Sender<()>>,
    #[cfg(target_os = "linux")]
    pub(super) mpris: Option<MprisHandle>,
    #[cfg(target_os = "linux")]
    pub(super) inhibit: Option<InhibitHandle>,
    #[cfg(target_os = "linux")]
    pub(super) last_mpris_position_sync: Instant,
}

pub(super) enum PlaybackEvent {
    TrackStarted {
        mid: String,
        duration: Duration,
        position: Duration,
        generation: u64,
    },
    #[cfg(target_os = "linux")]
    Stopped,
    PlayBrowsedTrack,
    CloseQualityMenu,
    QualityOptionsLoaded(Result<(), String>),
    #[cfg(target_os = "linux")]
    VolumeChanged(f32),
    PlaylistLoaded(SharedPlaylistResource),
    Error(String),
}

impl EventEmitter<PlaybackEvent> for Playback {}

impl Playback {
    pub(super) fn new(
        state: PlaybackState,
        account: Entity<Account>,
        preferences: Entity<Preferences>,
        lyrics: Entity<LyricsCache>,
        audio_cache: Option<AudioCache>,
        protocol_client: Option<ProtocolClient>,
        playlist_page_requests: SingleFlight<PlaylistPageKey, PlaylistPage>,
    ) -> Self {
        Self {
            state,
            reports: TaskTracker::new(),
            report_cancel: CancellationToken::new(),
            account,
            preferences,
            lyrics,
            audio_cache,
            cdn_maintenance: None,
            audio_cache_maintenance: None,
            protocol_client,
            playlist_page_requests,
            background_tick_wake: None,
            #[cfg(target_os = "linux")]
            mpris: None,
            #[cfg(target_os = "linux")]
            inhibit: None,
            #[cfg(target_os = "linux")]
            last_mpris_position_sync: Instant::now(),
        }
    }

    pub(super) fn start_cdn_maintenance(&mut self) {
        if let Some(task) = self.cdn_maintenance.take() {
            task.abort();
        }
        let Some(client) = self.protocol_client.clone() else {
            return;
        };
        self.cdn_maintenance = Some(RUNTIME.spawn(async move {
            loop {
                let delay = client.cdn_refresh_delay().await;
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                match client.refresh_cdn().await {
                    Ok(cache) => {
                        let _ =
                            tokio::task::spawn_blocking(move || CdnCacheStore::save(&cache)).await;
                    }
                    Err(_) => tokio::time::sleep(CDN_REFRESH_RETRY).await,
                }
            }
        }));
    }

    pub(super) fn start_audio_cache_maintenance(&mut self) {
        if let Some(task) = self.audio_cache_maintenance.take() {
            task.abort();
        }
        let Some(cache) = self.audio_cache.clone() else {
            return;
        };
        self.audio_cache_maintenance = Some(RUNTIME.spawn(async move {
            let _ = cache.maintain().await;
        }));
    }

    pub(super) fn finish_background_tasks(&mut self) {
        if let Some(task) = self.cdn_maintenance.take() {
            task.abort();
        }
        if let Some(task) = self.audio_cache_maintenance.take() {
            task.abort();
        }
        if self.reports.close() && !self.reports.is_empty() {
            RUNTIME.block_on(async {
                let _ = tokio::time::timeout(Duration::from_secs(2), self.reports.wait()).await;
            });
        }
    }

    // 退出账号先失效并停止设备，撤销凭据后才清空可见状态。
    pub(super) fn invalidate_session(&mut self) {
        self.state.queue_generation = self.state.queue_generation.wrapping_add(1);
        self.state.load.invalidate();
        self.cancel_history_sync();
        self.stop_source(SourceEnd::Finish);
    }

    pub(super) fn clear_session(&mut self, cx: &mut Context<Self>) {
        self.state.queue = None;
        self.state.queue_version = self.state.queue_version.wrapping_add(1);
        self.state.recommendation_loading = false;
        self.state.waiting_for_recommendation = false;
        self.state.current_track = None;
        self.state.load.clear();
        self.state.started = false;
        self.wake_playback_tick();
        self.state.location = None;
        self.state.active_quality = self.preferences.read(cx).settings.playback_quality;
        self.state.available_qualities.clear();
        self.state.position = Duration::ZERO;
        self.clear_persisted_playback(cx);
        #[cfg(target_os = "linux")]
        {
            self.sync_mpris(false, cx);
            self.sync_inhibit();
        }
        cx.notify();
    }

    pub(super) fn notify_error(&self, message: impl Into<String>, cx: &mut Context<Self>) {
        cx.emit(PlaybackEvent::Error(message.into()));
    }
}

// 播放会话独立于当前浏览页和窗口控件；关闭窗口后仍由应用实体持有。
pub(super) struct PlaybackState {
    pub(super) audio: Option<Arc<AudioPlayer>>,
    pub(super) queue: Option<PlaybackQueue>,
    pub(super) queue_generation: u64,
    // 队列歌曲或播放顺序变化时递增；播放队列面板据此按需同步，不在每次渲染时复制队列。
    pub(super) queue_version: u64,
    pub(super) snapshot_queue_version: Option<u64>,
    // loading 可在当前歌曲播放时预取；waiting 表示已到队尾，结果到达后需要续播。
    pub(super) recommendation_loading: bool,
    pub(super) waiting_for_recommendation: bool,
    // 属于播放队列，不是当前页面表格中的行号。
    pub(super) current_track: Option<usize>,
    pub(super) load: PlaybackLoad,
    // 表示音源已装入播放器；暂停时仍为 true，用于区分暂停与尚未开始/已经停止。
    pub(super) started: bool,
    listening: Option<ListeningSession>,
    pub(super) location: Option<PlaybackLocation>,
    // 记录回退后实际采用的音质；用户偏好保存在 settings.playback_quality。
    pub(super) active_quality: Quality,
    pub(super) available_qualities: Vec<Quality>,
    pub(super) position: Duration,
    pub(super) shuffle: bool,
    pub(super) repeat_mode: RepeatMode,
    pub(super) pending_restore: Option<PersistedPlayback>,
    pub(super) last_persisted_at: Instant,
}

impl PlaybackState {
    pub(super) fn new(audio: Option<Arc<AudioPlayer>>, settings: &AppSettings) -> Self {
        Self {
            audio,
            queue: None,
            queue_generation: 0,
            queue_version: 0,
            snapshot_queue_version: None,
            recommendation_loading: false,
            waiting_for_recommendation: false,
            current_track: None,
            load: PlaybackLoad::default(),
            started: false,
            listening: None,
            location: None,
            active_quality: settings.playback_quality,
            available_qualities: Vec::new(),
            position: Duration::ZERO,
            shuffle: settings.shuffle,
            repeat_mode: settings.repeat_mode,
            pending_restore: settings.current_playback.clone(),
            last_persisted_at: Instant::now(),
        }
    }

    fn take_recent_play(&mut self, elapsed: Duration) -> Option<(u64, CredentialSession)> {
        let session = self.listening.as_mut()?;
        if !self.started || session.played + elapsed < MIN_REPORT_DURATION {
            return None;
        }
        Some((
            session.pending_recent_id.take()?,
            session.credential.clone(),
        ))
    }

    fn end_source(&mut self, played: Duration, end: SourceEnd) -> Option<ListeningSession> {
        if std::mem::take(&mut self.started)
            && let Some(session) = &mut self.listening
        {
            session.played += played;
        }
        match end {
            SourceEnd::Reload => None,
            SourceEnd::Finish => self
                .listening
                .take()
                .filter(|session| session.played >= MIN_REPORT_DURATION),
        }
    }

    pub(super) fn replace_queue(&mut self, queue: PlaybackQueue) -> u64 {
        // 队列补全与音源加载有不同的寿命；换队列不代替随后 start_playback 的音源失效。
        self.queue_generation = self.queue_generation.wrapping_add(1);
        self.recommendation_loading = false;
        self.waiting_for_recommendation = false;
        self.queue = Some(queue);
        self.queue_version = self.queue_version.wrapping_add(1);
        self.queue_generation
    }

    pub(super) fn restore_queue(
        &mut self,
        restore: PersistedPlayback,
    ) -> Option<(usize, Duration)> {
        let index = restore
            .queue_tracks
            .iter()
            .position(|track| track.mid == restore.track_mid)?;
        let resume_at = restore.resume_position(restore.queue_tracks[index].duration_seconds);
        let shuffle_order = restore.queue_shuffle_order.filter(|order| {
            let mut sorted = order.clone();
            sorted.sort_unstable();
            sorted.into_iter().eq(0..restore.queue_tracks.len())
        });
        let mut queue = PlaybackQueue {
            playlist_id: restore.playlist_id,
            tracks: restore.queue_tracks,
            modified: restore.queue_modified,
            continuation: restore.queue_continuation,
            shuffle_order,
        };
        queue.set_shuffle(self.shuffle, Some(index));
        self.pending_restore = None;
        self.replace_queue(queue);
        Some((index, resume_at))
    }

    pub(super) fn track(&self) -> Option<&Track> {
        self.track_arc().map(Arc::as_ref)
    }

    pub(super) fn track_arc(&self) -> Option<&Arc<Track>> {
        self.queue.as_ref()?.tracks.get(self.current_track?)
    }

    pub(super) fn set_shuffle(&mut self, enabled: bool) {
        self.shuffle = enabled;
        if let Some(queue) = &mut self.queue {
            let shuffled = queue.shuffle_order.is_some();
            queue.set_shuffle(enabled, self.current_track);
            if queue.shuffle_order.is_some() != shuffled {
                self.queue_version = self.queue_version.wrapping_add(1);
            }
        }
    }

    pub(super) fn next_track(&self, automatic: bool) -> Option<usize> {
        let index = self.current_track?;
        let queue = self.queue.as_ref()?;
        queue.tracks.get(index)?;
        if automatic && self.repeat_mode == RepeatMode::One {
            return Some(index);
        }
        let can_extend = queue
            .continuation
            .is_some_and(PersistedQueueContinuation::can_load_more);
        queue.adjacent_index(index, 1, self.repeat_mode == RepeatMode::All && !can_extend)
    }

    pub(super) fn previous_track(&self) -> Option<usize> {
        let index = self.current_track?;
        let queue = self.queue.as_ref()?;
        queue.tracks.get(index)?;
        if self.position >= Duration::from_secs(3) {
            return Some(index);
        }
        queue.adjacent_index(index, -1, self.repeat_mode == RepeatMode::All)
    }

    pub(super) fn duration(&self) -> Option<Duration> {
        self.track()
            .map(|track| Duration::from_secs(track.duration_seconds))
    }

    pub(super) fn is_advancing(&self) -> bool {
        self.started
            && self.load.track.is_none()
            && self.audio.as_deref().is_some_and(AudioPlayer::is_playing)
    }

    pub(super) fn snapshot_position_ms(&mut self) -> u64 {
        // 加载/停止时设备时钟可能仍属于上一音源；保存显式位置，不能用设备位置覆盖。
        if self.load.track.is_none()
            && self.started
            && let Some(audio) = &self.audio
        {
            self.position = audio.position();
        }
        self.position.as_millis().min(u64::MAX as u128) as u64
    }

    pub(super) fn snapshot(&mut self, account_id: u64) -> Option<PersistedPlayback> {
        let position_ms = self.snapshot_position_ms();
        let queue = self.queue.as_ref()?;
        let track = queue.tracks.get(self.current_track?)?;
        self.snapshot_queue_version = Some(self.queue_version);
        Some(PersistedPlayback {
            account_id,
            playlist_id: queue.playlist_id.clone(),
            track_mid: track.mid.clone(),
            position_ms,
            queue_tracks: queue.tracks.clone(),
            queue_modified: queue.modified,
            queue_continuation: queue.continuation,
            queue_shuffle_order: queue.shuffle_order.clone(),
        })
    }
}

#[derive(Default)]
pub(super) struct PlaybackLoad {
    generation: u64,
    pub(super) cancel: CancellationToken,
    presentation: Option<(Instant, oneshot::Sender<()>)>,
    // 属于播放队列，不是当前页面表格中的行号。
    pub(super) track: Option<usize>,
    // 加载中再次切换音质时沿用原来的播放意图，此时不能从已停止的音频设备推断。
    pub(super) autoplay: bool,
    pub(super) loading_qualities: bool,
}

impl PlaybackLoad {
    // 停止和退出需要先失效，再停止设备，最后清除加载标记。
    pub(super) fn invalidate(&mut self) -> u64 {
        std::mem::take(&mut self.cancel).cancel();
        self.loading_qualities = false;
        self.presentation = None;
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    pub(super) fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }

    pub(super) fn wait_for_presentation(&mut self, now: Instant) -> oneshot::Receiver<()> {
        let (ready, presented) = oneshot::channel();
        self.presentation = Some((now + TRACK_PRESENTATION_TIMEOUT, ready));
        presented
    }

    pub(super) fn pending_presentation(&self) -> Option<(u64, Instant)> {
        self.presentation
            .as_ref()
            .map(|(deadline, _)| (self.generation, *deadline))
    }

    pub(super) fn present(&mut self, generation: u64) {
        if self.is_current(generation)
            && let Some((_, ready)) = self.presentation.take()
        {
            let _ = ready.send(());
        }
    }

    pub(super) fn clear(&mut self) {
        // 保留版本，不能用 Default 重置；重新登录后的新请求仍须排除退出前的结果。
        self.track = None;
        self.autoplay = false;
    }
}

#[derive(Clone)]
pub(super) struct PlaybackLocation {
    pub(super) track_mid: String,
    pub(super) quality: Quality,
    pub(super) options: Vec<PlaybackOption>,
}

async fn prepare_playback_option(
    audio_cache: &AudioCache,
    option: &PlaybackOption,
    track: &Track,
    cancel: &CancellationToken,
) -> anyhow::Result<PreparedStream> {
    let urls = option.urls().map(str::to_owned).collect::<Vec<_>>();
    if option.encrypted {
        let ekey = option.ekey.as_deref().context("QQ 音乐加密音源缺少 ekey")?;
        audio_cache
            .prepare_encrypted(urls, ekey, track, option.quality, cancel)
            .await
    } else {
        audio_cache
            .prepare_with_fallbacks(urls, track, option.quality, cancel)
            .await
    }
}

enum PlaybackLoadEvent {
    ResolvingOptions,
    Options(Vec<Quality>),
    Finished(anyhow::Result<(PreparedPlayback, PlaybackLocation, Vec<Quality>)>),
}

// 只准备音源，不读取或修改界面状态；返回后仍由 GPUI 接收端检查播放版本。
#[allow(clippy::too_many_arguments)]
async fn prepare_playback(
    audio_cache: &AudioCache,
    client: &ProtocolClient,
    credential: &CredentialSession,
    track: &Track,
    desired_quality: Quality,
    resume_at: Duration,
    mut options: Vec<PlaybackOption>,
    sender: &mpsc::Sender<PlaybackLoadEvent>,
    cancel: &CancellationToken,
) -> anyhow::Result<(PreparedPlayback, PlaybackLocation, Vec<Quality>)> {
    // 只检查元数据允许的首选档；本地存在较低档不能证明账号拿不到更高音质。
    let mut cached = match track.preferred_quality_from_metadata(desired_quality) {
        Some(quality) => audio_cache
            .prepare_cached(track, quality, cancel)
            .await?
            .map(|stream| (quality, stream)),
        None => None,
    };
    let mut retried = false;
    loop {
        // 旧地址可能已过期；复用失败后重新解析音源，再尝试当前可用的音质。
        let reused = if let Some(hit) = cached.take() {
            Some(hit)
        } else if let Some(option) = options
            .iter()
            .find(|option| option.quality == desired_quality)
        {
            prepare_playback_option(audio_cache, option, track, cancel)
                .await
                .ok()
                .map(|stream| (desired_quality, stream))
        } else {
            None
        };
        let (quality, stream, available_qualities) = if let Some((quality, stream)) = reused {
            let available = if options.is_empty() {
                vec![quality]
            } else {
                options.iter().map(|option| option.quality).collect()
            };
            (quality, stream, available)
        } else {
            anyhow::ensure!(!cancel.is_cancelled(), "音源准备已取消");
            let _ = sender.send(PlaybackLoadEvent::ResolvingOptions).await;
            // 音源解析可能同时刷新账号凭据；让该请求完成，但不再为失效的播放启动下载。
            options = client.playback_options(credential, track).await?;
            anyhow::ensure!(!cancel.is_cancelled(), "音源准备已取消");
            let mut available_qualities = options
                .iter()
                .map(|option| option.quality)
                .collect::<Vec<_>>();
            let _ = sender
                .send(PlaybackLoadEvent::Options(available_qualities.clone()))
                .await;
            let candidates = Quality::fallback_order(&available_qualities, desired_quality);
            let mut prepared = None;
            let mut last_error = None;
            for quality in candidates {
                anyhow::ensure!(!cancel.is_cancelled(), "音源准备已取消");
                let Some(option) = options.iter().find(|option| option.quality == quality) else {
                    continue;
                };
                let stream_result =
                    prepare_playback_option(audio_cache, option, track, cancel).await;
                match stream_result {
                    Ok(stream) => {
                        prepared = Some((quality, stream));
                        break;
                    }
                    Err(error) => {
                        available_qualities.retain(|candidate| *candidate != quality);
                        last_error = Some(error.context(format!(
                            "“{}”的{}音源不可用",
                            track.title,
                            quality.label()
                        )));
                    }
                }
            }
            let (quality, stream) = prepared.ok_or_else(|| {
                last_error.unwrap_or_else(|| anyhow::anyhow!("QQ 音乐没有返回当前账号可播放的音质"))
            })?;
            (quality, stream, available_qualities)
        };
        anyhow::ensure!(!cancel.is_cancelled(), "音源准备已取消");
        let key = stream.source.complete_key().map(str::to_owned);
        let playback = PreparedPlayback::prepare(stream, resume_at, cancel).await;
        if let Err(error) = &playback
            && let Some(key) = key
            && PreparedPlayback::invalid_audio(error)
        {
            audio_cache.invalidate(&key, cancel).await?;
            if !retried {
                retried = true;
                continue;
            }
        }
        return Ok((
            playback?,
            PlaybackLocation {
                track_mid: track.mid.clone(),
                quality,
                options,
            },
            available_qualities,
        ));
    }
}

impl Playback {
    pub(super) fn cancel_history_sync(&mut self) {
        self.state.listening = None;
        std::mem::take(&mut self.report_cancel).cancel();
    }

    fn spawn_report(&self, task: impl Future<Output = ()> + Send + 'static) {
        drop(self.reports.spawn_on(
            self.report_cancel.clone().run_until_cancelled_owned(task),
            RUNTIME.handle(),
        ));
    }

    pub(super) fn report_recent_play(&mut self, elapsed: Duration) {
        let Some((song_id, credential)) = self.state.take_recent_play(elapsed) else {
            return;
        };
        let Some(client) = self.protocol_client.clone() else {
            return;
        };
        self.spawn_report(async move {
            let _ = client.report_recent_play(&credential, song_id).await;
        });
    }

    fn stop_source(&mut self, end: SourceEnd) {
        let played = self
            .state
            .audio
            .as_deref()
            .map(AudioPlayer::stop)
            .unwrap_or_default();
        // 两次后台 tick 之间达到门槛就切歌时，补记最近播放。
        self.report_recent_play(played);
        let Some(session) = self.state.end_source(played, end) else {
            return;
        };
        if session.track.song_id.is_none_or(|id| id == 0) {
            return;
        }
        let (Some(client), Some(location)) = (self.protocol_client.clone(), &self.state.location)
        else {
            return;
        };
        let quality = location.quality;
        let url = location
            .options
            .iter()
            .find(|option| option.quality == quality)
            .map(|option| option.url.clone());
        self.spawn_report(async move {
            let _ = client
                .report_playback(
                    &session.credential,
                    &session.track,
                    quality,
                    url.as_deref(),
                    session.played,
                )
                .await;
        });
    }

    pub(super) fn shutdown(&mut self) {
        self.state.load.invalidate();
        self.stop_source(SourceEnd::Finish);
        self.state.audio.take();
    }

    pub(super) fn start_playback(
        &mut self,
        index: usize,
        resume_at: Duration,
        reload_quality: Option<Quality>,
        autoplay: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(credential) = self.account.read(cx).credential.clone() else {
            self.notify_error("请先登录 QQ 音乐", cx);
            cx.notify();
            return;
        };
        let Some(track) = self
            .state
            .queue
            .as_ref()
            .and_then(|queue| queue.tracks.get(index))
            .cloned()
        else {
            return;
        };
        let Some(audio_cache) = self.audio_cache.clone() else {
            self.notify_error("音频缓存不可用，无法创建播放流", cx);
            cx.notify();
            return;
        };
        if self.state.audio.is_none() {
            self.notify_error("没有可用的音频输出设备", cx);
            cx.notify();
            return;
        }
        let Some(client) = self.protocol_client.clone() else {
            self.notify_error("QQ 音乐客户端不可用", cx);
            cx.notify();
            return;
        };

        let desired_quality = if let Some(quality) = reload_quality {
            // 拖动和切换音质只替换音源；即使回到零点，也不是一次新的播放。
            self.stop_source(SourceEnd::Reload);
            quality
        } else {
            self.stop_source(SourceEnd::Finish);
            let settings = &self.preferences.read(cx).settings;
            if settings.sync_playback_history {
                self.state.listening =
                    Some(ListeningSession::new(track.clone(), credential.clone()));
            }
            settings.playback_quality
        };
        let same_track = (self.state.current_track == Some(index)
            && self.state.load.track.is_some())
            || self
                .state
                .location
                .as_ref()
                .is_some_and(|location| location.track_mid == track.mid);
        if !same_track {
            self.state.available_qualities.clear();
            cx.emit(PlaybackEvent::CloseQualityMenu);
        }
        let reused_options = self
            .state
            .location
            .as_ref()
            .filter(|location| location.track_mid == track.mid)
            .map(|location| location.options.clone())
            .unwrap_or_default();

        let current_is_same_track = self
            .state
            .track()
            .is_some_and(|current| current.mid == track.mid);
        let playback = cx.weak_entity();
        self.lyrics.update(cx, |lyrics, cx| {
            lyrics.ensure_track_lyrics(
                client.clone(),
                credential.clone(),
                track.clone(),
                current_is_same_track,
                playback,
                cx,
            );
        });
        let generation = self.state.load.invalidate();
        let presentation = self
            .state
            .load
            .wait_for_presentation(cx.background_executor().now());
        self.state.current_track = Some(index);
        self.state.set_shuffle(self.state.shuffle);
        self.state.load.track = Some(index);
        self.state.load.autoplay = autoplay;
        self.wake_playback_tick();
        self.state.position = resume_at;
        cx.emit(PlaybackEvent::TrackStarted {
            mid: track.mid.clone(),
            duration: Duration::from_secs(track.duration_seconds),
            position: resume_at,
            generation,
        });
        self.state.waiting_for_recommendation = false;
        self.persist_current_playback(cx);

        #[cfg(target_os = "linux")]
        self.sync_mpris(!same_track && !resume_at.is_zero(), cx);
        #[cfg(target_os = "linux")]
        self.sync_inhibit();
        cx.notify();
        self.maybe_load_queue_recommendations(false, cx);

        let track_title = track.title.clone();
        let (sender, mut receiver) = mpsc::channel(1);
        let cancel = self.state.load.cancel.clone();
        drop(RUNTIME.spawn(async move {
            let result = prepare_playback(
                &audio_cache,
                &client,
                &credential,
                &track,
                desired_quality,
                resume_at,
                reused_options,
                &sender,
                &cancel,
            )
            .await;
            if !cancel.is_cancelled() {
                let _ = sender.send(PlaybackLoadEvent::Finished(result)).await;
            }
        }));

        cx.spawn(async move |this, cx| {
            let mut presentation = Some(presentation);
            while let Some(event) = receiver.recv().await {
                let finished = matches!(&event, PlaybackLoadEvent::Finished(_));
                if finished
                    && let Some(presented) = presentation.take()
                    && presented.await.is_err()
                {
                    break;
                }
                #[cfg(target_os = "linux")]
                let seeked = matches!(&event, PlaybackLoadEvent::Finished(Ok(_)));
                let _ = this.update(cx, |this, cx| {
                    // 切歌、切音质或停止后，旧任务仍可能发来结果；不能据此替换当前音源。
                    if !this.state.load.is_current(generation) {
                        return;
                    }
                    match event {
                        // 保留有界通道中的事件，以及下方的列表同步和界面通知。
                        PlaybackLoadEvent::ResolvingOptions => {}
                        PlaybackLoadEvent::Options(available_qualities) => {
                            this.state.available_qualities = available_qualities;
                        }
                        PlaybackLoadEvent::Finished(result) => {
                            this.state.load.clear();
                            let playback_result = match result {
                                Ok((playback, location, available_qualities)) => {
                                    let quality = location.quality;
                                    this.state.location = Some(location);
                                    this.state.active_quality = quality;
                                    this.state.available_qualities = available_qualities;
                                    this.state
                                        .audio
                                        .as_ref()
                                        .context("音频输出设备不可用")
                                        .and_then(|audio| audio.replace(playback, autoplay))
                                        .map_err(|error| {
                                            format!("播放歌曲“{}”失败：{error:#}", track_title)
                                        })
                                }
                                Err(error) => {
                                    Err(format!("获取歌曲“{}”失败：{error:#}", track_title))
                                }
                            };
                            match playback_result {
                                Ok(()) => {
                                    if let Some(audio) = &this.state.audio {
                                        audio.set_volume(this.preferences.read(cx).settings.volume);
                                    }
                                    this.state.started = true;
                                    this.wake_playback_tick();
                                }
                                Err(error) => {
                                    this.notify_error(error, cx);
                                    this.play_next(false, cx);
                                }
                            }
                        }
                    }

                    #[cfg(target_os = "linux")]
                    if finished {
                        this.sync_mpris(seeked, cx);
                        this.sync_inhibit();
                    }
                    cx.notify();
                });
                if finished {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        if self.state.load.track.is_some() {
            return;
        }
        let Some(index) = self.state.current_track else {
            cx.emit(PlaybackEvent::PlayBrowsedTrack);
            return;
        };
        let Some(audio) = &self.state.audio else {
            return;
        };
        if !self.state.started || audio.is_empty() {
            self.start_playback(index, Duration::ZERO, None, true, cx);
            return;
        }
        audio.toggle();
        self.wake_playback_tick();
        self.persist_current_playback(cx);

        #[cfg(target_os = "linux")]
        self.sync_mpris(false, cx);
        #[cfg(target_os = "linux")]
        self.sync_inhibit();
        cx.notify();
    }

    #[cfg(target_os = "linux")]
    pub(super) fn play(&mut self, cx: &mut Context<Self>) {
        if self.state.load.track.is_some() {
            return;
        }
        let Some(index) = self.state.current_track else {
            cx.emit(PlaybackEvent::PlayBrowsedTrack);
            return;
        };
        let Some(audio) = &self.state.audio else {
            return;
        };
        if !self.state.started || audio.is_empty() {
            self.start_playback(index, Duration::ZERO, None, true, cx);
        } else if !audio.is_playing() {
            self.toggle_playback(cx);
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn pause_playback(&mut self, cx: &mut Context<Self>) {
        if self.state.load.track.is_none()
            && self
                .state
                .audio
                .as_deref()
                .is_some_and(AudioPlayer::is_playing)
        {
            self.toggle_playback(cx);
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn stop_playback(&mut self, cx: &mut Context<Self>) {
        if self.state.current_track.is_none() {
            return;
        }
        self.state.load.invalidate();
        self.stop_source(SourceEnd::Finish);
        self.state.load.clear();
        self.wake_playback_tick();
        self.state.position = Duration::ZERO;
        cx.emit(PlaybackEvent::Stopped);
        self.persist_current_playback(cx);

        self.sync_mpris(false, cx);
        self.sync_inhibit();
        cx.notify();
    }

    pub(super) fn seek_to(&mut self, target: Duration, cx: &mut Context<Self>) {
        let Some(index) = self.state.current_track else {
            return;
        };
        let target = self
            .state
            .duration()
            .map_or(target, |duration| target.min(duration));
        let autoplay = self
            .state
            .audio
            .as_deref()
            .is_some_and(AudioPlayer::is_playing);
        self.start_playback(index, target, Some(self.state.active_quality), autoplay, cx);
        #[cfg(target_os = "linux")]
        self.sync_mpris(true, cx);
        #[cfg(target_os = "linux")]
        self.sync_inhibit();
    }

    pub(super) fn seek_by_shortcut(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.state.load.track.is_some() || !self.state.started {
            return;
        }
        let Some(duration) = self.state.duration() else {
            return;
        };
        let position = self
            .state
            .audio
            .as_deref()
            .map_or(self.state.position, AudioPlayer::position);
        let step = Duration::from_secs(5);
        let target = if forward {
            position
                .saturating_add(step)
                .min(duration.saturating_sub(Duration::from_millis(1)))
        } else {
            position.saturating_sub(step)
        };
        if target != position {
            self.seek_to(target, cx);
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn seek_by(&mut self, offset_micros: i64, cx: &mut Context<Self>) {
        if self.state.load.track.is_some() || !self.state.started {
            return;
        }
        let Some(duration) = self.state.duration() else {
            return;
        };
        let position = self
            .state
            .audio
            .as_deref()
            .map(AudioPlayer::position)
            .unwrap_or(self.state.position);
        let target_micros = duration_micros(position) as i128 + offset_micros as i128;
        let target_micros = target_micros.clamp(0, i64::MAX as i128) as i64;
        if target_micros >= duration_micros(duration) {
            self.play_next(false, cx);
        } else {
            self.seek_to(Duration::from_micros(target_micros as u64), cx);
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn set_mpris_position(
        &mut self,
        track_id: &str,
        position_micros: i64,
        cx: &mut Context<Self>,
    ) {
        if self.state.load.track.is_some() || !self.state.started {
            return;
        }
        let Some(track) = self.state.track() else {
            return;
        };
        if track_id != mpris_track_id(&track.mid) || position_micros < 0 {
            return;
        }
        let duration_micros = track
            .duration_seconds
            .saturating_mul(1_000_000)
            .min(i64::MAX as u64) as i64;
        if position_micros >= duration_micros {
            return;
        }
        self.seek_to(Duration::from_micros(position_micros as u64), cx);
    }

    pub(super) fn play_previous(&mut self, cx: &mut Context<Self>) {
        let Some(previous) = self.state.previous_track() else {
            return;
        };
        if self.state.position >= Duration::from_secs(3) {
            self.seek_to(Duration::ZERO, cx);
            return;
        }
        self.start_playback(previous, Duration::ZERO, None, true, cx);
    }

    pub(super) fn play_next(&mut self, automatic: bool, cx: &mut Context<Self>) {
        if self.state.current_track.is_none() {
            return;
        }
        let continuation = self
            .state
            .queue
            .as_ref()
            .and_then(|queue| queue.continuation);
        let can_extend = continuation.is_some_and(PersistedQueueContinuation::can_load_more);
        if let Some(next) = self.state.next_track(automatic) {
            self.start_playback(next, Duration::ZERO, None, true, cx);
            return;
        }

        self.state.load.invalidate();
        self.stop_source(SourceEnd::Finish);
        self.state.load.clear();
        self.wake_playback_tick();
        if can_extend {
            self.state.waiting_for_recommendation = true;
            self.maybe_load_queue_recommendations(true, cx);
        } else {
            self.state.position = self.state.duration().unwrap_or_default();
        }
        self.persist_current_playback(cx);
        #[cfg(target_os = "linux")]
        self.sync_mpris(false, cx);
        #[cfg(target_os = "linux")]
        self.sync_inhibit();
        cx.notify();
    }

    pub(super) fn set_volume(&mut self, volume: f32, cx: &mut Context<Self>) {
        let volume = volume.clamp(0., 1.);
        if self.preferences.read(cx).settings.volume == volume {
            return;
        }
        self.preferences.update(cx, |preferences, _| {
            preferences.settings.volume = volume;
            if volume > 0. {
                preferences.settings.last_nonzero_volume = volume;
            }
        });
        if let Some(audio) = &self.state.audio {
            audio.set_volume(volume);
        }
        #[cfg(target_os = "linux")]
        if let Some(mpris) = &self.mpris {
            mpris.update_volume(volume);
        }
    }

    pub(super) fn load_quality_options(&mut self, cx: &mut Context<Self>) {
        if self.state.load.loading_qualities || self.state.load.track.is_some() {
            return;
        }
        let Some(track) = self.state.track_arc().cloned() else {
            return;
        };
        if !self
            .state
            .location
            .as_ref()
            .is_some_and(|location| location.track_mid == track.mid && location.options.is_empty())
        {
            return;
        }
        let (Some(client), Some(credential)) = (
            self.protocol_client.clone(),
            self.account.read(cx).credential.clone(),
        ) else {
            return;
        };
        let generation = self.state.load.generation;
        self.state.load.loading_qualities = true;
        let task = RUNTIME.spawn(async move { client.playback_options(&credential, &track).await });
        cx.spawn(async move |this, cx| {
            let result = task
                .await
                .context("音质查询任务异常退出")
                .and_then(|result| result);
            let _ = this.update(cx, |this, cx| {
                if !this.state.load.is_current(generation) {
                    return;
                }
                this.state.load.loading_qualities = false;
                let Some(location) = &mut this.state.location else {
                    return;
                };
                let result = match result {
                    Ok(options) if !options.is_empty() => {
                        this.state.available_qualities =
                            options.iter().map(|option| option.quality).collect();
                        location.options = options;
                        Ok(())
                    }
                    Ok(_) => Err("QQ 音乐没有返回当前账号可播放的音质".to_owned()),
                    Err(error) => Err(format!("获取可用音质失败：{error:#}")),
                };
                cx.emit(PlaybackEvent::QualityOptionsLoaded(result));
            });
        })
        .detach();
    }

    pub(super) fn set_playback_quality(&mut self, quality: Quality, cx: &mut Context<Self>) {
        if !self.state.available_qualities.contains(&quality) {
            return;
        }
        cx.emit(PlaybackEvent::CloseQualityMenu);
        if self.preferences.read(cx).settings.playback_quality != quality {
            self.preferences.update(cx, |preferences, cx| {
                preferences.settings.playback_quality = quality;
                cx.notify();
            });
            self.preferences.read(cx).save();
        }
        if self.state.active_quality == quality {
            cx.notify();
            return;
        }
        let Some(index) = self.state.current_track else {
            cx.notify();
            return;
        };
        let loading = self.state.load.track.is_some();
        let autoplay = if loading {
            self.state.load.autoplay
        } else {
            self.state
                .audio
                .as_deref()
                .is_some_and(AudioPlayer::is_playing)
        };
        let resume_at = if loading {
            self.state.position
        } else {
            self.state
                .audio
                .as_deref()
                .map(AudioPlayer::position)
                .unwrap_or(self.state.position)
        };
        self.start_playback(index, resume_at, Some(quality), autoplay, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn test_listening_session() -> anyhow::Result<()> {
        let mut state = PlaybackState::new(None, &AppSettings::default());
        let track = serde_json::from_value(serde_json::json!({
            "song_id": 42, "mid": "song", "title": "Song", "artists": "", "album": "", "album_mid": "", "duration_seconds": 180
        }))?;
        let credential = CredentialSession::new(serde_json::from_value(serde_json::json!({
            "music_id": 1, "music_key": "", "refresh_token": "", "refresh_key": "", "login_type": 2
        }))?);
        state.listening = Some(ListeningSession::new(Arc::new(track), credential));
        state.position = Duration::from_secs(60);
        state.started = true;
        assert!(state.take_recent_play(Duration::ZERO).is_none());
        let elapsed = Duration::from_secs(5);
        assert_eq!(state.take_recent_play(elapsed).unwrap().0, 42);
        for _ in 0..4 {
            state.started = true;
            assert!(state.take_recent_play(elapsed).is_none());
            assert!(
                state
                    .end_source(Duration::from_secs(175), SourceEnd::Reload)
                    .is_none()
            );
            // 上一次跳转尚未装入新音源时再次拖动，设备仍可能返回旧时钟。
            assert!(
                state
                    .end_source(Duration::from_secs(175), SourceEnd::Reload)
                    .is_none()
            );
        }
        state.started = true;
        let report = state
            .end_source(Duration::from_secs(180), SourceEnd::Finish)
            .unwrap();
        assert_eq!(report.played, Duration::from_secs(880));
        assert!(
            state
                .end_source(Duration::from_secs(180), SourceEnd::Finish)
                .is_none()
        );
        state.listening = Some(ListeningSession::new(
            report.track.clone(),
            report.credential.clone(),
        ));
        assert!(state.take_recent_play(elapsed).is_none());
        state.started = true;
        let short = Duration::from_millis(4999);
        assert!(state.take_recent_play(short).is_none());
        assert!(state.end_source(short, SourceEnd::Finish).is_none());
        assert!(state.listening.is_none());

        state.listening = Some(ListeningSession::new(report.track, report.credential));
        state.started = true;
        assert!(
            state
                .end_source(Duration::from_secs(2), SourceEnd::Reload)
                .is_none()
        );
        state.started = true;
        let remaining = Duration::from_secs(3);
        assert_eq!(state.take_recent_play(remaining).unwrap().0, 42);
        let report = state.end_source(remaining, SourceEnd::Finish).unwrap();
        assert_eq!(report.played, Duration::from_secs(5));
        Ok(())
    }

    #[tokio::test]
    async fn test_cached_playback() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("lyrune-playback-{}", rand::random::<u64>()));
        let cache = AudioCache::with_root(root.clone())?;
        let client = ProtocolClient::new()?;
        let credential = CredentialSession::new(serde_json::from_value(serde_json::json!({
            "music_id": 1, "music_key": "", "refresh_token": "", "refresh_key": "", "login_type": 2
        }))?);
        // 一旦请求播放地址，凭据检查立即失败，不访问真实服务。
        credential.revoke();
        let mut track: Track = serde_json::from_value(serde_json::json!({
            "mid": "song", "title": "Song", "artists": "", "album": "", "album_mid": "",
            "duration_seconds": 1, "high_size_bytes": 4170, "lossless_size_bytes": 0,
            "hi_res_size_bytes": 0, "atmos_stereo_size_bytes": 0,
            "atmos_surround_size_bytes": 0, "master_size_bytes": 0
        }))?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/song.mp3", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let mut frame = [0u8; 417];
            frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
            for body in [vec![0; 4170], frame.repeat(10)] {
                let (mut socket, _) = listener.accept().await?;
                let mut reader = BufReader::new(&mut socket);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut request).await? > 0);
                }
                assert!(request.starts_with("GET "));
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 4170\r\nConnection: close\r\n\r\n",
                    )
                    .await?;
                socket.write_all(&body).await?;
            }
            Ok::<_, std::io::Error>(())
        });
        let mut source = cache.prepare(&url, &track, Quality::High).await?.source;
        tokio::task::spawn_blocking(move || source.read_to_end(&mut Vec::new())).await??;
        let cancel = CancellationToken::new();
        let (sender, mut events) = mpsc::channel(1);
        let option = PlaybackOption {
            quality: Quality::High,
            url,
            fallback_urls: vec![],
            encrypted: false,
            ekey: None,
        };
        let prepare = async |track: &Track, quality, options| {
            prepare_playback(
                &cache,
                &client,
                &credential,
                track,
                quality,
                Duration::ZERO,
                options,
                &sender,
                &cancel,
            )
            .await
        };
        // 首次命中的完整文件已损坏，重试应使用已有地址补回文件。
        drop(prepare(&track, Quality::High, vec![option]).await?);
        server.await??;
        let (_, location, available) = prepare(&track, Quality::Master, Vec::new()).await?;
        assert_eq!(location.quality, Quality::High);
        assert!(location.options.is_empty());
        assert_eq!(available, [Quality::High]);
        assert!(events.try_recv().is_err());

        track.lossless_size_bytes = None;
        assert!(prepare(&track, Quality::Master, Vec::new()).await.is_err());
        assert!(matches!(
            events.try_recv(),
            Ok(PlaybackLoadEvent::ResolvingOptions)
        ));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
