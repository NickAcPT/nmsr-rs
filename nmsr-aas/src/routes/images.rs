use std::{
    collections::{HashMap, VecDeque},
    hash::{Hash, Hasher},
    sync::{Arc, Mutex as SyncMutex, PoisonError, Weak},
};

use axum::body::Bytes;
use tokio::sync::{Mutex, OwnedMutexGuard};
use xxhash_rust::xxh3::Xxh3;

use crate::{
    error::Result,
    model::{request::RenderRequest, resolver::ResolvedRenderRequest},
};

use super::{render_model::internal_render_model, NMSRState};

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 1024 * 1024;
const MAX_ENTRIES: usize = 256;

#[derive(Default)]
struct Cache {
    entries: VecDeque<Image>,
    used: usize,
}

impl Cache {
    fn get(&mut self, textures: u128, key: &RenderRequest) -> Option<Bytes> {
        let index = self
            .entries
            .iter()
            .position(|i| i.textures == textures && i.request == *key)?;
        let image = self.entries.remove(index)?;
        let png = image.png.clone();
        self.entries.push_back(image);
        Some(png)
    }

    fn insert(&mut self, textures: u128, key: RenderRequest, png: Bytes) {
        if png.len() > MAX_ENTRY_BYTES {
            return;
        }
        if let Some(index) = self
            .entries
            .iter()
            .position(|i| i.textures == textures && i.request == key)
        {
            if let Some(old) = self.entries.remove(index) {
                self.used -= old.png.len();
            }
        }
        while self.used + png.len() > MAX_BYTES || self.entries.len() >= MAX_ENTRIES {
            let Some(oldest) = self.entries.pop_front() else {
                break;
            };
            self.used -= oldest.png.len();
        }
        self.used += png.len();
        self.entries.push_back(Image {
            textures,
            request: key,
            png,
        });
    }
}

type InflightLocks = SyncMutex<HashMap<u128, Weak<Mutex<()>>>>;

struct InflightGuard<'a> {
    locks: &'a InflightLocks,
    key: u128,
    _guard: OwnedMutexGuard<()>,
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        let mut map = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        if map
            .get(&self.key)
            .is_some_and(|weak| weak.strong_count() <= 1)
        {
            map.remove(&self.key);
        }
    }
}

#[derive(Default)]
pub(super) struct Images {
    cache: SyncMutex<Cache>,
    inflight: InflightLocks,
}

struct Image {
    textures: u128,
    request: RenderRequest,
    png: Bytes,
}

impl Images {
    async fn lock_inflight(&self, key: u128) -> InflightGuard<'_> {
        let mutex = {
            let mut map = self
                .inflight
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            map.get(&key).and_then(Weak::upgrade).unwrap_or_else(|| {
                map.retain(|_, lock| lock.strong_count() > 0);
                let mutex = Arc::new(Mutex::new(()));
                map.insert(key, Arc::downgrade(&mutex));
                mutex
            })
        };
        InflightGuard {
            locks: &self.inflight,
            key,
            _guard: mutex.lock_owned().await,
        }
    }

    pub async fn render(
        &self,
        request: &RenderRequest,
        state: &NMSRState<'_>,
        resolved: &ResolvedRenderRequest,
    ) -> Result<Bytes> {
        let mut hash = Xxh3::new();
        resolved.textures.hash(&mut hash);
        let textures = hash.digest128();

        let mut key = request.clone();
        key.model = Some(resolved.model);

        let hit = self
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(textures, &key);
        if let Some(png) = hit {
            tracing::trace!("Rendered image cache hit");
            return Ok(png);
        }

        let mut inflight_hash = Xxh3::new();
        inflight_hash.write_u128(textures);
        inflight_hash.write(format!("{key:?}").as_bytes());
        let _inflight = self.lock_inflight(inflight_hash.digest128()).await;

        let hit = self
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(textures, &key);
        if let Some(png) = hit {
            tracing::trace!("Rendered image cache hit");
            return Ok(png);
        }

        tracing::trace!("Rendered image cache miss");
        let mut render_request = key.clone();
        let png = Bytes::from(internal_render_model(&mut render_request, state, resolved).await?);

        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(textures, key, png.clone());

        Ok(png)
    }
}
