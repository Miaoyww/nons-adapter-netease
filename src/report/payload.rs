//! `_plv` / `_pld` Dawn event construction aligned with desktop client 3.1.44.
use super::metadata::TrackReportMeta;
use nons_music_adapter_sdk::playback_report::{
    PlaybackDelivery, PlaybackEndReason, PlaybackOriginKind, PlaybackPlayMode,
    PlaybackReportRequest,
};
use serde_json::{json, Value};

pub(crate) const FIELD_SEP: char = '\x01';
pub(crate) const DEFAULT_APP_VER: &str = "3.1.44.205670";
pub(crate) const DEFAULT_CHANNEL: &str = "netease";

#[derive(Clone, Debug)]
pub(crate) struct DawnRecord {
    pub time: u64,
    pub action: &'static str,
    pub data: Value,
}

impl DawnRecord {
    pub(crate) fn encode(&self) -> String {
        let json = serde_json::to_string(&self.data).unwrap_or_else(|_| "{}".into());
        format!("{}{FIELD_SEP}{}{FIELD_SEP}{json}", self.time, self.action)
    }
}

pub(crate) fn encode_records(records: &[DawnRecord]) -> Vec<u8> {
    let mut out = String::new();
    for record in records {
        out.push_str(&record.encode());
    }
    out.into_bytes()
}

pub(crate) fn build_plv_record(
    request: &PlaybackReportRequest,
    song_id: u64,
    meta: Option<&TrackReportMeta>,
    vip_type: &str,
) -> DawnRecord {
    let (bitrate, bitrate_level) = quality_fields(request.actual_quality.as_deref(), meta);
    let (source, sourcetype, source_id) = origin_fields(request, song_id);
    let is_local = request.delivery == PlaybackDelivery::LocalDownload;
    let file_type = if is_local { 1 } else { 4 };
    let resource_time = ((request.duration_ms as f64) / 1000.0).round() as u64;
    let status = match request.window_focused {
        Some(false) => "back",
        _ => "front",
    };

    DawnRecord {
        time: request.occurred_at_ms / 1000,
        action: "_plv",
        data: json!({
            "mode": mode_str(request.play_mode),
            "download": u8::from(is_local),
            "alg": "",
            "status": status,
            "id": song_id.to_string(),
            "bitrate": bitrate,
            "type": "song",
            "is_listentogether": 0,
            "source": source,
            "is_heart": 0,
            "resource_ratio": "",
            "resource_time": resource_time,
            "musiceffect_id": "",
            "app_mode": 2,
            "bitrate_level": bitrate_level,
            "_addrefer": "",
            "_multirefers": [],
            "vipType": vip_type,
            "is_audition": 0,
            "fragment_id": null,
            "playReason": [],
            "fee": meta.map_or(0, |m| m.fee),
            "file": file_type,
            "rightSource": meta.map_or(0, |m| m.right_source),
            "sourceId": source_id,
            "sourcetype": sourcetype,
            "libra_abt": "",
            "channel": DEFAULT_CHANNEL,
            "curStartChannel": "",
        }),
    }
}

pub(crate) fn build_pld_record(
    request: &PlaybackReportRequest,
    song_id: u64,
    meta: Option<&TrackReportMeta>,
    vip_type: &str,
) -> DawnRecord {
    let (bitrate, bitrate_level) = quality_fields(request.actual_quality.as_deref(), meta);
    let (source, sourcetype, source_id) = origin_fields(request, song_id);
    let is_local = request.delivery == PlaybackDelivery::LocalDownload;
    let file_type = if is_local { 1 } else { 4 };
    let resource_time = ((request.duration_ms as f64) / 1000.0).round() as u64;
    let played_sec = ((request.played_ms as f64) / 1000.0).round() as u64;
    let wall_sec = ((request.wall_ms as f64) / 1000.0).round() as u64;
    let status = match request.window_focused {
        Some(false) => "back",
        _ => "front",
    };
    let end = end_str(request.end_reason.unwrap_or(PlaybackEndReason::Interrupted));

    let mut data = json!({
        "mode": mode_str(request.play_mode),
        "download": u8::from(is_local),
        "alg": "",
        "status": status,
        "id": song_id.to_string(),
        "time": played_sec,
        "type": "song",
        "is_listentogether": 0,
        "source": source,
        "is_heart": 0,
        "realtime": wall_sec,
        "resource_ratio": "",
        "resource_time": resource_time,
        "musiceffect_id": "",
        "app_mode": 2,
        "lyriceffect": "-1",
        "displayMode": "",
        "bitrate": bitrate,
        "bitrate_level": bitrate_level,
        "_addrefer": "",
        "_multirefers": [],
        "vipType": vip_type,
        "is_audition": 0,
        "fragment_id": null,
        "playReason": [],
        "fee": meta.map_or(0, |m| m.fee),
        "file": file_type,
        "rightSource": meta.map_or(0, |m| m.right_source),
        "sourceId": source_id,
        "sourcetype": sourcetype,
        "disableSystemSleep": 0,
        "end": end,
        "libra_abt": "",
        "channel": DEFAULT_CHANNEL,
        "curStartChannel": "",
    });
    if let (Some(code), Some(obj)) = (request.error_code.as_deref(), data.as_object_mut()) {
        obj.insert("errorCode".into(), Value::String(code.to_owned()));
    }
    DawnRecord {
        time: request.occurred_at_ms / 1000,
        action: "_pld",
        data,
    }
}

