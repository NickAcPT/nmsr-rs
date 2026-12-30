use std::{path::PathBuf, sync::Arc, time::Duration};

use super::entry::RenderRequestEntry;
use crate::{
    error::{ModelCacheError, ModelCacheResult, Result},
    model::request::cache::{
        entries::ResolvedModelTexturesCacheHandler, names::MojangNamesCacheHandler,
        textures::MojangTextureCacheHandler,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::serde_as;
use uuid::Uuid;

pub(crate) mod entries;
pub(crate) mod names;
pub(crate) mod textures;

use crate::{
    caching::CacheSystem,
    config::ModelCacheConfiguration,
    model::resolver::{MojangTexture, ResolvedRenderEntryTextures},
};

#[serde_as]
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, Deserialize, Serialize, strum::IntoStaticStr)]
pub enum CacheBias {
    KeepCachedFor(#[serde(with = "humantime_serde")] Duration),
    CacheIndefinitely,
}

impl TryFrom<String> for CacheBias {
    type Error = ModelCacheError;

    fn try_from(value: String) -> ModelCacheResult<Self> {
        if value == Into::<&'static str>::into(Self::CacheIndefinitely) {
            return Ok(Self::CacheIndefinitely);
        }

        let duration: Duration = humantime_serde::deserialize(Value::String(value.clone()))
            .map_err(|_| ModelCacheError::InvalidCacheBiasConfiguration(value.clone()))?;

        Ok(Self::KeepCachedFor(duration))
    }
}

impl TryFrom<CacheBias> for String {
    type Error = ModelCacheError;
    fn try_from(value: CacheBias) -> ModelCacheResult<Self> {
        Ok(match value {
            CacheBias::KeepCachedFor(duration) => {
                humantime_serde::re::humantime::format_duration(duration).to_string()
            }
            CacheBias::CacheIndefinitely => {
                Into::<&'static str>::into(CacheBias::CacheIndefinitely).to_string()
            }
        })
    }
}

pub struct ModelCache {
    pub(crate) mojang_textures: Arc<
        CacheSystem<str, MojangTexture, ModelCacheConfiguration, (), MojangTextureCacheHandler>,
    >,
    pub(crate) resolved_names:
        CacheSystem<str, Uuid, ModelCacheConfiguration, (), MojangNamesCacheHandler>,
    pub(crate) resolved_textures: CacheSystem<
        RenderRequestEntry,
        ResolvedRenderEntryTextures,
        ModelCacheConfiguration,
        [u8; 1],
        ResolvedModelTexturesCacheHandler,
    >,
}

impl ModelCache {
    pub async fn new(cache_path: PathBuf, cache_config: ModelCacheConfiguration) -> Result<Self> {
        let mojang = CacheSystem::new(
            cache_path.join("textures"),
            cache_config.clone(),
            MojangTextureCacheHandler,
        )
        .await?;

        let mojang = Arc::new(mojang);

        let resolved = CacheSystem::new(
            cache_path.join("resolved"),
            cache_config.clone(),
            ResolvedModelTexturesCacheHandler {
                mojang_texture_cache: mojang.clone(),
            },
        )
        .await?;

        let names = CacheSystem::new(
            cache_path.join("names"),
            cache_config.clone(),
            MojangNamesCacheHandler,
        )
        .await?;

        Ok(Self {
            mojang_textures: mojang.clone(),
            resolved_names: names,
            resolved_textures: resolved,
        })
    }

    pub(crate) async fn do_cache_clean_up(&self) -> Result<()> {
        self.resolved_names.perform_cache_cleanup().await?;
        self.resolved_textures.perform_cache_cleanup().await?;
        self.mojang_textures.perform_cache_cleanup().await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::resolver::ResolvedRenderEntryTextureType::Skin;

    #[tokio::test]
    async fn cleanup_keeps_the_skin_of_a_fresh_player() -> Result<()> {
        let id = Uuid::new_v4();
        let dir = std::env::temp_dir().join(id.to_string());
        let cache = ModelCache::new(
            dir.clone(),
            ModelCacheConfiguration {
                texture_cache_duration: Duration::ZERO,
                username_cache_duration: Duration::ZERO,
                ..Default::default()
            },
        )
        .await?;
        let player = RenderRequestEntry::MojangPlayerUuid(id);
        let png = crate::utils::png::create_png_from_bytes((64, 64), &[255; 64 * 64 * 4])?;
        let texture = MojangTexture::new_unnamed_hashed(png.clone());
        let textures = ResolvedRenderEntryTextures::new([(Skin, texture)].into(), None);
        cache
            .resolved_textures
            .set_cache_entry(&player, &textures)
            .await?;
        cache.resolved_names.set_cache_entry("test", &id).await?;
        cache.do_cache_clean_up().await?;
        let (result, _) = cache
            .resolved_textures
            .get_or_fetch(&player, async { panic!() })
            .await?;
        let names = std::fs::read_dir(dir.join("names")).unwrap().count();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(result.textures[&Skin].data(), png);
        assert_eq!(names, 0);
        Ok(())
    }
}
