//! Bounded in-memory auxiliary track/account metadata captured from ordinary API responses.
use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
};

const MAX_TRACK_ENTRIES: usize = 512;

#[derive(Clone, Debug, Default)]
pub(crate) struct TrackReportMeta {
    pub fee: u64,
    pub right_source: u64,
    pub level: Option<String>,
    pub br: Option<u64>,
}

#[derive(Default)]
pub(crate) struct MetadataCache {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    tracks: HashMap<u64, TrackReportMeta>,
    order: VecDeque<u64>,
    vip_type: String,
}

impl MetadataCache {
    pub(crate) fn record_song_json(&self, song: &serde_json::Value) {
        let Some(id) = song
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .filter(|id| *id > 0)
        else {
            return;
        };
        let fee = song
            .get("fee")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let right_source = song
            .pointer("/privilege/rs")
            .or_else(|| song.get("rs"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        self.upsert(id, |entry| {
            entry.fee = fee;
            entry.right_source = right_source;
        });
    }

    pub(crate) fn record_playback_item(&self, item: &serde_json::Value) {
        let Some(id) = item
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .filter(|id| *id > 0)
        else {
            return;
        };
        let fee = item.get("fee").and_then(serde_json::Value::as_u64);
        let right_source = item.get("rightSource").and_then(serde_json::Value::as_u64);
        let level = item
            .get("level")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let br = item.get("br").and_then(serde_json::Value::as_u64);
        self.upsert(id, |entry| {
            if let Some(fee) = fee {
                entry.fee = fee;
            }
            if let Some(rs) = right_source {
                entry.right_source = rs;
            }
            if level.is_some() {
                entry.level = level;
            }
            if br.is_some() {
                entry.br = br;
            }
        });
    }

    pub(crate) fn record_profile_json(&self, body: &serde_json::Value) {
        let vip_type = body
            .pointer("/data/profile/vipType")
            .or_else(|| body.pointer("/profile/vipType"))
            .and_then(|value| {
                value
                    .as_u64()
                    .map(|n| n.to_string())
                    .or_else(|| value.as_str().map(str::to_owned))
            });
        if let Some(vip_type) = vip_type {
            if let Ok(mut inner) = self.inner.lock() {
                inner.vip_type = vip_type;
            }
        }
    }

    pub(crate) fn get_track(&self, id: u64) -> Option<TrackReportMeta> {
        self.inner.lock().ok()?.tracks.get(&id).cloned()
    }

    pub(crate) fn get_vip_type(&self) -> String {
        self.inner
            .lock()
            .ok()
            .map(|inner| inner.vip_type.clone())
            .unwrap_or_default()
    }

    fn upsert(&self, id: u64, update: impl FnOnce(&mut TrackReportMeta)) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let existed = inner.tracks.contains_key(&id);
        let entry = inner.tracks.entry(id).or_default();
        update(entry);
        if !existed {
            inner.order.push_back(id);
            while inner.order.len() > MAX_TRACK_ENTRIES {
                if let Some(old) = inner.order.pop_front() {
                    inner.tracks.remove(&old);
                }
            }
        }
    }
}