fn quality_fields(actual: Option<&str>, meta: Option<&TrackReportMeta>) -> (u64, String) {
    let level = actual
        .filter(|s| !s.is_empty())
        .or_else(|| meta.and_then(|m| m.level.as_deref()))
        .unwrap_or("exhigh");
    let code = match level {
        "standard" => 128,
        "higher" => 192,
        "exhigh" => 320,
        "lossless" => 999,
        "hires" => 1999,
        "jyeffect" => 3999,
        "sky" => 4999,
        "jymaster" => 5999,
        "dolby" => 6999,
        _ => meta
            .and_then(|m| m.br)
            .map(|br| if br > 10_000 { br / 1000 } else { br })
            .unwrap_or(320),
    };
    (code, level.to_owned())
}

fn mode_str(mode: PlaybackPlayMode) -> &'static str {
    match mode {
        PlaybackPlayMode::Sequence | PlaybackPlayMode::PrivateFm => "order",
        PlaybackPlayMode::RepeatAll => "circulation",
        PlaybackPlayMode::RepeatOne => "single",
        PlaybackPlayMode::Shuffle => "random",
    }
}

fn end_str(reason: PlaybackEndReason) -> &'static str {
    match reason {
        PlaybackEndReason::Natural => "playend",
        PlaybackEndReason::UserStop => "ui",
        PlaybackEndReason::Error => "exception",
        PlaybackEndReason::TrackSwitch | PlaybackEndReason::Interrupted => "interrupt",
    }
}

