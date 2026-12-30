//! Experimental Dawn/NCBL v3 playback reporting (`_plv` / `_pld`).
pub(crate) mod device;
pub(crate) mod metadata;
pub(crate) mod ncbl;
pub(crate) mod payload;
pub(crate) mod uploader;

use crate::platform::Netease;
use nons_music_adapter_sdk::{
    account::{DiagnosticLevel, ProviderDiagnostics, ProviderState},
    adapter::RequestContext,
    playback_report::{
        PlaybackDelivery, PlaybackEndReason, PlaybackEventKind, PlaybackOriginKind,
        PlaybackReportRequest,
    },
    ErrorCode, MusicResult,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, RwLock,
};
use uploader::UploadFailure;

pub(crate) const SETTING_ENABLED: &str = "playback-report-enabled";

pub(crate) struct PlaybackReporter {
    enabled: AtomicBool,
    device: device::DeviceState,
    pub(crate) metadata: Arc<metadata::MetadataCache>,
    diagnostics: RwLock<Option<Arc<dyn ProviderDiagnostics>>>,
    uploader: uploader::Uploader,
}

fn event_label(event: PlaybackEventKind) -> &'static str {
    match event {
        PlaybackEventKind::Started => "Started",
        PlaybackEventKind::Ended => "Ended",
    }
}

fn origin_label(request: &PlaybackReportRequest) -> &'static str {
    match request.origin.as_ref().map(|o| o.kind) {
        Some(PlaybackOriginKind::Playlist) => "playlist",
        Some(PlaybackOriginKind::Liked) => "liked",
        Some(PlaybackOriginKind::Album) => "album",
        Some(PlaybackOriginKind::Artist) => "artist",
        Some(PlaybackOriginKind::DailyRecommendation) => "daily",
        Some(PlaybackOriginKind::PrivateFm) => "fm",
        Some(PlaybackOriginKind::Search) => "search",
        Some(PlaybackOriginKind::History) => "history",
        Some(PlaybackOriginKind::Direct) => "direct",
        Some(PlaybackOriginKind::Other) | None => "none",
    }
}

fn delivery_label(delivery: PlaybackDelivery) -> &'static str {
    match delivery {
        PlaybackDelivery::Stream => "stream",
        PlaybackDelivery::Cache => "cache",
        PlaybackDelivery::LocalDownload => "local",
        PlaybackDelivery::AlternateProvider => "alternate",
    }
}

fn end_label(reason: Option<PlaybackEndReason>) -> &'static str {
    match reason {
        Some(PlaybackEndReason::Natural) => "playend",
        Some(PlaybackEndReason::UserStop) => "ui",
        Some(PlaybackEndReason::Error) => "exception",
        Some(PlaybackEndReason::TrackSwitch) => "switch",
        Some(PlaybackEndReason::Interrupted) | None => "interrupt",
    }
}

fn code_opt(code: Option<i64>) -> String {
    code.map(|c| c.to_string()).unwrap_or_else(|| "-".into())
}

impl PlaybackReporter {
    pub(crate) fn new(state: Option<Arc<dyn ProviderState>>, upload_url: Option<String>) -> Self {
        Self {
            enabled: AtomicBool::new(false),
            device: device::DeviceState::new(state),
            metadata: Arc::new(metadata::MetadataCache::default()),
            diagnostics: RwLock::new(None),
            uploader: uploader::Uploader::new(upload_url),
        }
    }

