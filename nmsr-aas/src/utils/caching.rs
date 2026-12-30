use std::{
    borrow::Cow,
    collections::HashMap,
    future::Future,
    marker::PhantomData,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::Duration,
};

use async_trait::async_trait;
use derive_more::with_trait::Debug;
use tokio::{
    fs,
    sync::{Mutex, OwnedMutexGuard},
};
use tokio_stream::{wrappers::ReadDirStream, StreamExt};
use tracing::{instrument, trace, trace_span, Instrument, Span};

use crate::error::{
    ExplainableExt, MojangRequestError, NMSRaaSError, RenderRequestError, Result,
};

type KeyLocks = std::sync::Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>;

struct KeyGuard<'a> {
    locks: &'a KeyLocks,
    path: PathBuf,
    _guard: OwnedMutexGuard<()>,
}

impl Drop for KeyGuard<'_> {
    fn drop(&mut self) {
        let mut map = self
            .locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map
            .get(&self.path)
            .is_some_and(|weak| weak.strong_count() <= 1)
        {
            map.remove(&self.path);
        }
    }
}

const fn is_definitive_not_found(error: &NMSRaaSError) -> bool {
    matches!(
        error,
        NMSRaaSError::MojangRequestError(
            MojangRequestError::GameProfileNotFound(_)
                | MojangRequestError::NamedGameProfileNotFound(_)
                | MojangRequestError::InvalidTextureHashError(_)
                | MojangRequestError::UnableToParseUuidIntoXuid(_)
        ) | NMSRaaSError::RenderRequestError(RenderRequestError::InvalidPlayerUuidRequest(_, _))
    )
}

pub struct CacheSystem<Key, ResultEntry, Config, Marker, Handler>
where
    Key: Debug + ToOwned + ?Sized,
    Handler: CacheHandler<Key, ResultEntry, Config, Marker> + Sync,
{
    base_path: PathBuf,
    locks: KeyLocks,
    config: Config,
    handler: Handler,
    _phantom: PhantomData<(ResultEntry, Marker, Key)>,
}

#[async_trait]
#[allow(unused_variables)]
pub trait CacheHandler<Key, Value, Config, Marker>
where
    Key: ToOwned + ?Sized,
{
    /// Given a path, returns the cache key for the entry.
    /// This is used to determine which entries are expired when cleaning the cache.
    async fn read_key_from_path<'a>(
        &'a self,
        config: &Config,
        base_path: &'a Path,
    ) -> Result<Option<Cow<'a, Key>>>;

    /// Gets the cache key for the given entry.
    ///
    /// If the entry is not cached, this should return `None`.
    async fn get_cache_key(&self, entry: &Key, config: &Config) -> Result<Option<String>>;

    fn lifetime(&self, entry: &Key, config: &Config) -> (Duration, Duration);

    /// Writes the given entry to the cache.
    async fn write_cache(
        &self,
        entry: &Key,
        value: &Value,
        config: &Config,
        file: &Path,
    ) -> Result<()>;

    /// Reads the given entry from the cache.
    async fn read_cache(
        &self,
        entry: &Key,
        config: &Config,
        file: &Path,
        marker: &Marker,
    ) -> Result<Option<Value>>;

    /// Returns the path to the marker file.
    async fn get_marker_path(&self, entry: &Key, config: &Config) -> Result<String> {
        Ok("marker".into())
    }

    /// Read the marker file for the given entry.
    ///
    /// The marker file is used to denote when the entry was cached.
    /// It can be empty, but it must exist.
    async fn read_marker(&self, entry: &Key, config: &Config, marker: &Path) -> Result<Marker>;

    /// Writes the marker file for the given entry.
    ///
    /// The marker file is used to denote when the entry was cached.
    /// It can be empty, but it must exist.
    async fn write_marker(
        &self,
        entry: &Key,
        value: &Value,
        config: &Config,
        marker: &Path,
    ) -> Result<()>;
}

impl<Key, ResultEntry, Config, Marker, Handler>
    CacheSystem<Key, ResultEntry, Config, Marker, Handler>