fn origin_fields(
    request: &PlaybackReportRequest,
    song_id: u64,
) -> (&'static str, &'static str, String) {
    let Some(origin) = request.origin.as_ref() else {
        return ("track", "song", song_id.to_string());
    };
    let entity_id = origin
        .entity
        .as_ref()
        .filter(|entity| entity.source.as_str() == "netease")
        .map(|entity| entity.id.as_str().to_owned())
        .unwrap_or_default();
    match origin.kind {
        PlaybackOriginKind::Playlist => ("playlist", "list", entity_id),
        PlaybackOriginKind::Liked => ("likeMusic", "list", entity_id),
        PlaybackOriginKind::Album => ("album", "album", entity_id),
        PlaybackOriginKind::Artist => ("artist", "artist", entity_id),
        PlaybackOriginKind::DailyRecommendation => {
            ("dailySongRecommend", "song", song_id.to_string())
        }
        PlaybackOriginKind::PrivateFm => ("userfm", "song", song_id.to_string()),
        PlaybackOriginKind::Search => ("search", "song", song_id.to_string()),
        PlaybackOriginKind::History => ("history", "song", song_id.to_string()),
        PlaybackOriginKind::Direct | PlaybackOriginKind::Other => {
            ("track", "song", song_id.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nons_music_adapter_sdk::{
        identity::{EntityKind, EntityRef, OpaqueId, SourceId},
        playback_report::{PlaybackEventKind, PlaybackOrigin},
    };

    fn sample(event: PlaybackEventKind) -> PlaybackReportRequest {
        let source = SourceId::try_from("netease".to_owned()).unwrap();
        PlaybackReportRequest {
            event,
            play_session_id: "ps-1".into(),
            track: EntityRef {
                source: source.clone(),
                kind: EntityKind::Track,
                id: OpaqueId::try_from("12345".to_owned()).unwrap(),
            },
            duration_ms: 210_400,
            played_ms: if event == PlaybackEventKind::Ended {
                125_600
            } else {
                0
            },
            wall_ms: if event == PlaybackEventKind::Ended {
                126_200
            } else {
                0
            },
            end_reason: (event == PlaybackEventKind::Ended).then_some(PlaybackEndReason::Natural),
            actual_quality: Some("jyeffect".into()),
            play_mode: PlaybackPlayMode::RepeatAll,
            delivery: PlaybackDelivery::LocalDownload,
            window_focused: Some(false),
            is_preview: false,
            origin: Some(PlaybackOrigin {
                kind: PlaybackOriginKind::Playlist,
                entity: Some(EntityRef {
                    source,
                    kind: EntityKind::Playlist,
                    id: OpaqueId::try_from("777".to_owned()).unwrap(),
                }),
            }),
            occurred_at_ms: 1_760_000_000_999,
            error_code: None,
        }
    }

    #[test]
    fn plv_omits_end_fields_and_pld_preserves_official_semantics() {
        let meta = TrackReportMeta {
            fee: 1,
            right_source: 2,
            level: Some("jyeffect".into()),
            br: Some(1_411_000),
        };
        let plv = build_plv_record(
            &sample(PlaybackEventKind::Started),
            12345,
            Some(&meta),
            "11",
        );
        assert_eq!(plv.action, "_plv");
        assert_eq!(plv.data["bitrate"], 3999);
        assert_eq!(plv.data["bitrate_level"], "jyeffect");
        assert_eq!(plv.data["download"], 1);
        assert_eq!(plv.data["file"], 1);
        assert_eq!(plv.data["status"], "back");
        assert_eq!(plv.data["source"], "playlist");
        assert_eq!(plv.data["sourcetype"], "list");
        assert_eq!(plv.data["sourceId"], "777");
        assert_eq!(plv.data["is_audition"], 0);
        assert!(plv.data["fragment_id"].is_null());
        assert_eq!(plv.data["playReason"], json!([]));
        assert!(plv.data.get("time").is_none());
        assert!(plv.data.get("realtime").is_none());
        assert!(plv.data.get("end").is_none());
        assert!(plv.data.get("lyriceffect").is_none());
        assert!(plv.data.get("displayMode").is_none());
        assert!(plv.data.get("disableSystemSleep").is_none());

        let pld = build_pld_record(&sample(PlaybackEventKind::Ended), 12345, Some(&meta), "11");
        assert_eq!(pld.action, "_pld");
        assert_eq!(pld.data["time"], 126);
        assert_eq!(pld.data["realtime"], 126);
        assert_eq!(pld.data["end"], "playend");
        assert_eq!(pld.data["displayMode"], "");
        assert_eq!(pld.data["is_audition"], 0);
        assert!(pld.data["fragment_id"].is_null());
        assert_eq!(pld.data["playReason"], json!([]));
        assert_eq!(pld.data["download"], 1);
        assert_eq!(pld.data["file"], 1);
        assert_eq!(pld.data["fee"], 1);
        assert_eq!(pld.data["rightSource"], 2);
        assert_eq!(pld.data["vipType"], "11");

        assert_eq!(mode_str(PlaybackPlayMode::RepeatOne), "single");
        assert_eq!(mode_str(PlaybackPlayMode::PrivateFm), "order");
        let mut fm = sample(PlaybackEventKind::Started);
        fm.origin = Some(PlaybackOrigin {
            kind: PlaybackOriginKind::PrivateFm,
            entity: None,
        });
        assert_eq!(origin_fields(&fm, 12345).0, "userfm");
        fm.origin = Some(PlaybackOrigin {
            kind: PlaybackOriginKind::DailyRecommendation,
            entity: None,
        });
        assert_eq!(origin_fields(&fm, 12345).0, "dailySongRecommend");

        let encoded = String::from_utf8(encode_records(&[plv, pld])).unwrap();
        assert_eq!(encoded.matches(FIELD_SEP).count(), 4);
    }
}