    pub(crate) fn set_diagnostics(&self, diagnostics: Option<Arc<dyn ProviderDiagnostics>>) {
        if let Ok(mut slot) = self.diagnostics.write() {
            *slot = diagnostics;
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

    pub(crate) fn report_disabled(&self, request: &PlaybackReportRequest) {
        self.emit(
            DiagnosticLevel::Info,
            "report.skip",
            true,
            &format!("event={} outcome=disabled", event_label(request.event)),
        );
    }

    fn emit(&self, level: DiagnosticLevel, operation: &str, ok: bool, message: &str) {
        let sink = self.diagnostics.read().ok().and_then(|slot| slot.clone());
        if let Some(sink) = sink {
            sink.record(level, operation, ok, message);
        }
    }

    pub(crate) async fn report(
        &self,
        client: &Netease,
        request: &PlaybackReportRequest,
        context: &RequestContext,
    ) -> MusicResult<()> {
        if !self.is_enabled() {
            self.report_disabled(request);
            return Ok(());
        }
        if context.session.account.is_none() {
            self.emit(
                DiagnosticLevel::Warn,
                "report.skip",
                false,
                &format!(
                    "event={} outcome=unauthenticated",
                    event_label(request.event)
                ),
            );
            return Err(ErrorCode::Unauthenticated.into());
        }
        if request.is_preview {
            self.emit(
                DiagnosticLevel::Info,
                "report.skip",
                true,
                &format!(
                    "event={} outcome=skipped reason=preview",
                    event_label(request.event)
                ),
            );
            return Ok(());
        }
        if request.delivery == PlaybackDelivery::AlternateProvider {
            self.emit(
                DiagnosticLevel::Info,
                "report.skip",
                true,
                &format!(
                    "event={} outcome=skipped reason=alternate_provider",
                    event_label(request.event)
                ),
            );
            return Ok(());
        }
        let song_id = crate::netease::numeric_id(&request.track)?;
        let raw_cookie = client
            .account_credentials()
            .map_err(|_| ErrorCode::Internal)?
            .ok_or(ErrorCode::Unauthenticated)?;

        let track_meta = self.metadata.get_track(song_id);
        let vip_type = self.metadata.get_vip_type();
        let identity = self.device.identity()?;
        let quality = request
            .actual_quality
            .as_deref()
            .filter(|q| !q.is_empty())
            .or_else(|| track_meta.as_ref().and_then(|m| m.level.as_deref()))
            .unwrap_or("-");
        let origin = origin_label(request);
        let delivery = delivery_label(request.delivery);
        let fee = track_meta.as_ref().map_or(0, |m| m.fee);
        let has_vip = !vip_type.is_empty();

        let (operation, record, context_summary) = match request.event {
            PlaybackEventKind::Started => (
                "report.plv",
                payload::build_plv_record(request, song_id, track_meta.as_ref(), &vip_type),
                format!(
                    "event=Started quality={quality} origin={origin} delivery={delivery} fee={fee} vip={has_vip}"
                ),
            ),
            PlaybackEventKind::Ended => {
                let played_sec = ((request.played_ms as f64) / 1000.0).round() as u64;
                if played_sec == 0 {
                    self.emit(
                        DiagnosticLevel::Info,
                        "report.skip",
                        true,
                        &format!(
                            "event=Ended outcome=skipped reason=short_play played_ms={}",
                            request.played_ms
                        ),
                    );
                    return Ok(());
                }
                let end = end_label(request.end_reason);
                (
                    "report.pld",
                    payload::build_pld_record(request, song_id, track_meta.as_ref(), &vip_type),
                    format!(
                        "event=Ended played_s={played_sec} end={end} quality={quality} origin={origin} delivery={delivery} fee={fee} vip={has_vip}"
                    ),
                )
            }
        };

        let records = [record];
        match self
            .uploader
            .upload_batch(&raw_cookie, &identity, &self.device, &records)
            .await
        {
            Ok(success) => {
                self.emit(
                    DiagnosticLevel::Info,
                    operation,
                    true,
                    &format!(
                        "{context_summary} outcome=accepted http_status={} platform_code={}",
                        success.http_status,
                        code_opt(success.platform_code)
                    ),
                );
                Ok(())
            }
            Err(UploadFailure::MissingSession) => {
                self.emit(
                    DiagnosticLevel::Warn,
                    operation,
                    false,
                    &format!("{context_summary} outcome=unauthenticated reason=missing_session"),
                );
                Err(ErrorCode::Unauthenticated.into())
            }
            Err(UploadFailure::Unauthenticated {
                http_status,
                platform_code,
            }) => {
                self.emit(
                    DiagnosticLevel::Warn,
                    operation,
                    false,
                    &format!(
                        "{context_summary} outcome=unauthenticated http_status={http_status} platform_code={}",
                        code_opt(platform_code)
                    ),
                );
                Err(ErrorCode::Unauthenticated.into())
            }
            Err(UploadFailure::Cooldown) => {
                self.emit(
                    DiagnosticLevel::Warn,
                    operation,
                    false,
                    &format!("{context_summary} outcome=cooldown"),
                );
                Ok(())
            }
            Err(UploadFailure::Encode) => {
                self.emit(
                    DiagnosticLevel::Warn,
                    operation,
                    false,
                    &format!("{context_summary} outcome=failed reason=encode"),
                );
                Ok(())
            }
            Err(UploadFailure::Send) => {
                self.emit(
                    DiagnosticLevel::Warn,
                    operation,
                    false,
                    &format!("{context_summary} outcome=failed reason=network"),
                );
                Ok(())
            }
            Err(UploadFailure::Decode { http_status }) => {
                self.emit(
                    DiagnosticLevel::Warn,
                    operation,
                    false,
                    &format!(
                        "{context_summary} outcome=failed reason=decode http_status={http_status}"
                    ),
                );
                Ok(())
            }
            Err(UploadFailure::Rejected {
                http_status,
                platform_code,
            }) => {
                self.emit(
                    DiagnosticLevel::Warn,
                    operation,
                    false,
                    &format!(
                        "{context_summary} outcome=failed reason=rejected http_status={http_status} platform_code={}",
                        code_opt(platform_code)
                    ),
                );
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
        sync::{atomic::AtomicUsize, Mutex},
    };

    #[derive(Default)]
    struct CaptureDiagnostics(Mutex<Vec<(DiagnosticLevel, String, bool, String)>>);
    impl ProviderDiagnostics for CaptureDiagnostics {
        fn record(&self, level: DiagnosticLevel, operation: &str, ok: bool, message: &str) {
            self.0
                .lock()
                .unwrap()
                .push((level, operation.to_owned(), ok, message.to_owned()));
        }
    }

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
    async fn uploads_plv_on_start_and_pld_on_end_with_structured_diagnostics() {
        let (url, hits, server) = mock_server(true, 2);
        let reporter = PlaybackReporter::new(None, Some(url));
        let diagnostics = Arc::new(CaptureDiagnostics::default());
        reporter.set_diagnostics(Some(diagnostics.clone()));
        let client = Netease::with_cookie(Some("MUSIC_U=test-token".into()));
        let ctx = context();

        // Disabled by default: emits disabled diagnostic and sends nothing.
        reporter
            .report(&client, &event(PlaybackEventKind::Started, 0), &ctx)
            .await
            .unwrap();
        assert_eq!(hits.load(Ordering::Acquire), 0);

        // Enable: Started uploads _plv immediately.
        reporter.set_enabled(true);
        reporter
            .report(&client, &event(PlaybackEventKind::Started, 0), &ctx)
            .await
            .unwrap();
        assert_eq!(hits.load(Ordering::Acquire), 1);

        // 0-second end is dropped and logged as skipped.
        reporter
            .report(&client, &event(PlaybackEventKind::Ended, 400), &ctx)
            .await
            .unwrap();
        assert_eq!(hits.load(Ordering::Acquire), 1);

        // >= 1s end uploads _pld immediately.
        reporter
            .report(&client, &event(PlaybackEventKind::Ended, 10_000), &ctx)
            .await
            .unwrap();
        server.join().unwrap();
        assert_eq!(hits.load(Ordering::Acquire), 2);

        let recorded = diagnostics.0.lock().unwrap();
        assert!(recorded.iter().any(|(_, op, ok, msg)| op == "report.skip"
            && *ok
            && msg.contains("outcome=disabled")));
        assert!(recorded
            .iter()
            .any(|(_, op, ok, msg)| op == "report.plv" && *ok && msg.contains("outcome=accepted")));
        assert!(recorded.iter().any(|(_, op, ok, msg)| op == "report.skip"
            && *ok
            && msg.contains("reason=short_play")));
        assert!(recorded.iter().any(|(_, op, ok, msg)| op == "report.pld"
            && *ok
            && msg.contains("played_s=10")
            && msg.contains("outcome=accepted")));
        assert!(recorded
            .iter()
            .all(|(_, _, _, msg)| !msg.contains("test-token")));
    }

    #[tokio::test]
    async fn enters_cooldown_after_three_consecutive_failures() {
        let (url, hits, server) = mock_server(false, 3);
        let reporter = PlaybackReporter::new(None, Some(url));
        let diagnostics = Arc::new(CaptureDiagnostics::default());
        reporter.set_diagnostics(Some(diagnostics.clone()));
        reporter.set_enabled(true);
        let client = Netease::with_cookie(Some("MUSIC_U=test-token".into()));
        let ctx = context();

        for _ in 0..2 {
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
        assert!(diagnostics
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|(level, op, ok, msg)| *level == DiagnosticLevel::Warn
                && op == "report.pld"
                && !ok
                && msg.contains("outcome=cooldown")));
    }
}
