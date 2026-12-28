//! Stable device identity and monotonic frame sequence persistence via `ProviderState`.
use nons_music_adapter_sdk::{account::ProviderState, MusicResult};
use rand::RngCore;
use std::sync::{Arc, Mutex};

const KEY_DEVICE_ID: &str = "dawn-device-id";
const KEY_WNMCID: &str = "dawn-wnmcid";
const KEY_SEQ: &str = "dawn-seq";

#[derive(Clone, Debug)]
pub(crate) struct DeviceIdentity {
    pub device_id: String,
    pub wnmcid: String,
}

pub(crate) struct DeviceState {
    store: Option<Arc<dyn ProviderState>>,
    inner: Mutex<Inner>,
}

struct Inner {
    identity: Option<DeviceIdentity>,
    next_seq: u32,
}

impl DeviceState {
    pub(crate) fn new(store: Option<Arc<dyn ProviderState>>) -> Self {
        Self {
            store,
            inner: Mutex::new(Inner {
                identity: None,
                next_seq: 1,
            }),
        }
    }

    pub(crate) fn identity(&self) -> MusicResult<DeviceIdentity> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| nons_music_adapter_sdk::ErrorCode::Internal)?;
        if let Some(identity) = &inner.identity {
            return Ok(identity.clone());
        }
        let stored_id = self.read_key(KEY_DEVICE_ID);
        let stored_wnmcid = self.read_key(KEY_WNMCID);
        let stored_seq = self
            .read_key(KEY_SEQ)
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|seq| *seq > 0);

        let device_id = stored_id.unwrap_or_else(generate_device_id);
        let wnmcid = stored_wnmcid.unwrap_or_else(generate_wnmcid);
        if let Some(seq) = stored_seq {
            inner.next_seq = seq;
        }
        self.write_key(KEY_DEVICE_ID, &device_id);
        self.write_key(KEY_WNMCID, &wnmcid);
        if stored_seq.is_none() {
            self.write_key(KEY_SEQ, &inner.next_seq.to_string());
        }
        let identity = DeviceIdentity { device_id, wnmcid };
        inner.identity = Some(identity.clone());
        Ok(identity)
    }

    pub(crate) fn reserve_seq(&self, frame_count: u32) -> u32 {
        let count = frame_count.max(1);
        let Ok(mut inner) = self.inner.lock() else {
            return 1;
        };
        let base = inner.next_seq.max(1);
        let next = base.saturating_add(count).max(1);
        inner.next_seq = next;
        self.write_key(KEY_SEQ, &next.to_string());
        base
    }

    fn read_key(&self, key: &str) -> Option<String> {
        let store = self.store.as_ref()?;
        match store.get(key) {
            Ok(value) => value.filter(|text| !text.trim().is_empty()),
            Err(error) => {
                crate::diagnostics::warn("report.device.read", &error);
                None
            }
        }
    }

    fn write_key(&self, key: &str, value: &str) {
        if let Some(store) = self.store.as_ref() {
            if let Err(error) = store.set(key, value) {
                crate::diagnostics::warn("report.device.write", &error);
            }
        }
    }
}

fn generate_device_id() -> String {
    let mut bytes = [0u8; 26];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode_upper(bytes)
}

fn generate_wnmcid() -> String {
    let mut prefix = [0u8; 3];
    rand::thread_rng().fill_bytes(&mut prefix);
    format!("{}.{}.01.0", hex::encode(prefix), crate::now_ms())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct MemoryState(Mutex<BTreeMap<String, String>>);
    impl ProviderState for MemoryState {
        fn get(&self, key: &str) -> MusicResult<Option<String>> {
            Ok(self.0.lock().unwrap().get(key).cloned())
        }
        fn set(&self, key: &str, value: &str) -> MusicResult<()> {
            self.0.lock().unwrap().insert(key.into(), value.into());
            Ok(())
        }
    }

    #[test]
    fn persists_stable_device_identity_and_monotonic_sequence() {
        let store = Arc::new(MemoryState::default());
        let first = DeviceState::new(Some(store.clone()));
        let id1 = first.identity().unwrap();
        let seq1 = first.reserve_seq(2);
        let seq2 = first.reserve_seq(3);
        assert_eq!(seq1, 1);
        assert_eq!(seq2, 3);

        let second = DeviceState::new(Some(store));
        let id2 = second.identity().unwrap();
        assert_eq!(id1.device_id, id2.device_id);
        assert_eq!(id1.wnmcid, id2.wnmcid);
        assert_eq!(second.reserve_seq(1), 6);
    }
}
