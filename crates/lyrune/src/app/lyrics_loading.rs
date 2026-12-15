//! 歌词的内存/磁盘缓存及后台刷新；解析在 lyrics，显示与动画在 lyrics_view。

use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, WeakEntity};
use hashbrown::HashMap;
use lru::LruCache;
use lyrune_api::{CredentialSession, ProtocolClient, Track};
use lyrune_lyrics::{ParsedLyrics, parse_lyrics};
use tokio::sync::mpsc;

use super::playback::Playback;
use super::unix_timestamp_secs;
use crate::lyrics_cache::LyricDiskCache;
use crate::runtime::RUNTIME;

const LYRIC_MEMORY_CAPACITY: NonZeroUsize = NonZeroUsize::new(64).unwrap();
const LYRIC_CACHE_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);

#[derive(Clone)]
pub(super) struct MemoryLyrics {
    pub(super) parsed: Arc<ParsedLyrics>,
    fetched_at_secs: u64,
}

impl MemoryLyrics {
    fn is_fresh(&self, now_secs: u64) -> bool {
        now_secs.saturating_sub(self.fetched_at_secs) < LYRIC_CACHE_TTL.as_secs()
    }
}

pub(super) struct LyricsCache {
    disk: Option<LyricDiskCache>,
    pub(super) adopted: LruCache<String, MemoryLyrics>,
    pending: HashMap<String, MemoryLyrics>,
    pub(super) loading: HashSet<String>,
    pub(super) errors: LruCache<String, String>,
}

impl LyricsCache {
    pub(super) fn new(disk: Option<LyricDiskCache>) -> Self {
        Self {
            disk,
            adopted: LruCache::new(LYRIC_MEMORY_CAPACITY),
            pending: HashMap::new(),
            loading: HashSet::new(),
            errors: LruCache::new(LYRIC_MEMORY_CAPACITY),
        }
    }

    fn adopt(&mut self, mid: &str, lyrics: MemoryLyrics) {
        if let Some((removed, _)) = self.adopted.push(mid.to_owned(), lyrics) {
            self.pending.remove(&removed);
        }
    }

    fn adopt_pending(&mut self, mid: &str) -> bool {
        let Some(pending) = self.pending.remove(mid) else {
            return false;
        };
        self.adopt(mid, pending);
        true
    }

    fn apply(&mut self, mid: &str, event: LyricLoadEvent, is_current: bool) -> bool {
        match event {
            LyricLoadEvent::Disk { lyrics, fresh } => {
                self.errors.pop(mid);
                self.adopt(mid, lyrics);
                if !fresh {
                    return false;
                }
            }
            LyricLoadEvent::Network(result) => match result {
                Ok(lyrics) => {
                    self.errors.pop(mid);
                    // 当前曲的时间轴保持不变；后台刷新期间缓存也可能已被淘汰。
                    if is_current && let Some(cached) = self.adopted.get_mut(mid) {
                        if cached.parsed == lyrics.parsed {
                            cached.fetched_at_secs = lyrics.fetched_at_secs;
                            self.pending.remove(mid);
                        } else {
                            self.pending.insert(mid.to_owned(), lyrics);
                        }
                    } else {
                        self.adopt(mid, lyrics);
                    }
                }
                Err(error) if !self.adopted.contains(mid) => {
                    self.errors.put(mid.to_owned(), format!("{error:#}"));
                }
                Err(_) => {
                    self.errors.pop(mid);
                }
            },
            LyricLoadEvent::Interrupted => {}
        }
        self.loading.remove(mid);
        true
    }
}

enum LyricLoadEvent {
    Disk { lyrics: MemoryLyrics, fresh: bool },
    Network(anyhow::Result<MemoryLyrics>),
    Interrupted,
}