where
    Key: Debug + ToOwned + ?Sized,
    Handler: CacheHandler<Key, ResultEntry, Config, Marker> + Sync,
{
    pub async fn new(base_path: PathBuf, config: Config, handler: Handler) -> Result<Self> {
        fs::create_dir_all(&base_path)
            .await
            .explain(format!("Unable to create cache directory {:?}", &base_path))?;

        Ok(Self {
            base_path,
            locks: std::sync::Mutex::new(HashMap::new()),
            config,
            handler,
            _phantom: PhantomData,
        })
    }

    pub async fn get_cache_entry_path(&self, entry: &Key) -> Result<Option<PathBuf>> {
        let key = self.handler.get_cache_key(entry, &self.config).await?;

        Ok(key.map(|k| self.base_path.join(k)))
    }

    fn key_mutex(&self, path: &Path) -> Arc<Mutex<()>> {
        let mut map = self
            .locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(mutex) = map.get(path).and_then(Weak::upgrade) {
            return mutex;
        }
        map.retain(|_, lock| lock.strong_count() > 0);
        let mutex = Arc::new(Mutex::new(()));
        map.insert(path.to_path_buf(), Arc::downgrade(&mutex));
        mutex
    }

    async fn lock(&self, path: &Path) -> KeyGuard<'_> {
        let guard = self.key_mutex(path).lock_owned().await;
        KeyGuard {
            locks: &self.locks,
            path: path.to_path_buf(),
            _guard: guard,
        }
    }

    fn try_lock(&self, path: &Path) -> Option<KeyGuard<'_>> {
        let guard = self.key_mutex(path).try_lock_owned().ok()?;
        Some(KeyGuard {
            locks: &self.locks,
            path: path.to_path_buf(),
            _guard: guard,
        })
    }

    pub async fn get_or_fetch(
        &self,
        entry: &Key,
        fetch: impl Future<Output = Result<ResultEntry>>,
    ) -> Result<(ResultEntry, bool)> {
        let Some(path) = self.get_cache_entry_path(entry).await? else {
            return Ok((fetch.await?, false));
        };
        let _guard = self.lock(&path).await;
        let mut stale = None;
        if let Some((marker_path, expired)) = self.marker(entry, &path).await? {
            let marker = self
                .handler
                .read_marker(entry, &self.config, &marker_path)
                .await?;
            if let Some(value) = self
                .handler
                .read_cache(entry, &self.config, &path, &marker)
                .await?
            {
                if !expired {
                    return Ok((value, false));
                }
                stale = Some(value);
            }
        }

        match fetch.await {
            Ok(value) => {
                if let Err(error) = self.replace(entry, &value, &path).await {
                    if let Some(stale) = stale {
                        trace!("Keeping stale cache entry after write error: {error}");
                        return Ok((stale, true));
                    }
                    return Err(error);
                }
                Ok((value, false))
            }
            Err(error) => {
                if !is_definitive_not_found(&error) {
                    if let Some(value) = stale {
                        return Ok((value, true));
                    }
                }
                if path.exists() {
                    Self::invalidate_self(entry, &path).await?;
                }
                Err(error)
            }
        }
    }

    async fn marker(&self, entry: &Key, path: &Path) -> Result<Option<(PathBuf, bool)>> {
        let marker = self.marker_path(entry, path).await?;
        let modified = match fs::metadata(&marker).await {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            result => result
                .and_then(|m| m.modified())
                .explain(format!("Unable to read marker for {entry:?}"))?,
        };
        let age = modified.elapsed().unwrap_or_default();
        let (fresh, grace) = self.handler.lifetime(entry, &self.config);
        let retention = fresh.saturating_add(grace);
        if retention.is_zero() || age > retention {
            Self::invalidate_self(entry, path).await?;
            return Ok(None);
        }
        Ok(Some((marker, fresh.is_zero() || age > fresh)))
    }

    async fn marker_path(&self, entry: &Key, path: &Path) -> Result<PathBuf> {
        let marker = self.handler.get_marker_path(entry, &self.config).await?;
        Ok(if marker.is_empty() {
            path.to_owned()
        } else {
            path.join(marker)
        })
    }

    #[inline]
    pub(crate) async fn invalidate_self<'a>(entry: &'a Key, path: &'a Path) -> Result<()> {
        trace!(
            "Invalidating entry {entry:?} for path {p}",
            p = path.display()
        );

        if path.is_dir() {
            fs::remove_dir_all(path)
                .await
                .explain(format!("Unable to invalidate cache entry {entry:?}"))?;
        } else {
            fs::remove_file(path)
                .await
                .explain(format!("Unable to invalidate cache entry {entry:?}"))?;
        }

        Ok(())
    }

    #[instrument(name = "set_cache_entry", skip(self, value))]
    pub async fn set_cache_entry(
        &self,
        entry: &Key,
        value: &ResultEntry,
    ) -> Result<Option<PathBuf>> {
        let path = self.get_cache_entry_path(entry).await?;

        if let Some(path) = &path {
            let _guard = self.lock(path).await;
            if !path.exists() {
                self.replace(entry, value, path).await?;
            }
        }
        Ok(path)
    }

    fn temp_path(&self, path: &Path) -> PathBuf {
        let name = path.file_name().map_or(Cow::Borrowed(""), std::ffi::OsStr::to_string_lossy);
        self.base_path.join(format!(".{name}.tmp"))
    }

    async fn replace(&self, entry: &Key, value: &ResultEntry, path: &Path) -> Result<()> {
        let tmp = self.temp_path(path);
        if tmp.exists() {
            let _ = Self::invalidate_self(entry, &tmp).await;
        }
        if let Err(error) = self.write(entry, value, &tmp).await {
            let _ = Self::invalidate_self(entry, &tmp).await;
            return Err(error);
        }
        if path.exists() {
            if let Err(error) = Self::invalidate_self(entry, path).await {
                let _ = Self::invalidate_self(entry, &tmp).await;
                return Err(error);
            }
        }
        if let Err(error) = fs::rename(&tmp, path)
            .await
            .explain(format!("Unable to commit cache entry {entry:?}"))
        {
            let _ = Self::invalidate_self(entry, &tmp).await;
            return Err(error);
        }
        Ok(())
    }

    async fn write(&self, entry: &Key, value: &ResultEntry, path: &Path) -> Result<()> {
        self.handler
            .write_cache(entry, value, &self.config, path)
            .instrument(trace_span!("write_cache"))
            .await?;
        let marker = self.marker_path(entry, path).await?;
        self.handler
            .write_marker(entry, value, &self.config, &marker)
            .await
    }

    pub async fn perform_cache_cleanup(&self) -> Result<()> {
        let entries = fs::read_dir(&self.base_path).await.explain(format!(
            "Unable to read cache directory {}",
            &self.base_path.display()
        ))?;

        let mut stream = ReadDirStream::new(entries);

        while let Some(file) = stream.next().await {
            let file = file.explain(format!(
                "Unable to read cache entry while cleaning {}",
                &self.base_path.display()
            ))?;

            if file.file_name().to_str().is_some_and(|n| n.starts_with('.')) {
                continue;
            }

            let path = file.path();

            if let Some(key) = self.handler.read_key_from_path(&self.config, &path).await? {
                let Some(_guard) = self.try_lock(&path) else {
                    continue;
                };
                self.marker(&key, &path).instrument(Span::none()).await?;
            }
        }

        Ok(())
    }
}
