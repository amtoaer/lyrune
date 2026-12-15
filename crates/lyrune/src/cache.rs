use std::collections::HashSet;
use std::convert::Infallible;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, anyhow, bail};
use bytes::Bytes;
use directories::ProjectDirs;
use futures_util::{Stream, StreamExt as _};
use hashbrown::HashMap;
use lyrune_api::{Quality, Track};
use lyrune_decrypt::{DecryptReader, QmcCipher};
use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, HeaderMap, IF_RANGE,
    LAST_MODIFIED, RANGE, REFERER,
};
use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use stream_download::source::{SourceStream, StreamOutcome};
use stream_download::storage::StorageProvider;
use stream_download::{Settings, StreamDownload};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use tokio_util::sync::CancellationToken;
use xxhash_rust::xxh3::xxh3_128;

const CACHE_SCHEMA_VERSION: u32 = 1;
const CACHE_INDEX_SCHEMA_VERSION: u32 = 1;
const CACHE_INDEX_FILE: &str = "index.json";
const CACHE_INDEX_TEMP_FILE: &str = "index.json.tmp";
const CACHE_INDEX_FLUSH_DELAY: Duration = Duration::from_secs(3);
const BYTES_PER_GB: u64 = 1_000_000_000;
const MIN_PREFETCH_BYTES: u64 = 256 * 1024;
const MAX_PREFETCH_BYTES: u64 = 4 * 1024 * 1024;
const PREFETCH_SECONDS: u64 = 6;
const PREFIX_PROBE_BYTES: u64 = 64 * 1024;
const CDN_RESPONSE_TIMEOUT: Duration = Duration::from_secs(8);
const QQ_REFERER: &str = "https://y.qq.com/";

type CacheKeyLock = Arc<AsyncMutex<()>>;
type ByteStream = Box<dyn Stream<Item = io::Result<Bytes>> + Unpin + Send + Sync>;
type StreamingSource = StreamDownload<CacheStorageProvider>;
type EncryptedSource = DecryptReader<BufReader<File>>;
type EncryptedStreamingSource = DecryptReader<StreamingSource>;

#[derive(Clone, Copy)]
enum EncryptedFormat {
    Flac,
    Ogg,
}

impl EncryptedFormat {
    fn from_url(url: &str) -> Self {
        if url
            .split('?')
            .next()
            .is_some_and(|path| path.ends_with(".mgg"))
        {
            Self::Ogg
        } else {
            Self::Flac
        }
    }

    const fn hint(self) -> &'static str {
        match self {
            Self::Flac => "flac",
            Self::Ogg => "ogg",
        }
    }

    const fn magic(self) -> [u8; 4] {
        match self {
            Self::Flac => *b"fLaC",
            Self::Ogg => *b"OggS",
        }
    }
}

#[derive(Debug)]
struct EncryptedCacheMismatch;

impl std::fmt::Display for EncryptedCacheMismatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("QQ 音乐加密缓存与当前 ekey 不匹配")
    }
}

impl std::error::Error for EncryptedCacheMismatch {}

pub(crate) fn cache_key(bytes: &[u8]) -> String {
    format!("{:032x}", xxh3_128(bytes))
}

pub(crate) const fn audio_cache_limit_bytes(limit_gb: u64) -> u64 {
    limit_gb.saturating_mul(BYTES_PER_GB)
}

#[derive(Clone)]
pub struct AudioCache {
    root: Arc<PathBuf>,
    client: Client,
    key_locks: Arc<Mutex<HashMap<String, Weak<AsyncMutex<()>>>>>,
    active_entries: Arc<Mutex<HashMap<String, usize>>>,
    index: Arc<AsyncMutex<CacheIndex>>,
    index_write_lock: Arc<AsyncMutex<()>>,
    maintenance_lock: Arc<AsyncMutex<()>>,
    index_flush_scheduled: Arc<AtomicBool>,
    max_size_bytes: Arc<AtomicU64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct CacheIndexEntry {
    size_bytes: u64,
    last_accessed_secs: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct PersistedCacheIndex {
    schema_version: u32,
    clean: bool,
    entries: HashMap<String, CacheIndexEntry>,
}

#[derive(Default)]
struct CacheIndex {
    entries: HashMap<String, CacheIndexEntry>,
    active_writes: HashSet<String>,
    total_size_bytes: u64,
    revision: u64,
    persisted_revision: u64,
    initialized: bool,
}

impl CacheIndex {
    fn replace_entries(&mut self, mut entries: HashMap<String, CacheIndexEntry>) {
        for (key, entry) in self.entries.drain() {
            entries.insert(key, entry);
        }
        self.total_size_bytes = entries
            .values()
            .fold(0_u64, |total, entry| total.saturating_add(entry.size_bytes));
        self.entries = entries;
        self.initialized = true;
        self.mark_changed();
    }

    fn update_entry(&mut self, key: String, size_bytes: u64, last_accessed_secs: u64) {
        let previous_size = self
            .entries
            .insert(
                key,
                CacheIndexEntry {
                    size_bytes,
                    last_accessed_secs,
                },
            )
            .map_or(0, |entry| entry.size_bytes);
        self.total_size_bytes = self
            .total_size_bytes
            .saturating_sub(previous_size)
            .saturating_add(size_bytes);
        self.mark_changed();
    }

    fn remove_entry(&mut self, key: &str) {
        let Some(entry) = self.entries.remove(key) else {
            return;
        };
        self.total_size_bytes = self.total_size_bytes.saturating_sub(entry.size_bytes);
        self.mark_changed();
    }

    fn mark_changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    fn persisted(&self) -> PersistedCacheIndex {
        let clean = self.initialized && self.active_writes.is_empty();
        PersistedCacheIndex {
            schema_version: CACHE_INDEX_SCHEMA_VERSION,
            clean,
            // 未完成的索引启动时一定会重建，只需原子写入未完成标记。
            entries: if clean {
                self.entries.clone()
            } else {
                HashMap::new()
            },
        }
    }
}

pub(crate) struct CacheLease {
    key: String,
    active_entries: Arc<Mutex<HashMap<String, usize>>>,
}

impl CacheLease {
    fn new(key: String, active_entries: Arc<Mutex<HashMap<String, usize>>>) -> Self {
        let mut entries = active_entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *entries.entry(key.clone()).or_default() += 1;
        drop(entries);
        Self {
            key,
            active_entries,
        }
    }
}

impl Drop for CacheLease {
    fn drop(&mut self) {
        let mut entries = self
            .active_entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = entries.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                entries.remove(&self.key);
            }
        }
    }
}

impl AudioCache {
    pub fn new(max_size_bytes: u64) -> Result<Self> {
        let project_dirs =
            ProjectDirs::from("dev", "lyrune", "Lyrune").context("无法确定 Lyrune 音频缓存目录")?;
        Self::with_root_and_limit(project_dirs.cache_dir().join("audio-v1"), max_size_bytes)
    }

    #[cfg(test)]
    pub(crate) fn with_root(root: PathBuf) -> Result<Self> {
        Self::with_root_and_limit(root, u64::MAX)
    }

    fn with_root_and_limit(root: PathBuf, max_size_bytes: u64) -> Result<Self> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .user_agent(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
                 AppleWebKit/537.36 Chrome/131.0 Safari/537.36",
            )
            .build()
            .context("无法创建音频流 HTTP 客户端")?;

