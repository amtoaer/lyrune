mod cache;
mod player;

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use lyrune_api::{CredentialSession, PlaybackOption, ProtocolClient, Quality, Track};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use cache::PreparedStream;
pub use cache::{AudioCache, audio_cache_limit_bytes, cache_key};
pub use player::{AudioPlayer, PreparedPlayback};

#[derive(Clone)]
pub struct PlaybackLocation {
    pub track_mid: String,
    pub quality: Quality,
    pub options: Arc<[PlaybackOption]>,
}

async fn prepare_playback_option(
    audio_cache: &AudioCache,
    option: &PlaybackOption,
    track: &Track,
    cancel: &CancellationToken,
) -> anyhow::Result<PreparedStream> {
    let mut urls = Vec::with_capacity(1 + option.fallback_urls.len());
    for url in option.urls() {
        if !url.trim().is_empty() && !urls.contains(&url) {
            urls.push(url);
        }
    }
    if option.encrypted {
        let ekey = option.ekey.as_deref().context("QQ 音乐加密音源缺少 ekey")?;
        audio_cache
            .prepare_encrypted(&urls, ekey, track, option.quality, cancel)
            .await
    } else {
        audio_cache
            .prepare_with_fallbacks(&urls, track, option.quality, cancel)
            .await
    }
}

pub enum PlaybackLoadEvent {
    ResolvingOptions,
    Options(Vec<Quality>),
    Finished(anyhow::Result<(PreparedPlayback, PlaybackLocation, Vec<Quality>)>),
}

// 只准备音源，不读取或修改界面状态；返回后仍由 GPUI 接收端检查播放版本。
#[allow(clippy::too_many_arguments)]
pub async fn prepare_playback(
    audio_cache: &AudioCache,
    client: &ProtocolClient,
    credential: &CredentialSession,
    track: &Track,
    desired_quality: Quality,
    resume_at: Duration,
    mut options: Arc<[PlaybackOption]>,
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
            options = client.playback_options(credential, track).await?.into();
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

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    use tokio::net::TcpListener;

    use super::*;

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
        drop(prepare(&track, Quality::High, Arc::from([option])).await?);
        server.await??;
        let (_, location, available) = prepare(&track, Quality::Master, Arc::from([])).await?;
        assert_eq!(location.quality, Quality::High);
        assert!(location.options.is_empty());
        assert_eq!(available, [Quality::High]);
        assert!(events.try_recv().is_err());

        track.lossless_size_bytes = None;
        assert!(
            prepare(&track, Quality::Master, Arc::from([]))
                .await
                .is_err()
        );
        assert!(matches!(
            events.try_recv(),
            Ok(PlaybackLoadEvent::ResolvingOptions)
        ));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
