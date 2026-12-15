use std::io::Write as _;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, ensure};
use base64::Engine as _;
use flate2::{Compression, read::ZlibDecoder, write::GzEncoder};
use md5::{Digest as _, Md5};
use quick_xml::escape::escape;
use reqwest::Url;
use reqwest::header::{CONTENT_ENCODING, USER_AGENT};
use serde::Deserialize;
use serde_json::json;

use super::response::integer_field;
use super::{MOBILE_CLIENT_VERSION, MOBILE_QIMEI36, MOBILE_UID, Platform, ProtocolClient};
use crate::{CredentialSession, QqCredential, Quality, Track};

impl ProtocolClient {
    pub async fn report_recent_play(
        &self,
        credential: &CredentialSession,
        song_id: u64,
    ) -> Result<()> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let data = self
            .call(
                "music.musicasset.PlayRecentlyWrite",
                "ReportPlayRecentlyInfo",
                json!({"data": [{
                    "id": song_id.to_string(),
                    "type": 2,
                    "lastTime": now,
                    "listenCnt": 1,
                }]}),
                credential,
                Platform::Android,
            )
            .await
            .context("无法同步 QQ 音乐最近播放")?;
        let ret = integer_field(&data, &["ret"]).context("最近播放回执缺少 ret")?;
        ensure!(ret == 0, "最近播放上报错误码 {ret}");
        Ok(())
    }

    pub async fn report_playback(
        &self,
        credential: &CredentialSession,
        track: &Track,
        quality: Quality,
        url: Option<&str>,
        played: Duration,
    ) -> Result<()> {
        if played.as_secs() == 0 {
            return Ok(());
        }
        // 直接命中音频缓存时没有播放地址，只在结算时查询对应音质的凭证。
        let options;
        let url = match url {
            Some(url) => url,
            None => {
                options = self
                    .playback_options_for(credential, track, &[quality])
                    .await?;
                &options.first().context("无法获取听歌上报凭证")?.url
            }
        };
        let current = credential.ensure_fresh().await?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let body = report_body(&current, track, url, played.as_secs(), now)?;
        let bytes = self
            .client
            .post("https://stat6.y.qq.com/android/fcgi-bin/imusic_tj")
            .header(
                USER_AGENT,
                format!("QQMusic {MOBILE_CLIENT_VERSION}(android 10)"),
            )
            .header(CONTENT_ENCODING, "gzip")
            .body(body)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?;
        #[derive(Deserialize)]
        struct Receipt {
            code: i64,
        }
        let payload = bytes
            .strip_prefix(&[0; 5])
            .context("听歌上报回执格式无效")?;
        let receipt: Receipt = serde_json::from_reader(ZlibDecoder::new(payload))?;
        ensure!(receipt.code == 0, "听歌上报错误码 {}", receipt.code);
        Ok(())
    }
}

fn report_body(
    credential: &QqCredential,
    track: &Track,
    url: &str,
    seconds: u64,
    now: u64,
) -> Result<Vec<u8>> {
    let url = Url::parse(url)?;
    let (_, vkey) = url
        .query_pairs()
        .find(|(name, value)| name == "vkey" && !value.is_empty())
        .context("播放地址缺少 vkey")?;
    let uin = credential.music_id;
    let guid = escape(&credential.client_guid);
    let timekey = hex::encode_upper(Md5::digest(format!("{now}{seconds}{uin}gk2$Lh-&l4#!4iow")));
    let extra = base64::engine::general_purpose::STANDARD.encode(format!(
        r#"{{"app_time":{seconds},"start_playtype":0,"start_playtime":0}}"#
    ));
    let mut body = GzEncoder::new(Vec::new(), Compression::default());
    write!(
        body,
        r#"<?xml version="1.0" encoding="UTF-8"?>
<root>
    <ct>11</ct><cv>{MOBILE_CLIENT_VERSION}</cv><v>{MOBILE_CLIENT_VERSION}</v><chid>10003505</chid>
    <qq>{uin}</qq><authst>{auth}</authst><tmeAppID>qqmusic</tmeAppID><tmeLoginType>{login_type}</tmeLoginType>
    <traceid>10002_{uin}_{now}</traceid><QIMEI36>{MOBILE_QIMEI36}</QIMEI36>
    <OpenUDID>{guid}</OpenUDID><udid>{guid}</udid><uid>{MOBILE_UID}</uid><os_ver>10</os_ver><cid>228</cid>
    <item cmd="1" optime="{now}" nettype="1030" QQ="{uin}" uid="{MOBILE_UID}" os="10" version="13.2.5.8"
          songtype="1" playtype="5" from="8," openstore="0" crytype="2" paytype="1" hijackflag="1001"
          desktoplyric="0" playdevice="0" playlist_mode="0" outdev="0" url="16" playmode="1" repeat_times="-1"
          filetype="4" err="0" issoftdecode="1" component_type="-1" player_retry="0" audiotime="{duration_ms}"
          timekey="{timekey}" co_singer="{artist}" vkey="{vkey}" time="{seconds}" play_duration_mi="{played_ms}"
          errcode="" play_speed="1.0" audio_effect="0:0" string27="{extra}" songid="{song_id}" singerid="{singer_id}"
          fversion="0" buildver="1"/>
</root>"#,
        auth = escape(&credential.music_key),
        login_type = credential.login_type,
        duration_ms = Duration::from_secs(track.duration_seconds).as_millis(),
        artist = escape(
            track
                .artist_details
                .first()
                .map_or(track.artists.as_str(), |artist| &artist.name)
        ),
        vkey = escape(vkey),
        played_ms = seconds * 1000,
        song_id = track.song_id.context("听歌上报缺少歌曲 ID")?,
        singer_id = track.singer_id.unwrap_or_default(),
    )?;
    Ok(body.finish()?)
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use flate2::read::GzDecoder;

    use super::*;
    use crate::client::library::parse_track;

    #[test]
    fn test_playback_report() -> Result<()> {
        let credential = serde_json::from_value(json!({
            "music_id": 123, "music_key": "a&b", "refresh_token": "", "refresh_key": "", "login_type": 2
        }))?;
        let track = parse_track(&json!({
            "id": 42, "mid": "song", "title": "Song", "interval": 180,
            "singer": [{"id": 9, "mid": "band", "name": "A & B"}]
        }))?;
        let body = report_body(
            &credential,
            &track,
            "https://example.test/file?vkey=a%2Bb",
            880,
            1_700_000_000,
        )?;
        let mut xml = String::new();
        GzDecoder::new(body.as_slice()).read_to_string(&mut xml)?;
        assert!(xml.contains("<authst>a&amp;b</authst>"));
        assert!(xml.contains(r#"audiotime="180000""#));
        assert!(xml.contains(r#"time="880" play_duration_mi="880000""#));
        assert!(xml.contains(r#"timekey="3AC0835A277F7AD6E8D9B1DB87A87B24""#));
        assert!(xml.contains(r#"co_singer="A &amp; B" vkey="a+b""#));
        assert!(xml.contains(r#"songid="42" singerid="9""#));
        Ok(())
    }
}