        Ok(Self {
            root: Arc::new(root),
            client,
            key_locks: Arc::default(),
            active_entries: Arc::default(),
            index: Arc::default(),
            index_write_lock: Arc::default(),
            maintenance_lock: Arc::default(),
            index_flush_scheduled: Arc::new(AtomicBool::new(false)),
            max_size_bytes: Arc::new(AtomicU64::new(max_size_bytes)),
        })
    }

    pub fn set_max_size_bytes(&self, max_size_bytes: u64) {
        self.max_size_bytes.store(max_size_bytes, Ordering::Relaxed);
    }

    pub async fn maintain(&self) -> Result<()> {
        self.initialize_index().await?;
        self.enforce_limit().await
    }

    async fn initialize_index(&self) -> Result<()> {
        let _maintenance = self.maintenance_lock.lock().await;
        if self.index.lock().await.initialized {
            return Ok(());
        }

        tokio::fs::create_dir_all(self.root.as_ref())
            .await
            .context("无法创建音频缓存目录")?;
        let index_path = self.root.join(CACHE_INDEX_FILE);
        let persisted = tokio::fs::read(&index_path)
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice::<PersistedCacheIndex>(&bytes).ok())
            .filter(|index| index.schema_version == CACHE_INDEX_SCHEMA_VERSION && index.clean);
        let from_disk = persisted.is_some();
        let entries = match persisted {
            Some(index) => index.entries,
            None => rebuild_cache_index(self.root.as_ref()).await?,
        };

        {
            let mut index = self.index.lock().await;
            let unchanged = from_disk && index.revision == 0;
            index.replace_entries(entries);
            if unchanged {
                index.persisted_revision = index.revision;
                return Ok(());
            }
        }
        self.persist_index().await
    }

    async fn persist_index(&self) -> Result<()> {
        let _write = self.index_write_lock.lock().await;
        let (persisted, revision) = {
            let index = self.index.lock().await;
            if index.revision == index.persisted_revision {
                return Ok(());
            }
            (index.persisted(), index.revision)
        };
        tokio::fs::create_dir_all(self.root.as_ref())
            .await
            .context("无法创建音频缓存目录")?;
        let bytes = serde_json::to_vec(&persisted).context("无法序列化歌曲缓存索引")?;
        let temporary_path = self.root.join(CACHE_INDEX_TEMP_FILE);
        let index_path = self.root.join(CACHE_INDEX_FILE);
        let mut temporary = tokio::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temporary_path)
            .await
            .context("无法创建歌曲缓存临时索引")?;
        temporary
            .write_all(&bytes)
            .await
            .context("无法写入歌曲缓存临时索引")?;
        // 等待 Tokio 完成写入再替换文件，磁盘回写交给内核。
        temporary
            .flush()
            .await
            .context("无法同步歌曲缓存临时索引")?;
        drop(temporary);
        tokio::fs::rename(&temporary_path, &index_path)
            .await
            .context("无法替换歌曲缓存索引")?;
        self.index.lock().await.persisted_revision = revision;
        Ok(())
    }

    fn schedule_index_flush(&self) {
        if self
            .index_flush_scheduled
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }

        let cache = self.clone();
        drop(tokio::spawn(async move {
            tokio::time::sleep(CACHE_INDEX_FLUSH_DELAY).await;
            let persisted = cache.persist_index().await.is_ok();
            cache.index_flush_scheduled.store(false, Ordering::Release);
            if persisted {
                let dirty = {
                    let index = cache.index.lock().await;
                    index.revision != index.persisted_revision
                };
                if dirty {
                    cache.schedule_index_flush();
                }
            }
        }));
    }

    async fn record_access(&self, key: &str, size_bytes: u64) {
        self.index
            .lock()
            .await
            .update_entry(key.to_owned(), size_bytes, unix_timestamp_secs());
        self.schedule_index_flush();
    }

    async fn begin_cache_write(&self, key: &str, size_bytes: u64) {
        {
            let mut index = self.index.lock().await;
            index.active_writes.insert(key.to_owned());
            index.update_entry(key.to_owned(), size_bytes, unix_timestamp_secs());
        }
        let _ = self.persist_index().await;
    }

    async fn finish_cache_write(&self, key: &str, size_bytes: u64) {
        {
            let mut index = self.index.lock().await;
            index.active_writes.remove(key);
            index.update_entry(key.to_owned(), size_bytes, unix_timestamp_secs());
        }
        let _ = self.enforce_limit().await;
        let _ = self.persist_index().await;
    }

    fn lease(&self, key: &str) -> CacheLease {
        CacheLease::new(key.to_owned(), self.active_entries.clone())
    }

    fn entry_is_active(&self, key: &str) -> bool {
        self.active_entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(key)
    }

    async fn enforce_limit(&self) -> Result<()> {
        let _maintenance = self.maintenance_lock.lock().await;
        let max_size_bytes = self.max_size_bytes.load(Ordering::Relaxed);
        let mut changed = false;

        loop {
            let mut candidates = {
                let index = self.index.lock().await;
                if index.total_size_bytes <= max_size_bytes {
                    break;
                }
                index
                    .entries
                    .iter()
                    .map(|(key, entry)| (key.clone(), entry.last_accessed_secs))
                    .collect::<Vec<_>>()
            };
            candidates.sort_unstable_by(|left, right| {
                left.1.cmp(&right.1).then_with(|| left.0.cmp(&right.0))
            });

            let mut removed_any = false;
            for (key, _) in candidates {
                if self.entry_is_active(&key) {
                    continue;
                }
                let Ok(_guard) = self.key_lock(&key).try_lock_owned() else {
                    continue;
                };
                if self.entry_is_active(&key) {
                    continue;
                }
                let should_remove = {
                    let index = self.index.lock().await;
                    index.total_size_bytes > max_size_bytes && index.entries.contains_key(&key)
                };
                if !should_remove {
                    break;
                }

                let paths = CachePaths::new(self.root.as_ref(), &key);
                match tokio::fs::remove_file(&paths.media).await {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(_) => continue,
                }
                match tokio::fs::remove_file(&paths.metadata).await {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(_) => {}
                }
                self.index.lock().await.remove_entry(&key);
                changed = true;
                removed_any = true;
            }

            if !removed_any {
                break;
            }
        }

        if changed {
            self.persist_index().await?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub async fn prepare(
        &self,
        url: &str,
        track: &Track,
        quality: Quality,
    ) -> Result<PreparedStream> {
        self.prepare_with_fallbacks(
            vec![url.to_owned()],
            track,
            quality,
            &CancellationToken::new(),
        )
        .await
    }

    pub async fn prepare_encrypted(
        &self,
        urls: Vec<String>,
        ekey: &str,
        track: &Track,
        quality: Quality,
        cancel: &CancellationToken,
    ) -> Result<PreparedStream> {
        let source_variant = urls
            .iter()
            .find(|url| !url.trim().is_empty())
            .map_or_else(|| "unknown".to_owned(), |url| encrypted_source_variant(url));
        let format = urls
            .iter()
            .find(|url| !url.trim().is_empty())
            .map_or(EncryptedFormat::Flac, |url| EncryptedFormat::from_url(url));
        match self
            .prepare_encrypted_once(urls.clone(), ekey, track, quality, format, cancel)
            .await
        {
            Err(error)
                if !cancel.is_cancelled()
                    && error.downcast_ref::<EncryptedCacheMismatch>().is_some() =>
            {
                let key = CacheIdentity::encrypted(track, quality, &source_variant).key();
                self.invalidate(&key, cancel).await?;
                self.prepare_encrypted_once(urls, ekey, track, quality, format, cancel)
                    .await
            }
            result => result,
        }
    }

    async fn prepare_encrypted_once(
        &self,
        urls: Vec<String>,
        ekey: &str,
        track: &Track,
        quality: Quality,
        format: EncryptedFormat,
        cancel: &CancellationToken,
    ) -> Result<PreparedStream> {
        let urls = unique_urls(urls);
        let first_url = urls.first().context("歌曲没有可用的加密 CDN 下载地址")?;
        let source_variant = encrypted_source_variant(first_url);
        tokio::fs::create_dir_all(self.root.as_ref())
            .await
            .context("无法创建音频缓存目录")?;
        let identity = CacheIdentity::encrypted(track, quality, &source_variant);
        let key = identity.key();
        let guard = cancel
            .run_until_cancelled(self.key_lock(&key).lock_owned())
            .await
            .context("音源准备已取消")?;
        let paths = CachePaths::new(self.root.as_ref(), &key);
        let probe = self
            .probe_cache(&paths, &identity, first_url, cancel)
            .await?;
        let existing_length = probe.existing_length;
        if probe.complete() {
            let path = paths.media;
            let ekey = ekey.to_owned();
            // 等待方取消时阻塞任务仍会继续；缓存锁随任务移动，避免探测途中被重写。
            let (source, guard) = tokio::task::spawn_blocking(move || {
                let source = open_validated_encrypted_file(&path, &ekey, existing_length, format);
                (source, guard)
            })
            .await
            .context("QQ 音乐加密缓存解密探测任务异常退出")?;
            let source = source?;
            self.record_access(&key, existing_length).await;
            drop(guard);
            return Ok(PreparedStream {
                source: CachedAudioSource::Encrypted {
                    source,
                    _lease: self.lease(&key),
                },
                content_length: Some(existing_length),
                format_hint: format.hint(),
                cancellation: None,
            });
        }

        let validator = probe
            .metadata
            .as_ref()
            .and_then(CacheMetadata::if_range_validator);
        let (response, resume_from, active_url) = self
            .open_stream_response(&urls, &paths.media, existing_length, validator, cancel)
            .await
            .context("打开 QQ 音乐加密流失败")?;
        let metadata = self
            .stream_metadata(identity, probe, &response, resume_from, &urls[active_url])
            .await;
        let content_length = metadata
            .content_length
            .context("QQ 音乐加密流缺少内容长度")?;
        if content_length == 0 {
            bail!("QQ 音乐返回了空的加密音频流");
        }
        let (download, cancellation) = self
            .start_stream_download(
                urls,
                response,
                resume_from,
                active_url,
                paths,
                key.clone(),
                metadata,
                track.duration_seconds,
                quality,
                guard,
            )
            .await
            .context("无法初始化 QQ 音乐加密流")?;
        let cipher = QmcCipher::from_ekey(ekey).map_err(|_| anyhow!("QQ 音乐 ekey 无效"))?;
        let validation = tokio::task::spawn_blocking(move || {
            validate_decrypted_source(DecryptReader::new(download, cipher, content_length), format)
        });
        let Some(result) = cancel.run_until_cancelled(validation).await else {
            cancellation.cancel();
            bail!("音源准备已取消");
        };
        let download = result.context("QQ 音乐加密流解密探测任务异常退出")??;
        Ok(PreparedStream {
            source: CachedAudioSource::EncryptedStreaming {
                source: download,
                _lease: self.lease(&key),
            },
            content_length: Some(content_length),
            format_hint: format.hint(),
            cancellation: Some(cancellation),
        })
    }

    pub(crate) async fn invalidate(&self, key: &str, cancel: &CancellationToken) -> Result<()> {
        let _guard = cancel
            .run_until_cancelled(self.key_lock(key).lock_owned())
            .await
            .context("音源准备已取消")?;
        let paths = CachePaths::new(self.root.as_ref(), key);
        reset_media(&paths.media).await?;
        let _ = tokio::fs::remove_file(&paths.metadata).await;
        self.record_access(key, 0).await;
        Ok(())
    }

    async fn probe_cache(
        &self,
        paths: &CachePaths,
        identity: &CacheIdentity,
        url: &str,
        cancel: &CancellationToken,
    ) -> Result<CacheProbe> {
        let probe = CacheProbe::local(paths, identity).await;
        if probe.existing_length == 0 || probe.complete() {
            return Ok(probe);
        }
        let existing_length = probe.existing_length;
        let Some(metadata) = probe.metadata else {
            reset_media(&paths.media).await?;
            return Ok(CacheProbe::default());
        };

        let remote = cancel
            .run_until_cancelled(self.inspect_remote(url))
            .await
            .context("音源准备已取消")?
            .ok();
        let expected_length = remote
            .as_ref()
            .and_then(|r| r.content_length)
            .or(metadata.content_length);
        if remote.as_ref().is_some_and(|r| metadata.conflicts_with(r))
            || expected_length.is_some_and(|expected| existing_length > expected)
            || (!metadata.complete && expected_length == Some(existing_length))
        {
            reset_media(&paths.media).await?;
            return Ok(CacheProbe::default());
        }
        let verified = remote.as_ref().is_some_and(|remote| {
            (metadata.etag.is_some() && remote.etag.is_some())
                || (metadata.last_modified.is_some() && remote.last_modified.is_some())
        });
        if identity.encoding == "plain"
            && !verified
            && let Ok(false) = cancel
                .run_until_cancelled(self.prefix_matches(url, &paths.media, existing_length))
                .await
                .context("音源准备已取消")?
        {
            reset_media(&paths.media).await?;
            return Ok(CacheProbe::default());
        }
        Ok(CacheProbe {
            metadata: Some(metadata),
            existing_length,
            remote,
            expected_length,
        })
    }

    async fn stream_metadata(
        &self,
        identity: CacheIdentity,
        probe: CacheProbe,
        response: &Response,
        resume_from: u64,
        url: &str,
    ) -> CacheMetadata {
        let mut headers = RemoteMetadata::from_response(response, resume_from);
        headers.content_length = headers.content_length.or_else(|| {
            response
                .content_length()
                .map(|remaining| resume_from.saturating_add(remaining))
        });
        let mut remote = probe.remote;
        if headers.content_length.is_none() && probe.expected_length.is_none() && remote.is_none() {
            remote = self.inspect_remote(url).await.ok();
        }
        if let Some(remote) = remote {
            headers.content_length = headers.content_length.or(remote.content_length);
            headers.etag = headers.etag.or(remote.etag);
            headers.last_modified = headers.last_modified.or(remote.last_modified);
            headers.content_type = headers.content_type.or(remote.content_type);
        }
        if resume_from > 0
            && let Some(cached) = probe.metadata
        {
            headers.content_length = headers.content_length.or(cached.content_length);
            headers.etag = headers.etag.or(cached.etag);
            headers.last_modified = headers.last_modified.or(cached.last_modified);
            headers.content_type = headers.content_type.or(cached.content_type);
        }
        CacheMetadata {
            schema_version: CACHE_SCHEMA_VERSION,
            identity,
            content_length: headers.content_length,
            etag: headers.etag,
            last_modified: headers.last_modified,
            content_type: headers.content_type,
            complete: false,
        }
    }

    pub(crate) async fn prepare_cached(
        &self,
        track: &Track,
        quality: Quality,
        cancel: &CancellationToken,
    ) -> Result<Option<PreparedStream>> {
        let identity = CacheIdentity::new(track, quality);
        let key = identity.key();
        let guard = cancel
            .run_until_cancelled(self.key_lock(&key).lock_owned())
            .await
            .context("音源准备已取消")?;
        let paths = CachePaths::new(self.root.as_ref(), &key);
        let probe = CacheProbe::local(&paths, &identity).await;
        if !probe.complete() {
            return Ok(None);
        }
        self.open_complete(paths.media, &key, probe.existing_length, quality, guard)
            .await
            .map(Some)
    }

    async fn open_complete(
        &self,
        path: PathBuf,
        key: &str,
        length: u64,
        quality: Quality,
        guard: OwnedMutexGuard<()>,
    ) -> Result<PreparedStream> {
        let (source, _guard) = tokio::task::spawn_blocking(move || (File::open(path), guard))
            .await
            .context("歌曲缓存打开任务异常退出")?;
        let source = source.context("无法打开已缓存的歌曲")?;
        self.record_access(key, length).await;
        Ok(PreparedStream {
            source: CachedAudioSource::Complete {
                source,
                _lease: self.lease(key),
            },
            content_length: Some(length),
            format_hint: quality_format_hint(quality),
            cancellation: None,
        })
    }

    pub async fn prepare_with_fallbacks(
        &self,
        urls: Vec<String>,
        track: &Track,
        quality: Quality,
        cancel: &CancellationToken,
    ) -> Result<PreparedStream> {
        let urls = unique_urls(urls);
        let primary_url = urls.first().context("歌曲没有可用的 CDN 下载地址")?;
        tokio::fs::create_dir_all(self.root.as_ref())
            .await
            .context("无法创建音频缓存目录")?;

        let identity = CacheIdentity::new(track, quality);
        let key = identity.key();
        let guard = cancel
            .run_until_cancelled(self.key_lock(&key).lock_owned())
            .await
            .context("音源准备已取消")?;
        let paths = CachePaths::new(self.root.as_ref(), &key);

        let probe = self
            .probe_cache(&paths, &identity, primary_url, cancel)
            .await?;
        let existing_length = probe.existing_length;
        if probe.complete() {
            return self
                .open_complete(paths.media, &key, existing_length, quality, guard)
                .await;
        }
        let validator = probe
            .metadata
            .as_ref()
            .and_then(CacheMetadata::if_range_validator);
        let (response, resume_from, active_url) = self
            .open_stream_response(&urls, &paths.media, existing_length, validator, cancel)
            .await?;
        let metadata = self
            .stream_metadata(identity, probe, &response, resume_from, &urls[active_url])
            .await;
        if metadata.content_length == Some(0) {
            bail!("QQ 音乐返回了空音频流");
        }
        let content_length = metadata.content_length;
        let (download, cancellation) = self
            .start_stream_download(
                urls,
                response,
                resume_from,
                active_url,
                paths,
                key.clone(),
                metadata,
                track.duration_seconds,
                quality,
                guard,
            )
            .await
            .context("无法初始化歌曲流")?;

        Ok(PreparedStream {
            source: CachedAudioSource::Streaming {
                source: download,
                _lease: self.lease(&key),
            },
            content_length,
            format_hint: quality_format_hint(quality),
            cancellation: Some(cancellation),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_stream_download(
        &self,
        urls: Vec<String>,
        response: Response,
        resume_from: u64,
        active_url: usize,
        paths: CachePaths,
        key: String,
        metadata: CacheMetadata,
        track_duration: u64,
        quality: Quality,
        guard: OwnedMutexGuard<()>,
    ) -> Result<(StreamingSource, CancellationToken)> {
        write_metadata(&paths.metadata, &metadata).await?;
        let content_length = metadata.content_length;
        let prefetch = prefetch_bytes(content_length, track_duration, quality);
        let mut settings = Settings::default()
            .prefetch_bytes(prefetch)
            .retry_timeout(Duration::from_secs(5));
        let network = response
            .bytes_stream()
            .map(|chunk| chunk.map_err(|error| io::Error::other(error.to_string())));
        let mut prefix_ready = None;
        let stream: ByteStream = if resume_from > 0 && resume_from >= prefetch {
            // stream-download 以首次预取后的写游标登记 0..position。先用空块登记已有前缀，
            // 再交给解码器，避免首次读取等待尚未到达的网络数据。
            let (sender, receiver) = tokio::sync::oneshot::channel();
            prefix_ready = Some(receiver);
            let mut sender = Some(sender);
            settings = settings.on_progress(move |_, _, _| {
                if let Some(sender) = sender.take() {
                    let _ = sender.send(());
                }
            });
            Box::new(futures_util::stream::iter([Ok(Bytes::new())]).chain(network))
        } else {
            Box::new(network)
        };
        self.begin_cache_write(&key, resume_from).await;
        let source = ResumeSource {
            stream,
            client: self.client.clone(),
            urls,
            active_url,
            validator: metadata.if_range_validator().map(str::to_owned),
            content_length,
            media_path: paths.media.clone(),
            metadata_path: paths.metadata.clone(),
            metadata,
            random_accessed: false,
            cache: self.clone(),
            cache_key: key.clone(),
            _guard: guard,
        };
        let download = match StreamDownload::from_stream(
            source,
            CacheStorageProvider {
                path: paths.media.clone(),
                resume_from,
            },
            settings,
        )
        .await
        {
            Ok(download) => download,
            Err(error) => {
                let size_bytes = file_length(&paths.media).await.unwrap_or_default();
                self.finish_cache_write(&key, size_bytes).await;
                return Err(anyhow!("{error}"));
            }
        };
        if let Some(ready) = prefix_ready {
            ready.await.context("无法登记音频缓存前缀")?;
        }
        let cancellation = download.cancellation_token();
        Ok((download, cancellation))
    }

    fn key_lock(&self, key: &str) -> CacheKeyLock {
        let mut locks = self
            .key_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(key).and_then(Weak::upgrade) {
            return lock;
        }

        let lock = Arc::new(AsyncMutex::new(()));
        locks.insert(key.to_owned(), Arc::downgrade(&lock));
        lock
    }

    async fn inspect_remote(&self, url: &str) -> Result<RemoteMetadata> {
        let response = self
            .client
            .head(url)
            .header(REFERER, QQ_REFERER)
            .header(ACCEPT_ENCODING, "identity")
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("无法检查远端音频状态")?
            .error_for_status()
            .context("远端音频状态检查失败")?;
        let content_length = response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok());
        Ok(RemoteMetadata::from_headers(
            response.headers(),
            content_length,
        ))
    }

    async fn prefix_matches(&self, url: &str, path: &Path, local_length: u64) -> Result<bool> {
        let probe_length = PREFIX_PROBE_BYTES.min(local_length);
        if probe_length == 0 {
            return Ok(true);
        }

        let response = self
            .client
            .get(url)
            .header(REFERER, QQ_REFERER)
            .header(ACCEPT_ENCODING, "identity")
            .header(RANGE, format!("bytes=0-{}", probe_length - 1))
            .send()
            .await
            .context("无法验证歌曲缓存")?
            .error_for_status()
            .context("歌曲缓存验证请求失败")?;

        let mut remote_prefix = Vec::with_capacity(probe_length as usize);
        let mut stream = response.bytes_stream();
        while remote_prefix.len() < probe_length as usize {
            let Some(chunk) = stream.next().await else {
                break;
            };
            let chunk = chunk.context("读取歌曲缓存验证数据失败")?;
            let remaining = probe_length as usize - remote_prefix.len();
            remote_prefix.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        }

        let mut local = tokio::fs::File::open(path)
            .await
            .context("无法打开歌曲缓存进行验证")?;
        let mut local_prefix = vec![0; probe_length as usize];
        local
            .read_exact(&mut local_prefix)
            .await
            .context("歌曲缓存长度与记录不一致")?;

        Ok(remote_prefix == local_prefix)
    }

    async fn open_stream_response(
        &self,
        urls: &[String],
        path: &Path,
        existing_length: u64,
        validator: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<(Response, u64, usize)> {
        let mut last_error = None;
        for (index, url) in urls.iter().enumerate() {
            match cancel
                .run_until_cancelled(self.open_stream_response_from(
                    url,
                    existing_length,
                    validator,
                ))
                .await
                .context("音源准备已取消")?
            {
                Ok((response, resume_from)) => {
                    if existing_length > 0 && resume_from == 0 {
                        reset_media(path).await?;
                    }
                    return Ok((response, resume_from, index));
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow!("歌曲没有可用的 CDN 下载地址")))
    }

    async fn open_stream_response_from(
        &self,
        url: &str,
        existing_length: u64,
        validator: Option<&str>,
    ) -> Result<(Response, u64)> {
        let mut request = self
            .client
            .get(url)
            .header(REFERER, QQ_REFERER)
            .header(ACCEPT_ENCODING, "identity");
        if existing_length > 0 {
            request = request.header(RANGE, format!("bytes={existing_length}-"));
            if let Some(validator) = validator {
                request = request.header(IF_RANGE, validator);
            }
        }

        let response = tokio::time::timeout(CDN_RESPONSE_TIMEOUT, request.send())
            .await
            .context("等待歌曲 CDN 响应超时")?
            .context("歌曲流请求失败")?;
        if existing_length > 0 && response.status() == StatusCode::PARTIAL_CONTENT {
            let range_start = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(parse_content_range)
                .map(|range| range.start);
            if range_start == Some(existing_length) {
                return Ok((response, existing_length));
            }
        }

        if existing_length == 0 || response.status() == StatusCode::OK {
            response
                .error_for_status_ref()
                .context("歌曲下载地址拒绝了请求")?;
            return Ok((response, 0));
        }

        drop(response);
        let response = tokio::time::timeout(
            CDN_RESPONSE_TIMEOUT,
            self.client
                .get(url)
                .header(REFERER, QQ_REFERER)
                .header(ACCEPT_ENCODING, "identity")
                .send(),
        )
        .await
        .context("等待完整歌曲 CDN 响应超时")?
        .context("重新请求完整歌曲流失败")?
        .error_for_status()
        .context("歌曲下载地址拒绝了完整请求")?;
        Ok((response, 0))
    }
}

pub(crate) struct PreparedStream {
    pub source: CachedAudioSource,
    pub content_length: Option<u64>,
    pub format_hint: &'static str,
    pub cancellation: Option<CancellationToken>,
}

pub(crate) enum CachedAudioSource {
    Complete {
        source: File,
        _lease: CacheLease,
    },
    Streaming {
        source: StreamingSource,
        _lease: CacheLease,
    },
    Encrypted {
        source: EncryptedSource,
        _lease: CacheLease,
    },
    EncryptedStreaming {
        source: EncryptedStreamingSource,
        _lease: CacheLease,
    },
}

impl CachedAudioSource {
    pub(crate) fn complete_key(&self) -> Option<&str> {
        match self {
            Self::Complete { _lease, .. } | Self::Encrypted { _lease, .. } => Some(&_lease.key),
            Self::Streaming { .. } | Self::EncryptedStreaming { .. } => None,
        }
    }
}

impl Read for CachedAudioSource {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Complete { source, .. } => source.read(buffer),
            Self::Streaming { source, .. } => source.read(buffer),
            Self::Encrypted { source, .. } => source.read(buffer),
            Self::EncryptedStreaming { source, .. } => source.read(buffer),
        }
    }
}

impl Seek for CachedAudioSource {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match self {
            Self::Complete { source, .. } => source.seek(position),
            Self::Streaming { source, .. } => source.seek(position),
            Self::Encrypted { source, .. } => source.seek(position),
            Self::EncryptedStreaming { source, .. } => source.seek(position),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
struct CacheIdentity {
    provider: String,
    track_mid: String,
    media_mid: String,
    quality: String,
    #[serde(default)]
    encoding: String,
    #[serde(default)]
    source_variant: String,
}

impl CacheIdentity {
    fn new(track: &Track, quality: Quality) -> Self {
        Self {
            provider: "qqmusic".to_owned(),
            track_mid: track.mid.clone(),
            media_mid: track.media_mid.clone().unwrap_or_else(|| track.mid.clone()),
            quality: quality.cache_id().to_owned(),
            encoding: "plain".to_owned(),
            source_variant: String::new(),
        }
    }

    fn encrypted(track: &Track, quality: Quality, source_variant: &str) -> Self {
        let mut identity = Self::new(track, quality);
        identity.encoding = "musicex".to_owned();
        identity.source_variant = source_variant.to_owned();
        identity
    }

    fn key(&self) -> String {
        let mut identity = format!(
            "lyrune-audio-v{CACHE_SCHEMA_VERSION}\0{}\0{}\0{}\0{}\0{}",
            self.provider, self.track_mid, self.media_mid, self.quality, self.encoding
        );
        if !self.source_variant.is_empty() {
            identity.push('\0');
            identity.push_str(&self.source_variant);
        }
        cache_key(identity.as_bytes())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct CacheMetadata {
    schema_version: u32,
    identity: CacheIdentity,
    content_length: Option<u64>,
    etag: Option<String>,
    last_modified: Option<String>,
    content_type: Option<String>,
    complete: bool,
}

#[derive(Default)]
struct CacheProbe {
    metadata: Option<CacheMetadata>,
    existing_length: u64,
    remote: Option<RemoteMetadata>,
    expected_length: Option<u64>,
}

impl CacheProbe {
    async fn local(paths: &CachePaths, identity: &CacheIdentity) -> Self {
        let (metadata, length) =
            tokio::join!(read_metadata(&paths.metadata), file_length(&paths.media));
        let Some(existing_length) = length.filter(|&length| length > 0) else {
            return Self::default();
        };
        let metadata = metadata
            .filter(|m| m.schema_version == CACHE_SCHEMA_VERSION && m.identity == *identity);
        Self {
            expected_length: metadata.as_ref().and_then(|m| m.content_length),
            metadata,
            existing_length,
            remote: None,
        }
    }

    fn complete(&self) -> bool {
        self.expected_length == Some(self.existing_length)
            && self
                .metadata
                .as_ref()
                .is_some_and(|metadata| metadata.complete)
    }
}

impl CacheMetadata {
    fn conflicts_with(&self, remote: &RemoteMetadata) -> bool {
        different(self.content_length, remote.content_length)
            || different_ref(self.etag.as_deref(), remote.etag.as_deref())
            || different_ref(
                self.last_modified.as_deref(),
                remote.last_modified.as_deref(),
            )
    }

    fn if_range_validator(&self) -> Option<&str> {
        self.etag
            .as_deref()
            .filter(|etag| !etag.starts_with("W/"))
            .or(self.last_modified.as_deref())
    }
}

#[derive(Clone, Debug)]
struct RemoteMetadata {
    content_length: Option<u64>,
    etag: Option<String>,
    last_modified: Option<String>,
    content_type: Option<String>,
}

impl RemoteMetadata {
    fn from_headers(headers: &HeaderMap, content_length: Option<u64>) -> Self {
        Self {
            content_length,
            etag: header_string(headers, ETAG),
            last_modified: header_string(headers, LAST_MODIFIED),
            content_type: header_string(headers, CONTENT_TYPE),
        }
    }

    fn from_response(response: &Response, resume_from: u64) -> Self {
        let content_range = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range);
        let content_length = content_range.and_then(|range| range.total).or_else(|| {
            response
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .map(|remaining| resume_from.saturating_add(remaining))
        });
        Self::from_headers(response.headers(), content_length)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ContentRange {
    start: u64,
    total: Option<u64>,
}

fn parse_content_range(value: &str) -> Option<ContentRange> {
    let value = value.strip_prefix("bytes ")?;
    let (range, total) = value.split_once('/')?;
    let (start, _) = range.split_once('-')?;
    Some(ContentRange {
        start: start.parse().ok()?,
        total: (total != "*").then(|| total.parse().ok()).flatten(),
    })
}

fn different<T: Eq + Copy>(left: Option<T>, right: Option<T>) -> bool {
    matches!((left, right), (Some(left), Some(right)) if left != right)
}

fn different_ref<T: Eq + ?Sized>(left: Option<&T>, right: Option<&T>) -> bool {
    matches!((left, right), (Some(left), Some(right)) if left != right)
}

fn unique_urls(urls: Vec<String>) -> Vec<String> {
    let mut unique = Vec::with_capacity(urls.len());
    for url in urls {
        if !url.trim().is_empty() && !unique.contains(&url) {
            unique.push(url);
        }
    }
    unique
}

fn encrypted_source_variant(url: &str) -> String {
    url.split('?')
        .next()
        .unwrap_or(url)
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|filename| !filename.is_empty())
        .unwrap_or("unknown")
        .to_owned()
}

fn header_string(headers: &HeaderMap, name: reqwest::header::HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn quality_format_hint(quality: Quality) -> &'static str {
    match quality {
        Quality::Standard | Quality::High => "mp3",
        Quality::Lossless
        | Quality::HiRes
        | Quality::AtmosStereo
        | Quality::AtmosSurround
        | Quality::Master => "flac",
    }
}

fn prefetch_bytes(content_length: Option<u64>, duration_seconds: u64, quality: Quality) -> u64 {
    let estimated_bytes_per_second = match quality {
        Quality::Standard => 16_000,
        Quality::High => 40_000,
        Quality::Lossless => 125_000,
        Quality::HiRes | Quality::AtmosStereo => 500_000,
        Quality::AtmosSurround | Quality::Master => 1_000_000,
    };
    let target = if let Some(content_length) = content_length
        && duration_seconds > 0
    {
        content_length.saturating_mul(PREFETCH_SECONDS) / duration_seconds
    } else {
        estimated_bytes_per_second * PREFETCH_SECONDS
    };
    let target = target.clamp(MIN_PREFETCH_BYTES, MAX_PREFETCH_BYTES);
    content_length.map_or(target, |length| target.min(length))
}

struct CachePaths {
    media: PathBuf,
    metadata: PathBuf,
}

impl CachePaths {
    fn new(root: &Path, key: &str) -> Self {
        Self {
            media: root.join(format!("{key}.media")),
            metadata: root.join(format!("{key}.json")),
        }
    }
}

fn open_validated_encrypted_file(
    path: &Path,
    ekey: &str,
    length: u64,
    format: EncryptedFormat,
) -> Result<EncryptedSource> {
    let file = File::open(path).context("无法打开 QQ 音乐加密缓存进行验证")?;
    let cipher = QmcCipher::from_ekey(ekey).map_err(|_| anyhow!("QQ 音乐 ekey 无效"))?;
    validate_decrypted_source(
        DecryptReader::new(BufReader::new(file), cipher, length),
        format,
    )
}

fn validate_decrypted_source<R: Read + Seek>(
    mut source: DecryptReader<R>,
    format: EncryptedFormat,
) -> Result<DecryptReader<R>> {
    let mut signature = [0_u8; 4];
    source
        .read_exact(&mut signature)
        .context("读取 QQ 音乐加密音频解密头失败")?;
    source
        .seek(SeekFrom::Start(0))
        .context("重置 QQ 音乐加密音频解密流失败")?;
    let expected = format.magic();
    if signature != expected {
        return Err(anyhow::Error::new(EncryptedCacheMismatch));
    }
    Ok(source)
}

async fn read_metadata(path: &Path) -> Option<CacheMetadata> {
    let bytes = tokio::fs::read(path).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

async fn write_metadata(path: &Path, metadata: &CacheMetadata) -> Result<()> {
    let bytes = serde_json::to_vec(metadata).context("无法序列化歌曲缓存信息")?;
    tokio::fs::write(path, bytes)
        .await
        .context("无法保存歌曲缓存信息")
}

async fn reset_media(path: &Path) -> Result<()> {
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .await
        .context("无法重置过期的歌曲缓存")?;
    file.sync_data().await.context("无法同步歌曲缓存")?;
    Ok(())
}

async fn file_length(path: &Path) -> Option<u64> {
    tokio::fs::metadata(path)
        .await
        .ok()
        .map(|metadata| metadata.len())
}

async fn rebuild_cache_index(root: &Path) -> Result<HashMap<String, CacheIndexEntry>> {
    let mut entries = HashMap::new();
    let mut directory = tokio::fs::read_dir(root)
        .await
        .context("无法扫描歌曲缓存目录")?;
    while let Some(entry) = directory
        .next_entry()
        .await
        .context("无法读取歌曲缓存目录项")?
    {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("media") {
            continue;
        }
        let Some(key) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let Ok(metadata) = entry.metadata().await else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let last_accessed_secs = metadata
            .modified()
            .ok()
            .and_then(system_time_secs)
            .unwrap_or_else(unix_timestamp_secs);
        entries.insert(
            key.to_owned(),
            CacheIndexEntry {
                size_bytes: metadata.len(),
                last_accessed_secs,
            },
        );
    }
    Ok(entries)
}

fn unix_timestamp_secs() -> u64 {
    system_time_secs(SystemTime::now()).unwrap_or_default()
}

fn system_time_secs(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs())
}

#[derive(Clone, Debug)]
pub(crate) struct CacheStorageProvider {
    path: PathBuf,
    resume_from: u64,
}

impl StorageProvider for CacheStorageProvider {
    type Reader = File;
    type Writer = File;

    fn into_reader_writer(
        self,
        _content_length: Option<u64>,
    ) -> io::Result<(Self::Reader, Self::Writer)> {
        let mut writer = OpenOptions::new()
            .create(self.resume_from == 0)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&self.path)?;
        if writer.seek(SeekFrom::End(0))? != self.resume_from {
            return Err(io::Error::other("歌曲缓存长度与续传位置不一致"));
        }
        let reader = OpenOptions::new().read(true).open(&self.path)?;
        Ok((reader, writer))
    }
}

struct ResumeSource {
    stream: ByteStream,
    client: Client,
    urls: Vec<String>,
    active_url: usize,
    validator: Option<String>,
    content_length: Option<u64>,
    media_path: PathBuf,
    metadata_path: PathBuf,
    metadata: CacheMetadata,
    random_accessed: bool,
    cache: AudioCache,
    cache_key: String,
    _guard: OwnedMutexGuard<()>,
}

impl ResumeSource {
    async fn request_range(
        &mut self,
        start: u64,
        end: Option<u64>,
        rotate_first: bool,
    ) -> io::Result<()> {
        if Some(start) == self.content_length {
            self.stream = Box::new(futures_util::stream::empty());
            return Ok(());
        }

        let range = match end {
            Some(end) if end > start => format!("bytes={start}-{}", end - 1),
            Some(_) => {
                self.stream = Box::new(futures_util::stream::empty());
                return Ok(());
            }
            None => format!("bytes={start}-"),
        };
        let first = if rotate_first {
            (self.active_url + 1) % self.urls.len()
        } else {
            self.active_url
        };
        let mut last_error = None;
        for offset in 0..self.urls.len() {
            let index = (first + offset) % self.urls.len();
            match self.request_range_from(index, &range, start).await {
                Ok(stream) => {
                    self.active_url = index;
                    self.stream = stream;
                    return Ok(());
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| io::Error::other("没有可用的音频 CDN 节点")))
    }

    async fn request_range_from(
        &self,
        url_index: usize,
        range: &str,
        expected_start: u64,
    ) -> io::Result<ByteStream> {
        let mut request = self
            .client
            .get(&self.urls[url_index])
            .header(REFERER, QQ_REFERER)
            .header(ACCEPT_ENCODING, "identity")
            .header(RANGE, range);
        if let Some(validator) = &self.validator {
            request = request.header(IF_RANGE, validator);
        }
        let response = tokio::time::timeout(CDN_RESPONSE_TIMEOUT, request.send())
            .await
            .map_err(|_| io::Error::other("等待音频 CDN Range 响应超时"))?
            .map_err(|error| io::Error::other(format!("音频 Range 请求失败：{error}")))?;

        if response.status() != StatusCode::PARTIAL_CONTENT {
            return Err(io::Error::other(format!(
                "音频服务器没有接受 Range 请求（HTTP {}）",
                response.status()
            )));
        }
        let response_start = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range)
            .map(|range| range.start);
        if response_start != Some(expected_start) {
            return Err(io::Error::other(format!(
                "音频服务器返回了错误的 Range 起点：期望 {expected_start}，实际 {response_start:?}"
            )));
        }

        Ok(Box::new(response.bytes_stream().map(|chunk| {
            chunk.map_err(|error| io::Error::other(error.to_string()))
        })))
    }
}

impl Stream for ResumeSource {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut *self.stream).poll_next(context)
    }
}

impl SourceStream for ResumeSource {
    type Params = Self;
    type StreamCreationError = Infallible;

    async fn create(params: Self::Params) -> Result<Self, Self::StreamCreationError> {
        Ok(params)
    }

    fn content_length(&self) -> Option<u64> {
        self.content_length
    }

    async fn seek_range(&mut self, start: u64, end: Option<u64>) -> io::Result<()> {
        self.request_range(start, end, false).await?;
        self.random_accessed = true;
        Ok(())
    }

    async fn reconnect(&mut self, current_position: u64) -> io::Result<()> {
        self.request_range(current_position, None, true).await
    }

    fn supports_seek(&self) -> bool {
        self.content_length.is_some()
    }

    async fn on_finish(
        &mut self,
        result: io::Result<()>,
        outcome: StreamOutcome,
    ) -> io::Result<()> {
        let file_length = tokio::fs::metadata(&self.media_path)
            .await
            .map(|metadata| metadata.len())
            .unwrap_or_default();
        let expected_complete = self
            .content_length
            .is_none_or(|content_length| content_length == file_length);
        self.metadata.complete =
            result.is_ok() && outcome == StreamOutcome::Completed && expected_complete;
        if self.metadata.complete {
            self.metadata.content_length = Some(file_length);
        }
        let mut indexed_length = file_length;
        if !self.metadata.complete && self.random_accessed {
            let _ = tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&self.media_path)
                .await;
            indexed_length = 0;
        }
        if let Ok(bytes) = serde_json::to_vec(&self.metadata) {
            let _ = tokio::fs::write(&self.metadata_path, bytes).await;
        }
        self.cache
            .finish_cache_write(&self.cache_key, indexed_length)
            .await;

        if result.is_ok() && outcome == StreamOutcome::Completed && !expected_complete {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "stream ended at {file_length} bytes, expected {:?}",
                    self.content_length
                ),
            ));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{Read as _, Seek as _, SeekFrom};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use hashbrown::HashMap;
    use lyrune_api::{Quality, Track};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_util::sync::CancellationToken;

    use super::{
        AudioCache, CACHE_INDEX_FILE, CACHE_INDEX_SCHEMA_VERSION, CacheIdentity, CacheIndex,
        CachePaths, CachedAudioSource, ContentRange, MAX_PREFETCH_BYTES, MIN_PREFETCH_BYTES,
        PersistedCacheIndex, file_length, parse_content_range, prefetch_bytes,
    };

    fn track(mid: &str, media_mid: &str, title: &str) -> Track {
        Track {
            song_id: None,
            singer_id: None,
            song_type: 0,
            mid: mid.to_owned(),
            media_mid: Some(media_mid.to_owned()),
            standard_size_bytes: None,
            high_size_bytes: None,
            lossless_size_bytes: None,
            hi_res_size_bytes: None,
            atmos_stereo_size_bytes: None,
            atmos_surround_size_bytes: None,
            master_size_bytes: None,
            title: title.to_owned(),
            artists: String::new(),
            artist_details: Vec::new(),
            album: String::new(),
            album_mid: String::new(),
            cover_url: None,
            duration_seconds: 0,
        }
    }

    #[test]
    fn cache_key_uses_stable_media_identity_and_quality() {
        let original = CacheIdentity::new(&track("song", "media", "Old title"), Quality::High);
        let renamed = CacheIdentity::new(&track("song", "media", "New title"), Quality::High);
        let lossless = CacheIdentity::new(&track("song", "media", "Old title"), Quality::Lossless);
        let replaced = CacheIdentity::new(&track("song", "media-v2", "Old title"), Quality::High);

        assert_eq!(original.key(), renamed.key());
        assert_ne!(original.key(), lossless.key());
        assert_ne!(original.key(), replaced.key());
        assert_eq!(original.key().len(), 32);
    }

    #[test]
    fn index_stays_unclean_until_initial_recovery_finishes() {
        let mut index = CacheIndex::default();
        index.update_entry("new".to_owned(), 4, 1);
        assert!(!index.persisted().clean);

        index.initialized = true;
        index.active_writes.insert("new".into());
        assert!(!index.persisted().clean);
        assert!(index.persisted().entries.is_empty());
        index.active_writes.clear();
        assert!(index.persisted().clean);
        assert_eq!(index.persisted().entries["new"].size_bytes, 4);
    }

    #[test]
    fn parses_http_content_range() {
        assert_eq!(
            parse_content_range("bytes 1024-2047/4096"),
            Some(ContentRange {
                start: 1024,
                total: Some(4096),
            })
        );
        assert_eq!(
            parse_content_range("bytes 1024-2047/*"),
            Some(ContentRange {
                start: 1024,
                total: None,
            })
        );
        assert_eq!(parse_content_range("invalid"), None);
    }

    #[test]
    fn prefetch_tracks_the_actual_or_expected_audio_bitrate() {
        assert_eq!(
            prefetch_bytes(None, 0, Quality::Standard),
            MIN_PREFETCH_BYTES
        );
        assert_eq!(prefetch_bytes(None, 0, Quality::High), MIN_PREFETCH_BYTES);
        assert_eq!(prefetch_bytes(None, 0, Quality::Lossless), 750_000);
        assert_eq!(prefetch_bytes(None, 0, Quality::HiRes), 3_000_000);
        assert_eq!(prefetch_bytes(None, 0, Quality::Master), MAX_PREFETCH_BYTES);
        assert_eq!(
            prefetch_bytes(Some(120_000_000), 240, Quality::Standard),
            3_000_000
        );
        assert_eq!(
            prefetch_bytes(Some(128 * 1024), 240, Quality::HiRes),
            128 * 1024
        );
    }

    #[tokio::test]
    async fn cache_limit_evicts_the_least_recently_used_entry() {
        let root = test_cache_dir();
        fs::create_dir_all(&root).expect("create cache directory");
        let cache = AudioCache::with_root_and_limit(root.clone(), 10)
            .expect("create size-limited audio cache");
        for key in ["older", "newer"] {
            let paths = CachePaths::new(&root, key);
            fs::write(paths.media, [0_u8; 6]).expect("write cached media");
            fs::write(paths.metadata, b"{}").expect("write cached metadata");
        }
        {
            let mut index = cache.index.lock().await;
            index.update_entry("older".to_owned(), 6, 1);
            index.update_entry("newer".to_owned(), 6, 2);
        }

        cache.enforce_limit().await.expect("enforce cache limit");

        assert!(!CachePaths::new(&root, "older").media.exists());
        assert!(CachePaths::new(&root, "newer").media.exists());
        let index = cache.index.lock().await;
        assert_eq!(index.total_size_bytes, 6);
        assert!(!index.entries.contains_key("older"));
        assert!(index.entries.contains_key("newer"));
        drop(index);
        fs::remove_dir_all(root).expect("remove test cache directory");
    }

    #[tokio::test]
    async fn cache_limit_never_evicts_an_active_entry() {
        let root = test_cache_dir();
        fs::create_dir_all(&root).expect("create cache directory");
        let cache = AudioCache::with_root_and_limit(root.clone(), 6)
            .expect("create size-limited audio cache");
        for key in ["active", "idle"] {
            let paths = CachePaths::new(&root, key);
            fs::write(paths.media, [0_u8; 6]).expect("write cached media");
            fs::write(paths.metadata, b"{}").expect("write cached metadata");
        }
        {
            let mut index = cache.index.lock().await;
            index.update_entry("active".to_owned(), 6, 1);
            index.update_entry("idle".to_owned(), 6, 2);
        }
        let lease = cache.lease("active");

        cache.enforce_limit().await.expect("enforce cache limit");

        assert!(CachePaths::new(&root, "active").media.exists());
        assert!(!CachePaths::new(&root, "idle").media.exists());
        drop(lease);
        fs::remove_dir_all(root).expect("remove test cache directory");
    }

    #[tokio::test]
    async fn unclean_index_is_rebuilt_from_cached_media() {
        let root = test_cache_dir();
        fs::create_dir_all(&root).expect("create cache directory");
        fs::write(CachePaths::new(&root, "recovered").media, [0_u8; 7])
            .expect("write cached media");
        let unclean = PersistedCacheIndex {
            schema_version: CACHE_INDEX_SCHEMA_VERSION,
            clean: false,
            entries: HashMap::new(),
        };
        fs::write(
            root.join(CACHE_INDEX_FILE),
            serde_json::to_vec(&unclean).expect("serialize unclean index"),
        )
        .expect("write unclean index");
        let cache = AudioCache::with_root(root.clone()).expect("create audio cache");

        cache.maintain().await.expect("rebuild cache index");

        let index = cache.index.lock().await;
        assert_eq!(index.total_size_bytes, 7);
        assert_eq!(index.entries["recovered"].size_bytes, 7);
        drop(index);
        let persisted: PersistedCacheIndex = serde_json::from_slice(
            &fs::read(root.join(CACHE_INDEX_FILE)).expect("read rebuilt index"),
        )
        .expect("parse rebuilt index");
        assert!(persisted.clean);
        fs::remove_dir_all(root).expect("remove test cache directory");
    }

    #[tokio::test]
    async fn test_cache_index_compatibility() {
        let root = test_cache_dir();
        fs::create_dir_all(&root).expect("create cache directory");
        let original = serde_json::json!({
            "schema_version": 1,
            "clean": true,
            "entries": {
                "older": { "size_bytes": 6, "last_accessed_secs": 1 },
                "newer": { "size_bytes": 7, "last_accessed_secs": 2 }
            }
        });
        let index_path = root.join(CACHE_INDEX_FILE);
        fs::write(&index_path, serde_json::to_vec(&original).unwrap()).unwrap();
        let cache = AudioCache::with_root(root.clone()).expect("create audio cache");

        cache.maintain().await.expect("load existing cache index");

        let index = cache.index.lock().await;
        assert_eq!(index.total_size_bytes, 13);
        assert_eq!(index.entries["older"].last_accessed_secs, 1);
        assert_eq!(index.entries["newer"].size_bytes, 7);
        drop(index);
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(index_path).unwrap()).unwrap();
        assert_eq!(saved, original);
        fs::remove_dir_all(root).expect("remove test cache directory");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn partial_cache_is_played_locally_and_resumed_with_http_range() {
        let payload: Arc<Vec<u8>> = Arc::new(
            (0..2 * 1024 * 1024)
                .map(|index| (index % 251) as u8)
                .collect(),
        );
        let requested_ranges = Arc::new(Mutex::new(Vec::new()));
        let first_full_request = Arc::new(AtomicBool::new(true));
        let head_requests = Arc::new(AtomicUsize::new(0));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test HTTP server");
        let address = listener.local_addr().expect("test server address");
        let prefix_read = Arc::new(tokio::sync::Notify::new());
        let server = {
            let prefix_read = prefix_read.clone();
            let payload = payload.clone();
            let requested_ranges = requested_ranges.clone();
            let head_requests = head_requests.clone();
            tokio::spawn(async move {
                while let Ok((socket, _)) = listener.accept().await {
                    let payload = payload.clone();
                    let requested_ranges = requested_ranges.clone();
                    let prefix_read = prefix_read.clone();
                    let first_full_request = first_full_request.clone();
                    let head_requests = head_requests.clone();
                    tokio::spawn(async move {
                        serve_audio_request(
                            socket,
                            payload,
                            requested_ranges,
                            first_full_request,
                            head_requests,
                            Some(prefix_read),
                        )
                        .await;
                    });
                }
            })
        };

        let root = test_cache_dir();
        let cache = AudioCache::with_root(root.clone()).expect("create test audio cache");
        let track = track("song", "media", "Streaming test");
        let identity = CacheIdentity::new(&track, Quality::High);
        let paths = CachePaths::new(&root, &identity.key());
        let url = format!("http://{address}/audio");

        let first = cache
            .prepare(&url, &track, Quality::High)
            .await
            .expect("prepare first stream");
        tokio::task::spawn_blocking(move || {
            let mut source = first.source;
            let mut buffer = vec![0; 128 * 1024];
            source.read_exact(&mut buffer).expect("read cached prefix");
        })
        .await
        .expect("first reader task");
        tokio::time::sleep(Duration::from_millis(100)).await;

        let partial_length = file_length(&paths.media).await.expect("partial cache file");
        assert!(partial_length >= MIN_PREFETCH_BYTES);
        assert!(partial_length < payload.len() as u64);
        assert!(
            cache
                .prepare_cached(&track, Quality::High, &CancellationToken::new())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(head_requests.load(Ordering::SeqCst), 0);

        let second = cache
            .prepare(&url, &track, Quality::High)
            .await
            .expect("prepare resumed stream");
        let resumed = tokio::time::timeout(
            Duration::from_secs(3),
            tokio::task::spawn_blocking(move || {
                let mut source = second.source;
                let mut bytes = vec![0; partial_length as usize];
                source
                    .read_exact(&mut bytes)
                    .expect("read prefix before response body");
                prefix_read.notify_one();
                source.read_to_end(&mut bytes).expect("read resumed stream");
                bytes
            }),
        )
        .await
        .expect("resume blocked on response body")
        .expect("resumed reader task");

        assert_eq!(resumed, payload.as_ref().as_slice());
        assert_eq!(
            requested_ranges
                .lock()
                .expect("requested range lock")
                .last()
                .copied(),
            Some(partial_length)
        );
        assert_eq!(
            fs::read(&paths.media).expect("completed cache file"),
            payload.as_ref().as_slice()
        );

        assert_eq!(head_requests.load(Ordering::SeqCst), 1);
        let request_count = requested_ranges.lock().expect("requested range lock").len();
        let cached = cache
            .prepare(&url, &track, Quality::High)
            .await
            .expect("prepare completed cache");
        assert!(matches!(&cached.source, CachedAudioSource::Complete { .. }));
        let cached_bytes = tokio::task::spawn_blocking(move || {
            let mut source = cached.source;
            let mut bytes = Vec::new();
            source
                .read_to_end(&mut bytes)
                .expect("read completed cache");
            bytes
        })
        .await
        .expect("cached reader task");
        assert_eq!(cached_bytes, payload.as_ref().as_slice());
        assert_eq!(head_requests.load(Ordering::SeqCst), 1);
        assert_eq!(
            requested_ranges.lock().expect("requested range lock").len(),
            request_count
        );

        let reopened = AudioCache::with_root(root.clone()).unwrap();
        let cached = reopened.prepare(&url, &track, Quality::High).await.unwrap();
        assert!(matches!(cached.source, CachedAudioSource::Complete { .. }));
        assert_eq!(head_requests.load(Ordering::SeqCst), 1);
        server.abort();
        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reconnect_rotates_to_the_next_cached_cdn() {
        let payload: Arc<Vec<u8>> = Arc::new(
            (0..2 * 1024 * 1024)
                .map(|index| (index % 251) as u8)
                .collect(),
        );
        let primary_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind primary CDN");
        let primary_address = primary_listener.local_addr().expect("primary CDN address");
        let primary_server = {
            let payload = payload.clone();
            tokio::spawn(async move {
                while let Ok((socket, _)) = primary_listener.accept().await {
                    let payload = payload.clone();
                    tokio::spawn(async move {
                        serve_truncated_audio_request(socket, payload).await;
                    });
                }
            })
        };

        let backup_ranges = Arc::new(Mutex::new(Vec::new()));
        let backup_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind backup CDN");
        let backup_address = backup_listener.local_addr().expect("backup CDN address");
        let backup_server = {
            let payload = payload.clone();
            let backup_ranges = backup_ranges.clone();
            tokio::spawn(async move {
                while let Ok((socket, _)) = backup_listener.accept().await {
                    let payload = payload.clone();
                    let backup_ranges = backup_ranges.clone();
                    tokio::spawn(async move {
                        serve_audio_request(
                            socket,
                            payload,
                            backup_ranges,
                            Arc::new(AtomicBool::new(false)),
                            Arc::new(AtomicUsize::new(0)),
                            None,
                        )
                        .await;
                    });
                }
            })
        };

        let root = test_cache_dir();
        let cache = AudioCache::with_root(root.clone()).expect("create test audio cache");
        let track = track("cdn-song", "cdn-media", "CDN failover test");
        let prepared = cache
            .prepare_with_fallbacks(
                vec![
                    format!("http://{primary_address}/audio"),
                    format!("http://{backup_address}/audio"),
                ],
                &track,
                Quality::High,
                &CancellationToken::new(),
            )
            .await
            .expect("prepare stream from primary CDN");
        let bytes = tokio::task::spawn_blocking(move || {
            let mut source = prepared.source;
            let mut bytes = Vec::new();
            source
                .read_to_end(&mut bytes)
                .expect("resume stream from backup CDN");
            bytes
        })
        .await
        .expect("CDN failover reader task");

        assert_eq!(bytes, payload.as_ref().as_slice());
        assert!(!backup_ranges.lock().expect("backup range lock").is_empty());

        primary_server.abort();
        backup_server.abort();
        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn test_cancel_stream_preparation() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/audio", listener.local_addr().unwrap());
        let root = test_cache_dir();
        let cache = AudioCache::with_root(root.clone()).unwrap();
        let track = track("song", "media", "Cancelled");
        let cancel = CancellationToken::new();
        let request = cache.prepare_with_fallbacks(vec![url], &track, Quality::High, &cancel);
        tokio::pin!(request);
        let _socket = tokio::select! {
            result = &mut request => panic!("unexpected response: {:?}", result.err()),
            result = listener.accept() => result.unwrap(),
        };
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(1), request)
            .await
            .unwrap();
        assert!(result.is_err());
        let key = CacheIdentity::new(&track, Quality::High).key();
        assert!(cache.key_lock(&key).try_lock_owned().is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn uncached_seek_requests_the_target_http_range() {
        let payload: Arc<Vec<u8>> = Arc::new(
            (0..2 * 1024 * 1024)
                .map(|index| (index % 251) as u8)
                .collect(),
        );
        let requested_ranges = Arc::new(Mutex::new(Vec::new()));
        let first_full_request = Arc::new(AtomicBool::new(true));
        let head_requests = Arc::new(AtomicUsize::new(0));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test HTTP server");
        let address = listener.local_addr().expect("test server address");
        let server = {
            let payload = payload.clone();
            let requested_ranges = requested_ranges.clone();
            let head_requests = head_requests.clone();
            tokio::spawn(async move {
                while let Ok((socket, _)) = listener.accept().await {
                    let payload = payload.clone();
                    let requested_ranges = requested_ranges.clone();
                    let first_full_request = first_full_request.clone();
                    let head_requests = head_requests.clone();
                    tokio::spawn(async move {
                        serve_audio_request(
                            socket,
                            payload,
                            requested_ranges,
                            first_full_request,
                            head_requests,
                            None,
                        )
                        .await;
                    });
                }
            })
        };

        let root = test_cache_dir();
        let cache = AudioCache::with_root(root.clone()).expect("create test audio cache");
        let track = track("seek-song", "seek-media", "Seek test");
        let url = format!("http://{address}/audio");
        let prepared = cache
            .prepare_with_fallbacks(vec![url], &track, Quality::High, &CancellationToken::new())
            .await
            .expect("prepare seekable stream");
        let seek_start = 1600 * 1024_u64;
        let read_len = 64 * 1024;
        let bytes = tokio::task::spawn_blocking(move || {
            let mut source = prepared.source;
            source
                .seek(SeekFrom::Start(seek_start))
                .expect("seek to uncached range");
            let mut bytes = vec![0; read_len];
            source.read_exact(&mut bytes).expect("read sought range");
            bytes
        })
        .await
        .expect("seek reader task");

        assert_eq!(
            bytes,
            payload[seek_start as usize..seek_start as usize + read_len]
        );
        assert!(
            requested_ranges
                .lock()
                .expect("requested range lock")
                .contains(&seek_start)
        );
        assert_eq!(head_requests.load(Ordering::SeqCst), 0);

        server.abort();
        let _ = fs::remove_dir_all(root);
    }

    fn test_cache_dir() -> std::path::PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!("lyrune-cache-test-{}-{nonce}", std::process::id()))
    }

    async fn serve_audio_request(
        mut socket: TcpStream,
        payload: Arc<Vec<u8>>,
        requested_ranges: Arc<Mutex<Vec<u64>>>,
        first_full_request: Arc<AtomicBool>,
        head_requests: Arc<AtomicUsize>,
        prefix_read: Option<Arc<tokio::sync::Notify>>,
    ) {
        let mut request = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            let Ok(read) = socket.read(&mut buffer).await else {
                return;
            };
            if read == 0 {
                return;
            }
            request.extend_from_slice(&buffer[..read]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }

        let request = String::from_utf8_lossy(&request);
        let is_head = request.starts_with("HEAD ");
        let range = request.lines().find_map(|line| {
            let line = line.trim().to_ascii_lowercase();
            let range = line.strip_prefix("range: bytes=")?;
            let (start, end) = range.split_once('-')?;
            Some((start.parse::<u64>().ok()?, end.parse::<u64>().ok()))
        });

        if is_head {
            head_requests.fetch_add(1, Ordering::SeqCst);
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"stream-v1\"\r\n\
                 Accept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            let _ = socket.write_all(headers.as_bytes()).await;
            return;
        }

        let start = range.map_or(0, |range| range.0) as usize;
        let end = range
            .and_then(|range| range.1)
            .map_or(payload.len() - 1, |end| end as usize)
            .min(payload.len() - 1);
        if let Some((start, _)) = range {
            requested_ranges
                .lock()
                .expect("requested range lock")
                .push(start);
        }
        let status = if range.is_some() {
            "206 Partial Content"
        } else {
            "200 OK"
        };
        let mut headers = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nETag: \"stream-v1\"\r\n\
             Accept-Ranges: bytes\r\n",
            end - start + 1
        );
        if range.is_some() {
            headers.push_str(&format!(
                "Content-Range: bytes {start}-{end}/{}\r\n",
                payload.len(),
            ));
        }
        headers.push_str("Connection: close\r\n\r\n");
        if socket.write_all(headers.as_bytes()).await.is_err() {
            return;
        }

        if range.is_none() && first_full_request.swap(false, Ordering::SeqCst) {
            let initial = 1100 * 1024;
            if socket.write_all(&payload[..initial]).await.is_err() {
                return;
            }
            let _ = socket.flush().await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            let _ = socket.write_all(&payload[initial..]).await;
        } else {
            if let Some(prefix_read) = prefix_read
                && start > 0
            {
                prefix_read.notified().await;
            }
            let _ = socket.write_all(&payload[start..=end]).await;
        }
    }

    async fn serve_truncated_audio_request(mut socket: TcpStream, payload: Arc<Vec<u8>>) {
        let mut request = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            let Ok(read) = socket.read(&mut buffer).await else {
                return;
            };
            if read == 0 {
                return;
            }
            request.extend_from_slice(&buffer[..read]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }

        let request = String::from_utf8_lossy(&request);
        if request.starts_with("HEAD ") {
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"stream-v1\"\r\n\
                 Accept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            let _ = socket.write_all(headers.as_bytes()).await;
            return;
        }
        if request
            .lines()
            .any(|line| line.to_ascii_lowercase().starts_with("range:"))
        {
            let _ = socket
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
                .await;
            return;
        }

        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"stream-v1\"\r\n\
             Accept-Ranges: bytes\r\nConnection: close\r\n\r\n",
            payload.len()
        );
        if socket.write_all(headers.as_bytes()).await.is_ok() {
            let _ = socket.write_all(&payload[..512 * 1024]).await;
        }
    }
}
