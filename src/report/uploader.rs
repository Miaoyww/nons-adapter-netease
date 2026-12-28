//! Bounded session-scoped staging queue and NCBL v3 multipart uploader with cooldown.
use super::{
    device::{DeviceIdentity, DeviceState},
    ncbl,
    payload::{self, DawnRecord},
};
use nons_music_adapter_sdk::{ErrorCode, MusicError, MusicResult};
use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};

pub(crate) const DEFAULT_UPLOAD_URL: &str =
    "https://clientlog3.music.163.com/api/clientlog/encrypt/upload?multiupload=true";
const MAX_STAGED_SESSIONS: usize = 32;
const FAILURE_THRESHOLD: u32 = 3;
const COOLDOWN_DURATION: Duration = Duration::from_secs(10 * 60);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(10);

type SessionKey = (String, u64);

pub(crate) struct Uploader {
    url: String,
    http: reqwest::Client,
    staged: Mutex<BTreeMap<String, (SessionKey, DawnRecord)>>,
    health: Mutex<Health>,
}

#[derive(Default)]
struct Health {
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
}

impl Uploader {
    pub(crate) fn new(upload_url: Option<String>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(UPLOAD_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            url: upload_url.unwrap_or_else(|| DEFAULT_UPLOAD_URL.to_owned()),
            http,
            staged: Mutex::new(BTreeMap::new()),
            health: Mutex::new(Health::default()),
        }
    }

    pub(crate) fn clear(&self) {
        if let Ok(mut staged) = self.staged.lock() {
            staged.clear();
        }
    }

    #[cfg(test)]
    pub(crate) fn pending_count(&self) -> usize {
        self.staged.lock().map(|m| m.len()).unwrap_or(0)
    }

    pub(crate) fn stage_start(
        &self,
        session: SessionKey,
        play_session_id: String,
        record: DawnRecord,
    ) {
        let Ok(mut staged) = self.staged.lock() else {
            return;
        };
        staged.retain(|_, (existing, _)| *existing == session);
        if staged.len() >= MAX_STAGED_SESSIONS {
            if let Some(first) = staged.keys().next().cloned() {
                staged.remove(&first);
            }
        }
        staged.insert(play_session_id, (session, record));
    }

    pub(crate) fn take_start(
        &self,
        session: &SessionKey,
        play_session_id: &str,
    ) -> Option<DawnRecord> {
        let mut staged = self.staged.lock().ok()?;
        let (existing, record) = staged.remove(play_session_id)?;
        (existing == *session).then_some(record)
    }

    pub(crate) fn drop_session(&self, play_session_id: &str) {
        if let Ok(mut staged) = self.staged.lock() {
            staged.remove(play_session_id);
        }
    }

    pub(crate) async fn upload_batch(
        &self,
        _session: &SessionKey,
        raw_cookie: &str,
        device: &DeviceIdentity,
        device_state: &DeviceState,
        records: &[DawnRecord],
    ) -> MusicResult<()> {
        if self.in_cooldown() {
            return Err(ErrorCode::RateLimited.into());
        }
        let cookies = ncbl::parse_cookie_map(raw_cookie);
        if cookies.get("MUSIC_U").is_none_or(|v| v.is_empty()) {
            return Err(ErrorCode::Unauthenticated.into());
        }
        let meta_json = ncbl::build_meta_json(&cookies, device);
        let cookie_header = ncbl::build_cookie_header(&cookies, device);
        let body = payload::encode_records(records);
        let seq = device_state.reserve_seq(1);
        let (payload_bytes, frame_count) = ncbl::encrypt_ncbl_v3(meta_json.as_bytes(), &body, seq)
            .map_err(|error| {
                crate::diagnostics::warn("report.ncbl.encode", &error);
                MusicError::from(ErrorCode::Internal)
            })?;
        if frame_count > 1 {
            let _ = device_state.reserve_seq(frame_count - 1);
        }
        let file_name = format!(
            "op_{}_0_{}",
            10_000 + (rand::random::<u32>() % 89_999),
            rand::random::<u32>().max(1)
        );
        let part = reqwest::multipart::Part::bytes(payload_bytes)
            .file_name(file_name.clone())
            .mime_str("multipart/form-data")
            .map_err(|_| ErrorCode::Internal)?;
        let form = reqwest::multipart::Form::new().part("file", part);
        let appver = cookies
            .get("appver")
            .map(String::as_str)
            .filter(|v| !v.is_empty())
            .unwrap_or(payload::DEFAULT_APP_VER);
        let response = self
            .http
            .post(&self.url)
            .header("Referer", "https://music.163.com/di")
            .header(
                "User-Agent",
                format!("Mozilla/5.0 (Windows NT 10.0; WOW64) AppleWebKit/537.36 (KHTML, like Gecko) Safari/537.36 Chrome/91.0.4472.164 NeteaseMusicDesktop/{appver}"),
            )
            .header("Cookie", cookie_header)
            .multipart(form)
            .send()
            .await
            .map_err(|error| {
                self.record_failure();
                crate::diagnostics::warn("report.upload.send", &error);
                MusicError::from(ErrorCode::Network)
            })?;

        let status = response.status();
        let json: serde_json::Value = response.json().await.map_err(|error| {
            self.record_failure();
            crate::diagnostics::warn("report.upload.decode", &error);
            MusicError::from(ErrorCode::InvalidData)
        })?;
        let code = json.get("code").and_then(serde_json::Value::as_i64);
        if matches!(code, Some(301 | 302)) {
            return Err(ErrorCode::Unauthenticated.into());
        }
        let accepted = status.is_success()
            && code == Some(200)
            && json
                .pointer("/data/successfiles")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|files| files.iter().any(|item| item.as_str() == Some(&file_name)));
        if !accepted {
            self.record_failure();
            log::warn!(
                target: "nons_adapter_netease::report",
                "operation=report.upload accepted=false http_status={} platform_code={:?}",
                status.as_u16(),
                code
            );
            return Err(ErrorCode::Network.into());
        }
        self.record_success();
        log::info!(
            target: "nons_adapter_netease::report",
            "operation=report.upload accepted=true records={}",
            records.len()
        );
        Ok(())
    }

    fn in_cooldown(&self) -> bool {
        let Ok(mut health) = self.health.lock() else {
            return false;
        };
        if let Some(until) = health.cooldown_until {
            if Instant::now() < until {
                return true;
            }
            health.cooldown_until = None;
            health.consecutive_failures = 0;
        }
        false
    }

    fn record_failure(&self) {
        if let Ok(mut health) = self.health.lock() {
            health.consecutive_failures = health.consecutive_failures.saturating_add(1);
            if health.consecutive_failures >= FAILURE_THRESHOLD {
                health.cooldown_until = Some(Instant::now() + COOLDOWN_DURATION);
                log::warn!(
                    target: "nons_adapter_netease::report",
                    "operation=report.cooldown entered=true failures={}",
                    health.consecutive_failures
                );
            }
        }
    }

    fn record_success(&self) {
        if let Ok(mut health) = self.health.lock() {
            health.consecutive_failures = 0;
            health.cooldown_until = None;
        }
    }
}
