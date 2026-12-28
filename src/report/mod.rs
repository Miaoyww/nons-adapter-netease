//! Experimental Dawn/NCBL v3 playback reporting (`_plv` / `_pld`).
pub(crate) mod device;
pub(crate) mod metadata;
pub(crate) mod ncbl;
pub(crate) mod payload;
pub(crate) mod uploader;

use crate::platform::Netease;
use nons_music_adapter_sdk::{
    account::ProviderState,
    adapter::RequestContext,
    playback_report::{PlaybackDelivery, PlaybackEventKind, PlaybackReportRequest},
    ErrorCode, MusicResult,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

pub(crate) const SETTING_ENABLED: &str = "playback-report-enabled";

pub(crate) struct PlaybackReporter {
    enabled: AtomicBool,
    device: device::DeviceState,
    pub(crate) metadata: Arc<metadata::MetadataCache>,
    uploader: uploader::Uploader,
}

impl PlaybackReporter {
    pub(crate) fn new(state: Option<Arc<dyn ProviderState>>, upload_url: Option<String>) -> Self {
        Self {
            enabled: AtomicBool::new(false),
            device: device::DeviceState::new(state),
            metadata: Arc::new(metadata::MetadataCache::default()),
            uploader: uploader::Uploader::new(upload_url),
        }
    }

    pub(crate) fn set_enabled(&self, enabled: bool) {
        let previous = self.enabled.swap(enabled, Ordering::AcqRel);
        if previous && !enabled {
            self.uploader.clear();
        }
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub(crate) fn revoke(&self) {
        self.uploader.clear();
    }

    #[cfg(test)]
    pub(crate) fn pending_count(&self) -> usize {
        self.uploader.pending_count()
    }

    pub(crate) async fn report(
        &self,
        client: &Netease,
        request: &PlaybackReportRequest,
        context: &RequestContext,
    ) -> MusicResult<()> {
        if !self.is_enabled() {
            return Ok(());
        }
        if context.session.account.is_none() {
            return Err(ErrorCode::Unauthenticated.into());
        }
        if request.is_preview || request.delivery == PlaybackDelivery::AlternateProvider {
            return Ok(());
        }
        let song_id = crate::netease::numeric_id(&request.track)?;
        let raw_cookie = client
            .account_credentials()
            .map_err(|_| ErrorCode::Internal)?
            .ok_or(ErrorCode::Unauthenticated)?;
        let session_key = (
            context
                .session
                .account
                .as_ref()
                .map(|id| id.as_str().to_owned())
                .unwrap_or_default(),
            context.session.generation,
        );

        let track_meta = self.metadata.get_track(song_id);
        let vip_type = self.metadata.get_vip_type();
        let identity = self.device.identity()?;

        match request.event {
            PlaybackEventKind::Started => {
                let record =
                    payload::build_plv_record(request, song_id, track_meta.as_ref(), &vip_type);
                self.uploader
                    .stage_start(session_key, request.play_session_id.clone(), record);
                Ok(())
            }
            PlaybackEventKind::Ended => {
                let played_sec = ((request.played_ms as f64) / 1000.0).round() as u64;
                if played_sec == 0 {
                    self.uploader.drop_session(&request.play_session_id);
                    return Ok(());
                }
                let plv = self
                    .uploader
                    .take_start(&session_key, &request.play_session_id)
                    .unwrap_or_else(|| {
                        payload::build_plv_record(request, song_id, track_meta.as_ref(), &vip_type)
                    });
                let pld =
                    payload::build_pld_record(request, song_id, track_meta.as_ref(), &vip_type);
                let records = vec![plv, pld];
                let result = self
                    .uploader
                    .upload_batch(&session_key, &raw_cookie, &identity, &self.device, &records)
                    .await;
                if matches!(result, Err(ref error) if error.code == ErrorCode::Unauthenticated) {
                    return result;
                }
                // Reporting is best-effort; never propagate transient upload failures as playback errors.
                if let Err(error) = result {
                    log::warn!(
                        target: "nons_adapter_netease::report",
                        "operation=report.upload code={:?}",
                        error.code
                    );
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nons_music_adapter_sdk::{
        account::SessionContext,
        adapter::Cancellation,
        identity::{EntityKind, EntityRef, OpaqueId, SourceId},
        playback_report::PlaybackPlayMode,
    };
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::atomic::AtomicUsize,
    };

    fn source() -> SourceId {
        SourceId::try_from("netease".to_owned()).unwrap()
    }

    fn context() -> RequestContext {
        RequestContext {
            session: SessionContext {
                source: source(),
                account: Some(OpaqueId::try_from("42".to_owned()).unwrap()),
                generation: 1,
            },
            adapter_generation: 1,
            deadline: None,
            cancellation: Cancellation::default(),
        }
    }

    fn event(event: PlaybackEventKind, played_ms: u64) -> PlaybackReportRequest {
        PlaybackReportRequest {
            event,
            play_session_id: "sess-1".into(),
            track: EntityRef {
                source: source(),
                kind: EntityKind::Track,
                id: OpaqueId::try_from("12345".to_owned()).unwrap(),
            },
            duration_ms: 180_000,
            played_ms,
            wall_ms: played_ms,
            end_reason: (event == PlaybackEventKind::Ended)
                .then_some(nons_music_adapter_sdk::playback_report::PlaybackEndReason::Natural),
            actual_quality: Some("exhigh".into()),
            play_mode: PlaybackPlayMode::Sequence,
            delivery: PlaybackDelivery::LocalDownload,
            window_focused: Some(true),
            is_preview: false,
            origin: None,
            occurred_at_ms: 1_760_000_000_000,
            error_code: None,
        }
    }

    fn mock_server(
        accept: bool,
        max_requests: usize,
    ) -> (String, Arc<AtomicUsize>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(false).unwrap();
        let url = format!(
            "http://{}/api/clientlog/encrypt/upload?multiupload=true",
            listener.local_addr().unwrap()
        );
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        let handle = std::thread::spawn(move || {
            for _ in 0..max_requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                hits_clone.fetch_add(1, Ordering::AcqRel);
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut content_len = 0usize;
                let mut header_end = None;
                loop {
                    let read = stream.read(&mut tmp).unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..read]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let headers = String::from_utf8_lossy(&buf[..pos]);
                            for line in headers.lines() {
                                if let Some(val) = line.strip_prefix("content-length: ") {
                                    content_len = val.trim().parse().unwrap_or(0);
                                } else if let Some(val) = line.strip_prefix("Content-Length: ") {
                                    content_len = val.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if buf.len() >= end + content_len {
                            break;
                        }
                    }
                }
                let body_bytes = header_end.map(|end| &buf[end..]).unwrap_or(&[]);
                let body_text = String::from_utf8_lossy(body_bytes);
                let file_name = body_text
                    .split("filename=\"")
                    .nth(1)
                    .and_then(|s| s.split('"').next())
                    .unwrap_or("missing");
                let response = if accept {
                    serde_json::json!({"code": 200, "data": {"successfiles": [file_name]}})
                } else {
                    serde_json::json!({"code": 500, "data": {"successfiles": []}})
                }
                .to_string();
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.len()
                );
                let _ = stream.write_all(http.as_bytes());
            }
        });
        (url, hits, handle)
    }

    #[tokio::test]
    async fn disabled_zero_second_revoke_and_bundled_upload_behave_as_specified() {
        let (url, hits, server) = mock_server(true, 1);
        let reporter = PlaybackReporter::new(None, Some(url));
        let client = Netease::with_cookie(Some("MUSIC_U=test-token".into()));
        let ctx = context();

        // Disabled by default: nothing staged or sent.
        reporter
            .report(&client, &event(PlaybackEventKind::Started, 0), &ctx)
            .await
            .unwrap();
        assert_eq!(reporter.pending_count(), 0);
        assert_eq!(hits.load(Ordering::Acquire), 0);

        // Enable, stage, then revoke clears pending queue.
        reporter.set_enabled(true);
        reporter
            .report(&client, &event(PlaybackEventKind::Started, 0), &ctx)
            .await
            .unwrap();
        assert_eq!(reporter.pending_count(), 1);
        reporter.revoke();
        assert_eq!(reporter.pending_count(), 0);

        // 0-second end drops staged _plv and sends nothing.
        reporter
            .report(&client, &event(PlaybackEventKind::Started, 0), &ctx)
            .await
            .unwrap();
        reporter
            .report(&client, &event(PlaybackEventKind::Ended, 400), &ctx)
            .await
            .unwrap();
        assert_eq!(reporter.pending_count(), 0);
        assert_eq!(hits.load(Ordering::Acquire), 0);

        // >= 1s end bundles _plv + _pld into a single multipart upload.
        reporter
            .report(&client, &event(PlaybackEventKind::Started, 0), &ctx)
            .await
            .unwrap();
        reporter
            .report(&client, &event(PlaybackEventKind::Ended, 10_000), &ctx)
            .await
            .unwrap();
        server.join().unwrap();
        assert_eq!(hits.load(Ordering::Acquire), 1);
        assert_eq!(reporter.pending_count(), 0);
    }

    #[tokio::test]
    async fn enters_cooldown_after_three_consecutive_failures() {
        let (url, hits, server) = mock_server(false, 3);
        let reporter = PlaybackReporter::new(None, Some(url));
        reporter.set_enabled(true);
        let client = Netease::with_cookie(Some("MUSIC_U=test-token".into()));
        let ctx = context();

        for _ in 0..4 {
            reporter
                .report(&client, &event(PlaybackEventKind::Started, 0), &ctx)
                .await
                .unwrap();
            reporter
                .report(&client, &event(PlaybackEventKind::Ended, 5_000), &ctx)
                .await
                .unwrap();
        }
        server.join().unwrap();
        assert_eq!(hits.load(Ordering::Acquire), 3);
    }
}
