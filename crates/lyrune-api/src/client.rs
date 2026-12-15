mod cdn;
mod charts;
mod library;
mod lyrics;
mod playback;
mod report;
mod response;
mod search;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use reqwest::Client;
use reqwest::header::{COOKIE, REFERER, USER_AGENT};
use serde_json::{Value, json};
use tokio::sync::{Mutex, RwLock};

use self::response::integer_field;
use crate::account::CredentialError;
use crate::signing::{hash33, sign};
use crate::{CredentialSession, QqCredential};
pub use cdn::CdnCache;

const API_URL: &str = "https://u.y.qq.com/cgi-bin/musics.fcg";
const MOBILE_CLIENT_VERSION: u64 = 13_020_508;
const MOBILE_QIMEI36: &str = "6c9d3cd110abca9b16311cee10001e717614";
const MOBILE_UID: &str = "3931641530";

#[derive(Clone, Copy)]
enum Platform {
    Desktop,
    Android,
}

#[derive(Clone)]
pub struct ProtocolClient {
    client: Client,
    cdn: Arc<RwLock<CdnCache>>,
    cdn_refresh: Arc<Mutex<()>>,
}

impl ProtocolClient {
    pub fn new() -> Result<Self> {
        Self::new_with_cdn_cache(CdnCache::default())
    }

    pub fn new_with_cdn_cache(cdn_cache: CdnCache) -> Result<Self> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(120))
            .user_agent(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
                 AppleWebKit/537.36 Chrome/131.0 Safari/537.36",
            )
            .build()
            .context("无法创建 QQ 音乐 HTTP 客户端")?;
        Ok(Self {
            client,
            cdn: Arc::new(RwLock::new(cdn_cache.normalized())),
            cdn_refresh: Arc::default(),
        })
    }

    async fn call(
        &self,
        module: &str,
        method: &str,
        param: Value,
        credential: &CredentialSession,
        platform: Platform,
    ) -> Result<Value> {
        let current = credential.ensure_fresh().await?;
        self.call_with_session(module, method, param, credential, &current, platform)
            .await
    }

    async fn call_with_session(
        &self,
        module: &str,
        method: &str,
        param: Value,
        credential: &CredentialSession,
        current: &QqCredential,
        platform: Platform,
    ) -> Result<Value> {
        let result = self
            .call_with_credential(module, method, param, current, platform)
            .await;
        if let Err(error) = &result {
            credential.revoke_if_rejected(error);
        }
        result
    }

    async fn call_with_credential(
        &self,
        module: &str,
        method: &str,
        param: Value,
        credential: &QqCredential,
        platform: Platform,
    ) -> Result<Value> {
        let comm = match platform {
            Platform::Desktop => json!({
                "ct": 19,
                "cv": 2201,
                "chid": "0",
                "uin": credential.music_id.to_string(),
                "g_tk": hash33(&credential.music_key),
                "guid": credential.client_guid,
                "tmeLoginType": credential.login_type,
            }),
            Platform::Android => json!({
                "ct": "11",
                "cv": MOBILE_CLIENT_VERSION,
                "v": MOBILE_CLIENT_VERSION,
                "QIMEI36": MOBILE_QIMEI36,
                "tmeAppID": "qqmusic",
                "format": "json",
                "inCharset": "utf-8",
                "outCharset": "utf-8",
                "uid": MOBILE_UID,
                "qq": credential.music_id.to_string(),
                "authst": credential.music_key,
                "tmeLoginType": credential.login_type.to_string(),
            }),
        };
        self.send_call(
            module,
            method,
            param,
            platform,
            comm,
            Some(credential.cookie()),
        )
        .await
    }

    async fn call_anonymous(
        &self,
        module: &str,
        method: &str,
        param: Value,
        client_guid: &str,
    ) -> Result<Value> {
        let comm = json!({
            "ct": 19,
            "cv": 2201,
            "chid": "0",
            "uin": "0",
            "g_tk": hash33(""),
            "guid": client_guid,
        });
        self.send_call(module, method, param, Platform::Desktop, comm, None)
            .await
    }

    async fn send_call(
        &self,
        module: &str,
        method: &str,
        param: Value,
        platform: Platform,
        comm: Value,
        cookie: Option<String>,
    ) -> Result<Value> {
        let request = self.client.post(API_URL);
        let (key, request) = match platform {
            Platform::Desktop => (
                "result",
                request.header(REFERER, "https://y.qq.com/portal/player.html"),
            ),
            Platform::Android => (
                "req_0",
                request.header(REFERER, "https://y.qq.com/").header(
                    USER_AGENT,
                    format!("QQMusic {MOBILE_CLIENT_VERSION}(android 10)"),
                ),
            ),
        };
        let body = json!({
            "comm": comm,
            (key): {"module": module, "method": method, "param": param},
        });
        let mut request = request.query(&[("sign", sign(&body))]).json(&body);
        if let Some(cookie) = cookie {
            request = request.header(COOKIE, cookie);
        }
        let response = request
            .send()
            .await
            .context("QQ 音乐网关请求失败")?
            .error_for_status()
            .context("QQ 音乐网关拒绝了请求")?
            .json::<Value>()
            .await
            .context("QQ 音乐网关返回了无效 JSON")?;
        response_data(response, key)
    }
}

// 先识别凭据拒绝，再解释成功数据；错误响应不保证包含业务数据。
fn response_data(mut response: Value, key: &str) -> Result<Value> {
    let global_code = integer_field(&response, &["code"]).unwrap_or_default();
    if global_code != 0 {
        if is_credential_rejection_code(global_code) {
            return Err(CredentialError::Rejected { code: global_code }.into());
        }
        bail!("QQ 音乐网关返回错误码 {global_code}");
    }

    let result = response
        .get_mut(key)
        .with_context(|| format!("QQ 音乐网关响应缺少 {key}"))?;
    let result_code = integer_field(result, &["code"]).unwrap_or_default();
    if result_code != 0 {
        if is_credential_rejection_code(result_code) {
            return Err(CredentialError::Rejected { code: result_code }.into());
        }
        bail!("QQ 音乐业务接口返回错误码 {result_code}");
    }

    result
        .get_mut("data")
        .map(Value::take)
        .context("QQ 音乐网关响应缺少 data")
}

fn is_credential_rejection_code(code: u64) -> bool {
    matches!(code, 1000 | 104_400 | 104_401)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_response_error_precedence() {
        assert!(
            response_data(
                json!({
                    "code": 0,
                    "result": {"code": 2000, "data": {"data": {"period": "2026_42"}}}
                }),
                "result"
            )
            .is_err()
        );
        for (key, response) in [
            ("result", json!({"code": "1000"})),
            ("result", json!({"result": {"code": 104401}})),
            ("req_0", json!({"req_0": {"code": 104401}})),
        ] {
            let error = response_data(response, key).unwrap_err();
            assert!(crate::account::is_credential_rejected(&error));
        }
        assert_eq!(
            response_data(json!({"result": {"data": null}}), "result").unwrap(),
            Value::Null
        );
        assert_eq!(
            response_data(json!({"result": {}}), "result")
                .unwrap_err()
                .to_string(),
            "QQ 音乐网关响应缺少 data"
        );
    }

    #[test]
    fn classifies_only_confirmed_credential_rejection_codes() {
        for code in [1000, 104_400, 104_401] {
            assert!(is_credential_rejection_code(code));
        }
        for code in [0, 20279, 24001, 50006] {
            assert!(!is_credential_rejection_code(code));
        }
    }
}