impl LyricsCache {
    pub(super) fn ensure_track_lyrics(
        &mut self,
        client: ProtocolClient,
        credential: CredentialSession,
        track: Arc<Track>,
        current_is_same_track: bool,
        playback: WeakEntity<Playback>,
        cx: &mut Context<Self>,
    ) {
        let mid = &track.mid;
        if mid.is_empty() {
            return;
        }

        if !current_is_same_track && self.adopt_pending(mid) {
            cx.notify();
        }
        let cached = self.adopted.get(mid);
        let now = unix_timestamp_secs();
        if cached.is_some_and(|lyrics| lyrics.is_fresh(now))
            || current_is_same_track
                && self
                    .pending
                    .get(mid)
                    .is_some_and(|lyrics| lyrics.is_fresh(now))
            || !self.loading.insert(mid.clone())
        {
            return;
        }

        let had_cached = cached.is_some();
        self.errors.pop(mid);
        cx.notify();

        let disk_cache = self.disk.clone();
        let (sender, mut receiver) = mpsc::channel(2);
        let mid = mid.clone();
        drop(RUNTIME.spawn(async move {
            // 先显示磁盘缓存；过期缓存也可用，网络失败时仍保留已有歌词。
            if !had_cached
                && let Some(cache) = disk_cache.as_ref()
                && let Ok(Some(cached)) = cache.load(&track.mid).await
            {
                let fresh = cached.is_fresh(unix_timestamp_secs(), LYRIC_CACHE_TTL);
                let lyrics = MemoryLyrics {
                    parsed: Arc::new(parse_lyrics(
                        &cached.lyrics.lyric,
                        cached.lyrics.trans_lyric.as_deref(),
                        cached.lyrics.roma_lyric.as_deref(),
                    )),
                    fetched_at_secs: cached.fetched_at_secs,
                };
                if sender
                    .send(LyricLoadEvent::Disk { lyrics, fresh })
                    .await
                    .is_err()
                {
                    return;
                }
                if fresh {
                    return;
                }
            }

            let result = match client.lyrics(&credential, &track).await {
                Ok(result) => {
                    let fetched_at_secs = unix_timestamp_secs();
                    if let Some(cache) = disk_cache.as_ref() {
                        let _ = cache.save(fetched_at_secs, &result).await;
                    }
                    Ok(MemoryLyrics {
                        parsed: Arc::new(parse_lyrics(
                            &result.lyric,
                            result.trans_lyric.as_deref(),
                            result.roma_lyric.as_deref(),
                        )),
                        fetched_at_secs,
                    })
                }
                Err(error) => Err(error),
            };
            let _ = sender.send(LyricLoadEvent::Network(result)).await;
        }));

        cx.spawn(async move |this, cx| {
            loop {
                let event = receiver.recv().await.unwrap_or(LyricLoadEvent::Interrupted);
                let finished = this.update(cx, |this, cx| {
                    // 页面和歌词缓存都可能比请求活得更久；是否正在播放以播放实体为准。
                    let is_current = playback
                        .read_with(cx, |playback, _| {
                            playback.state.track().is_some_and(|track| {
                                this.adopted.promote(&track.mid);
                                this.errors.promote(&track.mid);
                                track.mid == mid
                            })
                        })
                        .unwrap_or(false);
                    let finished = this.apply(&mid, event, is_current);
                    cx.notify();
                    finished
                });
                if finished.unwrap_or(true) {
                    break;
                }
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cached(text: &str, fetched_at_secs: u64) -> MemoryLyrics {
        MemoryLyrics {
            parsed: Arc::new(parse_lyrics(text, None, None)),
            fetched_at_secs,
        }
    }

    #[test]
    fn test_refresh_keeps_current_lyrics() {
        let mut cache = LyricsCache::new(None);
        let old = cached("[00:01.00]old", 1);
        cache.loading.insert("song".to_owned());
        cache.apply(
            "song",
            LyricLoadEvent::Disk {
                lyrics: old.clone(),
                fresh: false,
            },
            true,
        );
        assert!(cache.loading.contains("song"));

        let changed = cached("[00:02.00]changed", 2);
        cache.apply("song", LyricLoadEvent::Network(Ok(changed.clone())), true);
        assert!(!cache.loading.contains("song"));
        assert!(Arc::ptr_eq(
            &cache.adopted.peek("song").unwrap().parsed,
            &old.parsed
        ));
        assert_eq!(cache.pending["song"].parsed, changed.parsed);

        // 相同内容只刷新时间，不替换当前渲染持有的 Arc，并清除之前待采用的不同内容。
        cache.apply(
            "song",
            LyricLoadEvent::Network(Ok(cached("[00:01.00]old", 3))),
            true,
        );
        assert_eq!(cache.adopted.peek("song").unwrap().fetched_at_secs, 3);
        assert!(Arc::ptr_eq(
            &cache.adopted.peek("song").unwrap().parsed,
            &old.parsed
        ));
        assert!(!cache.pending.contains_key("song"));

        cache.apply("song", LyricLoadEvent::Network(Ok(changed.clone())), true);
        assert!(cache.adopt_pending("song"));
        assert_eq!(cache.adopted.peek("song").unwrap().parsed, changed.parsed);
        assert!(!cache.adopt_pending("song"));
    }

    #[test]
    fn test_interrupted_lyric_refresh() {
        let mut cache = LyricsCache::new(None);
        cache.loading.insert("song".to_owned());
        let old = cached("[00:01.00]old", 1);
        let disk = LyricLoadEvent::Disk {
            lyrics: old.clone(),
            fresh: false,
        };
        assert!(!cache.apply("song", disk, true));
        assert!(cache.apply("song", LyricLoadEvent::Interrupted, true));
        assert!(Arc::ptr_eq(
            &cache.adopted.peek("song").unwrap().parsed,
            &old.parsed
        ));
        assert!(cache.loading.insert("song".to_owned()));
    }

    #[test]
    fn test_lyric_eviction() {
        let mut cache = LyricsCache::new(None);
        let lyrics = cached("[00:01.00]old", 1);
        cache.adopt("old", lyrics.clone());
        cache.adopt("current", lyrics.clone());
        cache.apply(
            "old",
            LyricLoadEvent::Network(Ok(cached("[00:02.00]new", 2))),
            true,
        );
        cache.adopted.promote("current");
        for i in 1..LYRIC_MEMORY_CAPACITY.get() {
            cache.adopt(&i.to_string(), lyrics.clone());
        }
        assert!(cache.adopted.contains("current"));
        assert!(!cache.adopted.contains("old"));
        assert!(!cache.adopt_pending("old"));
    }

    #[test]
    fn test_lyric_cache_failure_and_background_result() {
        let mut cache = LyricsCache::new(None);
        cache.loading.insert("song".to_owned());
        cache.apply(
            "song",
            LyricLoadEvent::Network(Err(anyhow::anyhow!("offline"))),
            true,
        );
        assert_eq!(
            cache.errors.get("song").map(String::as_str),
            Some("offline")
        );
        assert!(!cache.loading.contains("song"));

        let old = cached("[00:01.00]old", 1);
        cache.loading.insert("song".to_owned());
        cache.apply(
            "song",
            LyricLoadEvent::Disk {
                lyrics: old.clone(),
                fresh: true,
            },
            false,
        );
        assert!(!cache.loading.contains("song"));
        assert!(!cache.errors.contains("song"));
        cache.apply(
            "song",
            LyricLoadEvent::Network(Err(anyhow::anyhow!("offline"))),
            true,
        );
        assert!(Arc::ptr_eq(
            &cache.adopted.peek("song").unwrap().parsed,
            &old.parsed
        ));
        assert!(!cache.errors.contains("song"));

        let changed = cached("[00:02.00]changed", 2);
        cache.apply("song", LyricLoadEvent::Network(Ok(changed.clone())), false);
        assert_eq!(cache.adopted.peek("song").unwrap().parsed, changed.parsed);
        assert!(!cache.pending.contains_key("song"));
    }
}
