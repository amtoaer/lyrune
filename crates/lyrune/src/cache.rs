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
use tokio_util::io::ReaderStream;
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
        formatter.write_str(&t!("cache.ekey_mismatch"))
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
        PersistedCacheIndex {
            schema_version: CACHE_INDEX_SCHEMA_VERSION,
            clean: self.initialized && self.active_writes.is_empty(),
            entries: self.entries.clone(),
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
            ProjectDirs::from("dev", "lyrune", "Lyrune").context(t!("cache.dir_unknown"))?;
        Self::with_root_and_limit(project_dirs.cache_dir().join("audio-v1"), max_size_bytes)
    }

    #[cfg(test)]
    fn with_root(root: PathBuf) -> Result<Self> {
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
            .context(t!("cache.http_client_failed"))?;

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
            .context(t!("cache.create_dir_failed"))?;
        let index_path = self.root.join(CACHE_INDEX_FILE);
        let persisted = tokio::fs::read(&index_path)
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice::<PersistedCacheIndex>(&bytes).ok())
            .filter(|index| index.schema_version == CACHE_INDEX_SCHEMA_VERSION && index.clean);
        let entries = match persisted {
            Some(index) => index.entries,
            None => rebuild_cache_index(self.root.as_ref()).await?,
        };

        self.index.lock().await.replace_entries(entries);
        self.persist_index().await
    }

    async fn persist_index(&self) -> Result<()> {
        let _write = self.index_write_lock.lock().await;
        let (persisted, revision) = {
            let index = self.index.lock().await;
            (index.persisted(), index.revision)
        };
        tokio::fs::create_dir_all(self.root.as_ref())
            .await
            .context(t!("cache.create_dir_failed"))?;
        let bytes = serde_json::to_vec(&persisted).context(t!("cache.index_serialize_failed"))?;
        let temporary_path = self.root.join(CACHE_INDEX_TEMP_FILE);
        let index_path = self.root.join(CACHE_INDEX_FILE);
        let mut temporary = tokio::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temporary_path)
            .await
            .context(t!("cache.index_temp_create_failed"))?;
        temporary
            .write_all(&bytes)
            .await
            .context(t!("cache.index_temp_write_failed"))?;
        // 等待 Tokio 完成写入再替换文件，磁盘回写交给内核。
        temporary
            .flush()
            .await
            .context(t!("cache.index_temp_sync_failed"))?;
        drop(temporary);
        tokio::fs::rename(&temporary_path, &index_path)
            .await
            .context(t!("cache.index_replace_failed"))?;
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
        let _ = self.persist_index().await;
        let _ = self.enforce_limit().await;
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
        self.prepare_inner(vec![url.to_owned()], track, quality, true)
            .await
    }

    pub async fn prepare_with_fallbacks(
        &self,
        urls: Vec<String>,
        track: &Track,
        quality: Quality,
    ) -> Result<PreparedStream> {
        self.prepare_inner(urls, track, quality, true).await
    }

    pub async fn prepare_encrypted(
        &self,
        urls: Vec<String>,
        ekey: &str,
        track: &Track,
        quality: Quality,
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
            .prepare_encrypted_once(urls.clone(), ekey, track, quality, format)
            .await
        {
            Err(error) if error.downcast_ref::<EncryptedCacheMismatch>().is_some() => {
                self.invalidate_encrypted_cache(track, quality, &source_variant)
                    .await?;
                self.prepare_encrypted_once(urls, ekey, track, quality, format)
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
    ) -> Result<PreparedStream> {
        let urls = unique_urls(urls);
        let first_url = urls.first().context(t!("cache.no_encrypted_url"))?;
        let source_variant = encrypted_source_variant(first_url);
        tokio::fs::create_dir_all(self.root.as_ref())
            .await
            .context(t!("cache.create_dir_failed"))?;
        let identity = CacheIdentity::encrypted(track, quality, &source_variant);
        let key = identity.key();
        let guard = self.key_lock(&key).lock_owned().await;
        let paths = CachePaths::new(self.root.as_ref(), &key);
        let mut metadata = read_metadata(&paths.metadata).await;
        let mut existing_length = file_length(&paths.media).await.unwrap_or_default();
        if metadata
            .as_ref()
            .is_some_and(|metadata| metadata.identity != identity)
            || (existing_length > 0 && metadata.is_none())
        {
            reset_media(&paths.media).await?;
            metadata = None;
            existing_length = 0;
        }

        let remote = self.inspect_remote(first_url).await.ok();
        if let (Some(cached_metadata), Some(remote)) = (&metadata, &remote)
            && cached_metadata.conflicts_with(remote)
        {
            reset_media(&paths.media).await?;
            metadata = None;
            existing_length = 0;
        }
        let expected_length = remote
            .as_ref()
            .and_then(|remote| remote.content_length)
            .or_else(|| {
                metadata
                    .as_ref()
                    .and_then(|metadata| metadata.content_length)
            });
        if expected_length.is_some_and(|expected| existing_length > expected) {
            reset_media(&paths.media).await?;
            metadata = None;
            existing_length = 0;
        }
        if metadata
            .as_ref()
            .is_some_and(|metadata| metadata.complete && expected_length == Some(existing_length))
        {
            let path = paths.media;
            let ekey = ekey.to_owned();
            let length = expected_length.context(t!("cache.encrypted_missing_length"))?;
            // 等待方取消时阻塞任务仍会继续；缓存锁随任务移动，避免探测途中被重写。
            let (source, guard) = tokio::task::spawn_blocking(move || {
                let source = open_validated_encrypted_file(&path, &ekey, length, format);
                (source, guard)
            })
            .await
            .context(t!("cache.encrypted_cache_probe_failed"))?;
            let source = source?;
            self.record_access(&key, existing_length).await;
            drop(guard);
            return Ok(PreparedStream {
                source: CachedAudioSource::Encrypted {
                    source,
                    _lease: self.lease(&key),
                },
                content_length: expected_length,
                format_hint: format.hint(),
                cancellation: None,
            });
        }

        let validator = metadata
            .as_ref()
            .and_then(CacheMetadata::if_range_validator)
            .map(str::to_owned);
        let (response, resume_from, active_url) = self
            .open_stream_response(&urls, &paths.media, existing_length, validator.as_deref())
            .await
            .context(t!("cache.encrypted_open_failed"))?;
        if existing_length > 0 && resume_from == 0 {
            metadata = None;
        }
        let response_remote = RemoteMetadata::from_response(&response, resume_from);
        let content_length = response_remote
            .content_length
            .or(expected_length)
            .or_else(|| {
                response
                    .content_length()
                    .map(|remaining| resume_from.saturating_add(remaining))
            })
            .context(t!("cache.encrypted_missing_content_length"))?;
        if content_length == 0 {
            bail!(t!("cache.encrypted_empty"));
        }
        let metadata = CacheMetadata {
            schema_version: CACHE_SCHEMA_VERSION,
            identity,
            content_length: Some(content_length),
            etag: response_remote
                .etag
                .or_else(|| remote.as_ref().and_then(|remote| remote.etag.clone()))
                .or_else(|| metadata.as_ref().and_then(|metadata| metadata.etag.clone())),
            last_modified: response_remote
                .last_modified
                .or_else(|| {
                    remote
                        .as_ref()
                        .and_then(|remote| remote.last_modified.clone())
                })
                .or_else(|| {
                    metadata
                        .as_ref()
                        .and_then(|metadata| metadata.last_modified.clone())
                }),
            content_type: response_remote
                .content_type
                .or_else(|| {
                    remote
                        .as_ref()
                        .and_then(|remote| remote.content_type.clone())
                })
                .or_else(|| {
                    metadata
                        .as_ref()
                        .and_then(|metadata| metadata.content_type.clone())
                }),
            complete: false,
        };
        let (download, cancellation) = self
            .start_stream_download(
                urls,
                response,
                resume_from,
                active_url,
                paths,
                key.clone(),
                existing_length,
                metadata,
                track.duration_seconds,
                quality,
                guard,
            )
            .await
            .context(t!("cache.encrypted_init_failed"))?;
        let cipher = QmcCipher::from_ekey(ekey).map_err(|_| anyhow!(t!("cache.invalid_ekey")))?;
        let download = tokio::task::spawn_blocking(move || {
            validate_decrypted_source(DecryptReader::new(download, cipher, content_length), format)
        })
        .await
        .context(t!("cache.encrypted_stream_probe_failed"))??;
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

    async fn invalidate_encrypted_cache(
        &self,
        track: &Track,
        quality: Quality,
        source_variant: &str,
    ) -> Result<()> {
        let key = CacheIdentity::encrypted(track, quality, source_variant).key();
        let _guard = self.key_lock(&key).lock_owned().await;
        let paths = CachePaths::new(self.root.as_ref(), &key);
        reset_media(&paths.media).await?;
        let _ = tokio::fs::remove_file(&paths.metadata).await;
        self.record_access(&key, 0).await;
        Ok(())
    }

    // 测试入口跳过远端校验，直接验证 seek 发出的 Range 请求且不发送 HEAD；
    // 正式播放仍通过 prepare_with_fallbacks 走远端校验流程。
    #[cfg(test)]
    pub async fn prepare_for_seek(
        &self,
        url: &str,
        track: &Track,
        quality: Quality,
    ) -> Result<PreparedStream> {
        self.prepare_inner(vec![url.to_owned()], track, quality, false)
            .await
    }

    async fn prepare_inner(
        &self,
        urls: Vec<String>,
        track: &Track,
        quality: Quality,
        validate_remote: bool,
    ) -> Result<PreparedStream> {
        let urls = unique_urls(urls);
        let primary_url = urls.first().context(t!("cache.no_url"))?;
        tokio::fs::create_dir_all(self.root.as_ref())
            .await
            .context(t!("cache.create_dir_failed"))?;

        let identity = CacheIdentity::new(track, quality);
        let key = identity.key();
        let lock = self.key_lock(&key);
        let guard = lock.lock_owned().await;
        let paths = CachePaths::new(self.root.as_ref(), &key);

        let mut metadata = read_metadata(&paths.metadata).await;
        let mut existing_length = file_length(&paths.media).await.unwrap_or_default();
        if metadata
            .as_ref()
            .is_some_and(|metadata| metadata.identity != identity)
            || (existing_length > 0 && metadata.is_none())
        {
            reset_media(&paths.media).await?;
            metadata = None;
            existing_length = 0;
        }

        let remote = if validate_remote {
            self.inspect_remote(primary_url).await.ok()
        } else {
            None
        };
        if let (Some(cached_metadata), Some(remote)) = (&metadata, &remote)
            && cached_metadata.conflicts_with(remote)
        {
            reset_media(&paths.media).await?;
            metadata = None;
            existing_length = 0;
        }

        if validate_remote
            && existing_length > 0
            && !has_shared_validator(metadata.as_ref(), remote.as_ref())
            && self
                .prefix_matches(primary_url, &paths.media, existing_length)
                .await
                .is_ok_and(|matches| !matches)
        {
            reset_media(&paths.media).await?;
            metadata = None;
            existing_length = 0;
        }

        let expected_length = remote
            .as_ref()
            .and_then(|remote| remote.content_length)
            .or_else(|| {
                metadata
                    .as_ref()
                    .and_then(|metadata| metadata.content_length)
            });
        if expected_length.is_some_and(|expected| existing_length > expected) {
            reset_media(&paths.media).await?;
            metadata = None;
            existing_length = 0;
        }

        if existing_length > 0
            && expected_length == Some(existing_length)
            && metadata.as_ref().is_some_and(|metadata| metadata.complete)
        {
            let path = paths.media;
            let (source, _guard) = tokio::task::spawn_blocking(move || {
                let source = File::open(path);
                (source, guard)
            })
            .await
            .context(t!("cache.open_task_failed"))?;
            let source = source.context(t!("cache.open_cached_failed"))?;
            self.record_access(&key, existing_length).await;
            return Ok(PreparedStream {
                source: CachedAudioSource::Complete {
                    source,
                    _lease: self.lease(&key),
                },
                content_length: Some(existing_length),
                format_hint: quality_format_hint(quality),
                cancellation: None,
            });
        }
        if existing_length > 0 && expected_length == Some(existing_length) {
            reset_media(&paths.media).await?;
            metadata = None;
            existing_length = 0;
        }

        let validator = metadata
            .as_ref()
            .and_then(CacheMetadata::if_range_validator)
            .map(str::to_owned);
        let (response, resume_from, active_url) = self
            .open_stream_response(&urls, &paths.media, existing_length, validator.as_deref())
            .await?;
        if existing_length > 0 && resume_from == 0 {
            metadata = None;
        }

        let response_remote = RemoteMetadata::from_response(&response, resume_from);
        let content_length = response_remote
            .content_length
            .or(expected_length)
            .or_else(|| {
                response
                    .content_length()
                    .map(|remaining| resume_from.saturating_add(remaining))
            });
        if content_length == Some(0) {
            bail!(t!("cache.empty_stream"));
        }

        let metadata = CacheMetadata {
            schema_version: CACHE_SCHEMA_VERSION,
            identity,
            content_length,
            etag: response_remote
                .etag
                .or_else(|| remote.as_ref().and_then(|remote| remote.etag.clone()))
                .or_else(|| metadata.as_ref().and_then(|metadata| metadata.etag.clone())),
            last_modified: response_remote
                .last_modified
                .or_else(|| {
                    remote
                        .as_ref()
                        .and_then(|remote| remote.last_modified.clone())
                })
                .or_else(|| {
                    metadata
                        .as_ref()
                        .and_then(|metadata| metadata.last_modified.clone())
                }),
            content_type: response_remote
                .content_type
                .or_else(|| {
                    remote
                        .as_ref()
                        .and_then(|remote| remote.content_type.clone())
                })
                .or_else(|| {
                    metadata
                        .as_ref()
                        .and_then(|metadata| metadata.content_type.clone())
                }),
            complete: false,
        };
        let content_length = metadata.content_length;
        let (download, cancellation) = self
            .start_stream_download(
                urls,
                response,
                resume_from,
                active_url,
                paths,
                key.clone(),
                existing_length,
                metadata,
                track.duration_seconds,
                quality,
                guard,
            )
            .await
            .context(t!("cache.stream_init_failed"))?;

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
        existing_length: u64,
        metadata: CacheMetadata,
        track_duration: u64,
        quality: Quality,
        guard: OwnedMutexGuard<()>,
    ) -> Result<(StreamingSource, CancellationToken)> {
        write_metadata(&paths.metadata, &metadata).await?;
        let local_stream: ByteStream = if resume_from > 0 {
            let local = tokio::fs::File::open(&paths.media)
                .await
                .context(t!("cache.partial_read_failed"))?;
            Box::new(ReaderStream::new(local.take(resume_from)))
        } else {
            Box::new(futures_util::stream::empty())
        };
        let network_stream = response
            .bytes_stream()
            .map(|chunk| chunk.map_err(|error| io::Error::other(error.to_string())));
        let stream: ByteStream = Box::new(local_stream.chain(network_stream));
        self.begin_cache_write(&key, existing_length).await;
        let content_length = metadata.content_length;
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
        let settings = Settings::default()
            .prefetch_bytes(prefetch_bytes(content_length, track_duration, quality))
            .retry_timeout(Duration::from_secs(5));
        let download = match StreamDownload::from_stream(
            source,
            CacheStorageProvider {
                path: paths.media.clone(),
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
            .context(t!("cache.remote_check_failed"))?
            .error_for_status()
            .context(t!("cache.remote_check_rejected"))?;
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
            .context(t!("cache.verify_failed"))?
            .error_for_status()
            .context(t!("cache.verify_rejected"))?;

        let mut remote_prefix = Vec::with_capacity(probe_length as usize);
        let mut stream = response.bytes_stream();
        while remote_prefix.len() < probe_length as usize {
            let Some(chunk) = stream.next().await else {
                break;
            };
            let chunk = chunk.context(t!("cache.verify_read_failed"))?;
            let remaining = probe_length as usize - remote_prefix.len();
            remote_prefix.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        }

        let mut local = tokio::fs::File::open(path)
            .await
            .context(t!("cache.verify_open_failed"))?;
        let mut local_prefix = vec![0; probe_length as usize];
        local
            .read_exact(&mut local_prefix)
            .await
            .context(t!("cache.length_mismatch"))?;

        Ok(remote_prefix == local_prefix)
    }

    async fn open_stream_response(
        &self,
        urls: &[String],
        path: &Path,
        existing_length: u64,
        validator: Option<&str>,
    ) -> Result<(Response, u64, usize)> {
        let mut last_error = None;
        for (index, url) in urls.iter().enumerate() {
            match self
                .open_stream_response_from(url, path, existing_length, validator)
                .await
            {
                Ok((response, resume_from)) => return Ok((response, resume_from, index)),
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow!(t!("cache.no_url"))))
    }

    async fn open_stream_response_from(
        &self,
        url: &str,
        path: &Path,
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
            .context(t!("cache.cdn_timeout"))?
            .context(t!("cache.stream_request_failed"))?;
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
                .context(t!("cache.url_rejected"))?;
            if existing_length > 0 {
                reset_media(path).await?;
            }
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
        .context(t!("cache.full_cdn_timeout"))?
        .context(t!("cache.full_request_failed"))?
        .error_for_status()
        .context(t!("cache.full_url_rejected"))?;
        reset_media(path).await?;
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

impl CacheMetadata {
    fn conflicts_with(&self, remote: &RemoteMetadata) -> bool {
        self.schema_version != CACHE_SCHEMA_VERSION
            || different(self.content_length, remote.content_length)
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

fn has_shared_validator(metadata: Option<&CacheMetadata>, remote: Option<&RemoteMetadata>) -> bool {
    let Some((metadata, remote)) = metadata.zip(remote) else {
        return false;
    };
    (metadata.etag.is_some() && remote.etag.is_some())
        || (metadata.last_modified.is_some() && remote.last_modified.is_some())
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
    let file = File::open(path).context(t!("cache.encrypted_verify_open_failed"))?;
    let cipher = QmcCipher::from_ekey(ekey).map_err(|_| anyhow!(t!("cache.invalid_ekey")))?;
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
        .context(t!("cache.encrypted_header_failed"))?;
    source
        .seek(SeekFrom::Start(0))
        .context(t!("cache.encrypted_reset_failed"))?;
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
    let bytes = serde_json::to_vec(metadata).context(t!("cache.metadata_serialize_failed"))?;
    tokio::fs::write(path, bytes)
        .await
        .context(t!("cache.metadata_save_failed"))
}

async fn reset_media(path: &Path) -> Result<()> {
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .await
        .context(t!("cache.reset_stale_failed"))?;
    file.sync_data().await.context(t!("cache.sync_failed"))?;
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
        .context(t!("cache.scan_failed"))?;
    while let Some(entry) = directory
        .next_entry()
        .await
        .context(t!("cache.scan_entry_failed"))?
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
}

impl StorageProvider for CacheStorageProvider {
    type Reader = File;
    type Writer = File;

    fn into_reader_writer(
        self,
        _content_length: Option<u64>,
    ) -> io::Result<(Self::Reader, Self::Writer)> {
        let mut writer = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&self.path)?;
        writer.seek(SeekFrom::Start(0))?;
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
        Err(last_error.unwrap_or_else(|| io::Error::other(t!("cache.no_cdn_node"))))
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
            .map_err(|_| io::Error::other(t!("cache.range_timeout")))?
            .map_err(|error| io::Error::other(t!("cache.range_failed", error = error)))?;

        if response.status() != StatusCode::PARTIAL_CONTENT {
            return Err(io::Error::other(t!(
                "cache.range_not_accepted",
                status = response.status()
            )));
        }
        let response_start = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range)
            .map(|range| range.start);
        if response_start != Some(expected_start) {
            return Err(io::Error::other(t!(
                "cache.range_wrong_start",
                expected = expected_start,
                actual = format!("{response_start:?}")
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

    use super::{
        AudioCache, CACHE_INDEX_FILE, CACHE_INDEX_SCHEMA_VERSION, CacheIdentity, CacheIndex,
        CachePaths, CachedAudioSource, ContentRange, MAX_PREFETCH_BYTES, MIN_PREFETCH_BYTES,
        PersistedCacheIndex, file_length, parse_content_range, prefetch_bytes,
    };

    fn track(mid: &str, media_mid: &str, title: &str) -> Track {
        Track {
            song_id: None,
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
        assert!(index.persisted().clean);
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

        let second = cache
            .prepare(&url, &track, Quality::High)
            .await
            .expect("prepare resumed stream");
        let resumed = tokio::task::spawn_blocking(move || {
            let mut source = second.source;
            let mut bytes = Vec::new();
            source.read_to_end(&mut bytes).expect("read resumed stream");
            bytes
        })
        .await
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
        assert_eq!(
            requested_ranges.lock().expect("requested range lock").len(),
            request_count
        );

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
            .prepare_for_seek(&url, &track, Quality::High)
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
