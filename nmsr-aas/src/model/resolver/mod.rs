use self::{
    geyser::resolve_geyser_uuid_to_texture_and_model,
    mojang::{client::MojangClient, model::GameProfileTexture},
};
use super::request::{
    cache::ModelCache,
    entry::{RenderRequestEntry, RenderRequestEntryModel},
    RenderRequest,
};
#[cfg(feature = "ears")]
use crate::model::request::RenderRequestFeatures;
use crate::{
    error::{MojangRequestError, RenderRequestError, Result},
    model::resolver::{
        default_skins::DefaultSkinResolver, mojang::client::MojangTextureRequestType,
    },
};
use derive_more::Debug;
#[cfg(feature = "ears")]
use ears_rs::{alfalfa::AlfalfaDataKey, features::EarsFeatures, parser::EarsParser};
#[cfg(feature = "ears")]
use nmsr_rendering::high_level::parts::provider::ears::PlayerPartEarsTextureType;
use nmsr_rendering::high_level::types::PlayerPartTextureType;
use std::{collections::BTreeMap, sync::Arc};
use strum::EnumCount;
use tracing::{instrument, trace_span, Instrument, Span};
use uuid::Uuid;
use xxhash_rust::xxh3::xxh3_128;

pub mod default_skins;
pub mod geyser;
pub mod mojang;

pub struct RenderRequestResolver {
    model_cache: ModelCache,
    mojang_requests_client: Arc<MojangClient>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ResolvedRenderEntryTextureType {
    Cape,
    Skin,
    #[cfg(feature = "ears")]
    Ears(ResolvedRenderEntryEarsTextureType),
}

impl From<ResolvedRenderEntryTextureType> for &'static str {
    fn from(value: ResolvedRenderEntryTextureType) -> Self {
        match value {
            ResolvedRenderEntryTextureType::Cape => "Cape",
            ResolvedRenderEntryTextureType::Skin => "Skin",
            #[cfg(feature = "ears")]
            ResolvedRenderEntryTextureType::Ears(ears) => ears.key(),
        }
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ResolvedRenderEntryEarsTextureType {
    Cape,
    Wings,
    DisplacedSkin,
    EmissiveDisplacedSkin,
    /// The non-emissive remaining part of the skin texture.
    EmissiveProcessedSkin,
    /// The non-emissive remaining part of the wings texture.
    EmissiveProcessedWings,
    /// The emissive skin texture type.
    EmissiveSkin,
    /// The emissive wings texture type.
    EmissiveWings,
}

#[cfg(feature = "ears")]
impl From<ResolvedRenderEntryEarsTextureType> for PlayerPartEarsTextureType {
    fn from(value: ResolvedRenderEntryEarsTextureType) -> Self {
        match value {
            ResolvedRenderEntryEarsTextureType::Cape => Self::Cape,
            ResolvedRenderEntryEarsTextureType::Wings => Self::Wings,
            ResolvedRenderEntryEarsTextureType::EmissiveSkin => Self::EmissiveSkin,
            ResolvedRenderEntryEarsTextureType::DisplacedSkin => Self::DisplacedSkin,
            ResolvedRenderEntryEarsTextureType::EmissiveDisplacedSkin => {
                Self::EmissiveDisplacedSkin
            }
            ResolvedRenderEntryEarsTextureType::EmissiveProcessedSkin => {
                Self::EmissiveProcessedSkin
            }
            ResolvedRenderEntryEarsTextureType::EmissiveProcessedWings => {
                Self::EmissiveProcessedWings
            }
            ResolvedRenderEntryEarsTextureType::EmissiveWings => Self::EmissiveWings,
        }
    }
}

#[cfg(feature = "ears")]
impl ResolvedRenderEntryEarsTextureType {
    const fn alfalfa_key(self) -> Option<AlfalfaDataKey> {
        match self {
            Self::Cape => Some(AlfalfaDataKey::Cape),
            Self::Wings => Some(AlfalfaDataKey::Wings),
            Self::DisplacedSkin
            | Self::EmissiveDisplacedSkin
            | Self::EmissiveSkin
            | Self::EmissiveProcessedSkin
            | Self::EmissiveProcessedWings
            | Self::EmissiveWings => None,
        }
    }

    fn key(self) -> &'static str {
        PlayerPartEarsTextureType::from(self).key()
    }
}

impl From<ResolvedRenderEntryTextureType> for PlayerPartTextureType {
    fn from(value: ResolvedRenderEntryTextureType) -> Self {
        match value {
            ResolvedRenderEntryTextureType::Skin => Self::Skin,
            ResolvedRenderEntryTextureType::Cape => Self::Cape,
            #[cfg(feature = "ears")]
            ResolvedRenderEntryTextureType::Ears(ears) => {
                PlayerPartEarsTextureType::from(ears).into()
            }
        }
    }
}

pub struct MojangTexture {
    hash: Option<String>,
    data: Vec<u8>,
}

impl MojangTexture {
    pub(crate) fn new_named(hash: String, data: Vec<u8>) -> Self {
        Self {
            hash: Some(hash),
            data,
        }
    }

    pub(crate) fn new_unnamed(data: Vec<u8>) -> Self {
        Self { hash: None, data }
    }

    pub(crate) fn new_unnamed_hashed(data: Vec<u8>) -> Self {
        let hash = format!("{:x}", xxh3_128(&data));

        Self {
            hash: Some(hash),
            data,
        }
    }

    #[must_use]
    pub const fn hash(&self) -> Option<&String> {
        self.hash.as_ref()
    }

    #[must_use]
    pub fn data(&self) -> &[u8] {
        self.data.as_ref()
    }
}

pub struct ResolvedRenderEntryTextures {
    pub model: Option<RenderRequestEntryModel>,
    pub textures: BTreeMap<ResolvedRenderEntryTextureType, MojangTexture>,
}

pub struct ResolvedRenderEntryTexturesMarker {
    pub model: u8,
}

impl From<ResolvedRenderEntryTextures> for ResolvedRenderEntryTexturesMarker {
    fn from(value: ResolvedRenderEntryTextures) -> Self {
        let model = value
            .model
            .map_or(RenderRequestEntryModel::COUNT as u8, |value| value as u8);

        Self { model }
    }
}

impl ResolvedRenderEntryTextures {
    #[must_use]
    pub const fn new(
        textures: BTreeMap<ResolvedRenderEntryTextureType, MojangTexture>,
        model: Option<RenderRequestEntryModel>,
    ) -> Self {
        Self { model, textures }
    }

    #[must_use]
    pub fn new_from_marker_slice(
        textures: BTreeMap<ResolvedRenderEntryTextureType, MojangTexture>,
        marker: &[u8],
    ) -> Self {
        let model = RenderRequestEntryModel::from_repr(marker[0] as usize);

        Self { model, textures }
    }

    #[must_use]
    pub fn to_marker_slice(&self) -> [u8; 1] {
        let model = self
            .model
            .map_or(RenderRequestEntryModel::COUNT as u8, |m| m as u8);

        [model]
    }
}

impl RenderRequestResolver {
    pub fn new(model_cache: ModelCache, client: Arc<MojangClient>) -> Self {
        Self {
            model_cache,
            mojang_requests_client: client,
        }
    }

    async fn fetch_game_profile_texture(
        &self,
        texture: Option<&GameProfileTexture>,
        req_type: MojangTextureRequestType,
    ) -> Result<Option<MojangTexture>> {
        if let Some(texture) = texture {
            let texture_id = texture.hash()?;
            let texture_url = texture.url();

            let texture = self
                .fetch_texture_from_mojang(texture_id, Some(texture_url), req_type)
                .await?;

            Ok(Some(texture))
        } else {
            Ok(None)
        }
    }

    #[instrument(skip(self), parent = &Span::current())]
    async fn fetch_texture_from_mojang(
        &self,
        texture_id: &str,
        texture_url: Option<&str>,
        req_type: MojangTextureRequestType,
    ) -> Result<MojangTexture> {
        let fetch = async {
            let bytes = self
                .mojang_requests_client
                .fetch_texture_from_mojang(texture_id, texture_url, req_type)
                .await?;
            Ok(MojangTexture::new_named(texture_id.to_owned(), bytes))
        };
        Ok(self
            .model_cache
            .mojang_textures
            .get_or_fetch(texture_id, fetch)
            .await?
            .0)
    }

    #[instrument(skip(self))]
    async fn resolve_entry_textures(
        &self,
        entry: &RenderRequestEntry,
    ) -> Result<(ResolvedRenderEntryTextures, bool)> {
        let player;
        let mut stale_name = false;
        let entry = if let RenderRequestEntry::MojangPlayerName(name) = entry {
            let (id, stale) = self
                .model_cache
                .resolved_names
                .get_or_fetch(name, async {
                    Ok(self
                        .mojang_requests_client
                        .resolve_name_to_uuid(name)
                        .await?)
                })
                .await?;
            stale_name = stale;
            player = RenderRequestEntry::MojangPlayerUuid(id);
            &player
        } else {
            entry
        };
        #[cfg_attr(not(feature = "ears"), allow(unused_mut))]
        let (mut result, stale) = self
            .model_cache
            .resolved_textures
            .get_or_fetch(entry, Box::pin(self.fetch_entry_textures(entry)))
            .await?;
        #[cfg(feature = "ears")]
        if let Some(skin) = result
            .textures
            .remove(&ResolvedRenderEntryTextureType::Skin)
        {
            Self::resolve_ears_textures(&skin, &mut result.textures);
            result
                .textures
                .insert(ResolvedRenderEntryTextureType::Skin, skin);
        }
        Ok((result, stale || stale_name))
    }

    async fn fetch_entry_textures(
        &self,
        entry: &RenderRequestEntry,
    ) -> Result<ResolvedRenderEntryTextures> {
        let model: Option<RenderRequestEntryModel>;
        let skin_texture: Option<MojangTexture>;
        let cape_texture: Option<MojangTexture>;

        match &entry {
            RenderRequestEntry::MojangPlayerName(_) => unreachable!(),
            RenderRequestEntry::MojangPlayerUuid(id)
            | RenderRequestEntry::MojangOfflinePlayerUuid(id) => {
                if matches!(&entry, RenderRequestEntry::MojangOfflinePlayerUuid(_))
                    && !self
                        .mojang_requests_client
                        .mojank_config()
                        .allow_offline_mode_uuids
                {
                    return Err(RenderRequestError::InvalidPlayerUuidRequest(
                        id.to_string(),
                        id.get_version_num(),
                    ))?;
                }

                let result = self
                    .mojang_requests_client
                    .resolve_uuid_to_game_profile(id)
                    .instrument(trace_span!("resolve_uuid_to_game_profile", uuid = %id))
                    .await?;

                let textures = result.textures()?;

                let slim;
                if let Some(skin) = textures.skin() {
                    slim = skin.is_slim();
                    skin_texture = self
                        .fetch_game_profile_texture(Some(skin), MojangTextureRequestType::Skin)
                        .await?;
                } else {
                    slim = DefaultSkinResolver::is_default_skin_for_uuid_slim(*id);
                    let hash = DefaultSkinResolver::resolve_default_skin_for_uuid(*id, Some(slim));
                    skin_texture = Some(
                        self.fetch_texture_from_mojang(
                            hash,
                            None,
                            MojangTextureRequestType::DefaultSkin,
                        )
                        .await?,
                    );
                }
                model = Some(if slim {
                    RenderRequestEntryModel::Alex
                } else {
                    RenderRequestEntryModel::Steve
                });
                cape_texture = self
                    .fetch_game_profile_texture(textures.cape(), MojangTextureRequestType::Cape)
                    .await?;
            }
            RenderRequestEntry::GeyserPlayerUuid(id) => {
                let (texture_id, player_model) =
                    resolve_geyser_uuid_to_texture_and_model(&self.mojang_requests_client, id)
                        .await?;

                skin_texture = Some(
                    self.fetch_texture_from_mojang(
                        &texture_id,
                        None,
                        MojangTextureRequestType::Skin,
                    )
                    .await?,
                );
                cape_texture = None;

                model = Some(player_model);
            }
            RenderRequestEntry::TextureHash(skin_hash) => {
                // If the skin is not cached, we'll have to fetch it from Mojang.
                skin_texture = Some(
                    self.fetch_texture_from_mojang(skin_hash, None, MojangTextureRequestType::Skin)
                        .await?,
                );
                cape_texture = None;
                model = None;
            }
            RenderRequestEntry::DefaultSkinTextureHash(skin_hash) => {
                // Handle default skin textures. These have to go straight to Mojang, whether or not the user changed the config.
                skin_texture = Some(
                    self.fetch_texture_from_mojang(
                        skin_hash,
                        None,
                        MojangTextureRequestType::DefaultSkin,
                    )
                    .await?,
                );
                cape_texture = None;
                model = None;
            }
            RenderRequestEntry::PlayerSkin(skin_bytes, cape_bytes) => {
                skin_texture = Some(MojangTexture::new_unnamed(skin_bytes.clone()));
                cape_texture = cape_bytes.to_owned().map(|b| MojangTexture::new_unnamed(b));
                model = None;
            }
        }

        let mut textures = BTreeMap::new();

        if let Some(cape_texture) = cape_texture {
            textures.insert(ResolvedRenderEntryTextureType::Cape, cape_texture);
        }

        if let Some(skin_texture) = skin_texture {
            textures.insert(ResolvedRenderEntryTextureType::Skin, skin_texture);
        }
        Ok(ResolvedRenderEntryTextures::new(textures, model))
    }

    #[cfg(feature = "ears")]
    fn resolve_ears_textures(
        skin_texture: &MojangTexture,
        textures: &mut BTreeMap<ResolvedRenderEntryTextureType, MojangTexture>,
    ) -> Option<EarsFeatures> {
        use crate::utils::png::create_png_from_bytes;
        use ears_rs::utils::EarsEmissivePalette;
        use image::DynamicImage;
        use std::borrow::Cow;
        use xxhash_rust::xxh3::xxh3_128;

        let skin_image = image::load_from_memory(skin_texture.data())
            .ok()?
            .into_rgba8();
        let features = EarsParser::parse(&skin_image).ok().flatten()?;
        let alfalfa = ears_rs::alfalfa::read_alfalfa(&skin_image).ok().flatten();

        if let Some(alfalfa) = alfalfa {
            for texture_type in &[
                ResolvedRenderEntryEarsTextureType::Cape,
                ResolvedRenderEntryEarsTextureType::Wings,
            ] {
                if let Some(alfalfa_key) = texture_type.alfalfa_key() {
                    if let Some(data) = alfalfa.get_data(alfalfa_key) {
                        let hash = format!("{:x}", xxh3_128(data));

                        let data = if alfalfa_key == AlfalfaDataKey::Cape {
                            let image = image::load_from_memory(data)
                                .map(DynamicImage::into_rgba8)
                                .map(ears_rs::utils::convert_ears_cape_to_mojang_cape)
                                .ok()
                                .and_then(|i| {
                                    create_png_from_bytes((i.width(), i.height()), &i).ok()
                                });

                            image.map_or(Cow::Borrowed(data), Cow::Owned)
                        } else {
                            Cow::Borrowed(data)
                        };

                        textures.insert(
                            ResolvedRenderEntryTextureType::Ears(*texture_type),
                            MojangTexture::new_named(hash, data.into_owned()),
                        );
                    }
                }
            }
        }

        if let Some(displaced_skin) = ears_rs::utils::extract_displaced_skin(&skin_image, &features)
        {
            textures.insert(
                ResolvedRenderEntryTextureType::Ears(
                    ResolvedRenderEntryEarsTextureType::DisplacedSkin,
                ),
                MojangTexture::new_unnamed_hashed(
                    create_png_from_bytes(
                        (displaced_skin.width(), displaced_skin.height()),
                        &displaced_skin,
                    )
                    .ok()?,
                ),
            );
        }

        if features.emissive {
            let emissive_map = [
                (
                    ResolvedRenderEntryTextureType::Skin,
                    Some(ResolvedRenderEntryTextureType::Ears(
                        ResolvedRenderEntryEarsTextureType::EmissiveProcessedSkin,
                    )),
                    ResolvedRenderEntryTextureType::Ears(
                        ResolvedRenderEntryEarsTextureType::EmissiveSkin,
                    ),
                ),
                (
                    ResolvedRenderEntryTextureType::Ears(
                        ResolvedRenderEntryEarsTextureType::DisplacedSkin,
                    ),
                    None,
                    ResolvedRenderEntryTextureType::Ears(
                        ResolvedRenderEntryEarsTextureType::EmissiveDisplacedSkin,
                    ),
                ),
                (
                    ResolvedRenderEntryTextureType::Ears(ResolvedRenderEntryEarsTextureType::Wings),
                    Some(ResolvedRenderEntryTextureType::Ears(
                        ResolvedRenderEntryEarsTextureType::EmissiveProcessedWings,
                    )),
                    ResolvedRenderEntryTextureType::Ears(
                        ResolvedRenderEntryEarsTextureType::EmissiveWings,
                    ),
                ),
            ];

            fn apply_emissive(
                textures: &mut BTreeMap<ResolvedRenderEntryTextureType, MojangTexture>,
                source_texture: Option<&MojangTexture>,
                source: ResolvedRenderEntryTextureType,
                processed_target: Option<ResolvedRenderEntryTextureType>,
                target: ResolvedRenderEntryTextureType,
                palette: &EarsEmissivePalette,
            ) -> Option<()> {
                let texture = source_texture.or_else(|| textures.get(&source))?;

                let mut original_img = image::load_from_memory(texture.data()).ok()?.into_rgba8();

                let emissive_texture =
                    ears_rs::utils::apply_emissive_palette(&mut original_img, palette).ok()?;

                textures.insert(
                    target,
                    MojangTexture::new_unnamed_hashed(
                        create_png_from_bytes(
                            (emissive_texture.width(), emissive_texture.height()),
                            &emissive_texture,
                        )
                        .ok()?,
                    ),
                );

                if let Some(processed_target) = processed_target {
                    textures.insert(
                        processed_target,
                        MojangTexture::new_unnamed_hashed(
                            create_png_from_bytes(
                                (original_img.width(), original_img.height()),
                                &original_img,
                            )
                            .ok()?,
                        ),
                    );
                }

                Some(())
            }

            if let Ok(Some(palette)) = ears_rs::utils::extract_emissive_palette(&skin_image) {
                for (source, processed_target, target) in &emissive_map {
                    apply_emissive(
                        textures,
                        Some(skin_texture)
                            .filter(|_| *source == ResolvedRenderEntryTextureType::Skin),
                        *source,
                        *processed_target,
                        *target,
                        &palette,
                    );
                }
            }
        }

        Some(features)
    }

    pub async fn resolve(&self, request: &RenderRequest) -> Result<ResolvedRenderRequest> {
        let resolved = self.resolve_raw(request).await;

        // TODO: Clean-up this code.
        if let Err(_) = &resolved {
            if self
                .mojang_requests_client
                .mojank_config()
                .use_default_skins_when_missing
            {
                let uuid = match &request.entry {
                    RenderRequestEntry::GeyserPlayerUuid(u)
                    | RenderRequestEntry::MojangOfflinePlayerUuid(u)
                    | RenderRequestEntry::MojangPlayerUuid(u) => Some(*u),
                    RenderRequestEntry::TextureHash(_)
                    | RenderRequestEntry::DefaultSkinTextureHash(_)
                    | RenderRequestEntry::PlayerSkin(_, _) => None,
                    RenderRequestEntry::MojangPlayerName(_) => Some(Uuid::new_v4()),
                };

                if let Some(uuid) = uuid {
                    let optional_slim_model =
                        request.model.map(|m| m == RenderRequestEntryModel::Alex);

                    let (default_skin, is_default_slim) =
                        DefaultSkinResolver::resolve_default_skin_for_uuid_parts(
                            uuid,
                            optional_slim_model,
                        );

                    let new_entry =
                        RenderRequestEntry::default_skin_hash(default_skin, is_default_slim);

                    // I didn't really want to clone the entire request, but I don't see a way around it.
                    let mut new_request = request.clone();
                    new_request.entry = new_entry;

                    let mut result = self.resolve_raw(&new_request).await?;
                    // Hijhack the model to be the same as the original request.
                    result.model = if is_default_slim {
                        RenderRequestEntryModel::Alex
                    } else {
                        RenderRequestEntryModel::Steve
                    };
                    result.is_fallback_textures = true;

                    return Ok(result);
                }
            }
        }

        resolved
    }

    async fn resolve_raw(&self, request: &RenderRequest) -> Result<ResolvedRenderRequest> {
        // First, we need to resolve the skin and cape textures.
        let (resolved_textures, is_stale) = self
            .resolve_entry_textures(&request.entry)
            .await
            .map_err(|e| {
                MojangRequestError::UnableToResolveRenderRequestEntity(
                    Box::new(e),
                    request.entry.clone(),
                )
            })?;

        let final_model = request
            .model
            .or(resolved_textures.model)
            .unwrap_or_default();

        // Load the textures into memory.
        let mut textures = BTreeMap::new();
        for (texture_type, texture) in resolved_textures.textures {
            #[cfg(feature = "ears")]
            {
                if let ResolvedRenderEntryTextureType::Ears(_) = texture_type {
                    if !request.features.contains(RenderRequestFeatures::Ears) {
                        continue;
                    }
                }
            }

            textures.insert(texture_type, texture.data);
        }

        Ok(ResolvedRenderRequest {
            model: final_model,
            textures,
            is_fallback_textures: false,
            is_stale,
        })
    }

    #[inline]
    pub(crate) async fn do_cache_clean_up(&self) -> Result<()> {
        self.model_cache.do_cache_clean_up().await
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedRenderRequest {
    pub model: RenderRequestEntryModel,
    #[debug(skip)]
    pub textures: BTreeMap<ResolvedRenderEntryTextureType, Vec<u8>>,
    pub is_fallback_textures: bool,
    pub is_stale: bool,
}

#[cfg(test)]
mod recovery {
    use super::*;
    use crate::{
        config::{ModelCacheConfiguration, MojankConfiguration},
        model::request::RenderRequestMode,
    };
    use axum::{http::StatusCode, response::IntoResponse, routing::get, Json, Router};
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde_json::json;
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    #[tokio::test]
    async fn stale_skin_survives_an_outage_but_not_a_missing_profile() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let attempts = Arc::new(AtomicUsize::new(0));
        let profile = {
            let url = format!("{base}/texture/custom");
            move || {
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                let url = url.clone();
                async move {
                    let textures = match attempt {
                        0 | 3 => json!({"SKIN": {"url": url}}),
                        2 => return (StatusCode::OK, "<html>gateway error</html>").into_response(),
                        4 => return StatusCode::NO_CONTENT.into_response(),
                        6 => json!({}),
                        _ => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                    };
                    let value = STANDARD.encode(json!({"textures": textures}).to_string());
                    Json(json!({"properties": [{"name": "textures", "value": value}]}))
                        .into_response()
                }
            }
        };
        let app = Router::new()
            .route("/session/minecraft/profile/{id}", get(profile))
            .route(
                "/texture/{hash}",
                get(
                    |axum::extract::Path(hash): axum::extract::Path<String>| async move {
                        let shade = if hash == "custom" { 255 } else { 128 };
                        crate::utils::png::create_png_from_bytes((64, 64), &[shade; 64 * 64 * 4])
                            .unwrap()
                    },
                ),
            );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = MojankConfiguration {
            session_server: base.clone(),
            textures_server: base,
            default_skins_use_official_textures_server: false,
            ..Default::default()
        };
        let id = Uuid::new_v4();
        let dir = std::env::temp_dir().join(id.to_string());
        let cache = ModelCache::new(
            dir.clone(),
            ModelCacheConfiguration {
                resolve_cache_duration: Duration::ZERO,
                ..Default::default()
            },
        )
        .await?;
        let resolver =
            RenderRequestResolver::new(cache, Arc::new(MojangClient::new(Arc::new(config))?));
        let request = RenderRequest::new_from_excluded_features(
            RenderRequestMode::Skin,
            RenderRequestEntry::MojangPlayerUuid(id),
            None,
            enumset::EnumSet::empty(),
            None,
        );
        let first = resolver.resolve(&request).await?;
        resolver.do_cache_clean_up().await?;
        let stale = resolver.resolve(&request).await?;
        assert!(stale.is_stale);
        let corrupt = resolver.resolve(&request).await?;
        assert!(corrupt.is_stale);
        let recovered = resolver.resolve(&request).await?;
        let missing = resolver.resolve(&request).await?;
        let outage = resolver.resolve(&request).await?;
        let skinless = resolver.resolve(&request).await?;
        std::fs::remove_dir_all(dir).unwrap();
        assert!(!first.is_fallback_textures);
        assert_eq!(stale.textures, first.textures);
        assert_eq!(corrupt.textures, first.textures);
        assert_eq!(recovered.textures, first.textures);
        assert!(missing.is_fallback_textures && outage.is_fallback_textures);
        assert_ne!(outage.textures, first.textures);
        assert!(!skinless.is_fallback_textures);
        assert_eq!(skinless.textures, missing.textures);
        Ok(())
    }

    #[tokio::test]
    async fn slow_fetch_does_not_block_unrelated_cached_player() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let cached_id = Uuid::new_v4();
        let slow_id = Uuid::new_v4();
        let slow_str = slow_id.to_string();
        let profile_base = base.clone();
        let app = Router::new()
            .route(
                "/session/minecraft/profile/{id}",
                get(move |axum::extract::Path(id): axum::extract::Path<String>| {
                    let profile_base = profile_base.clone();
                    let slow_str = slow_str.clone();
                    async move {
                        if id == slow_str {
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                        let url = format!("{profile_base}/texture/{id}");
                        let value =
                            STANDARD.encode(json!({"textures": {"SKIN": {"url": url}}}).to_string());
                        Json(json!({"properties": [{"name": "textures", "value": value}]}))
                    }
                }),
            )
            .route(
                "/texture/{hash}",
                get(|| async {
                    crate::utils::png::create_png_from_bytes((64, 64), &[200; 64 * 64 * 4]).unwrap()
                }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = MojankConfiguration {
            session_server: base.clone(),
            textures_server: base,
            ..Default::default()
        };
        let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let cache = ModelCache::new(dir.clone(), ModelCacheConfiguration::default()).await?;
        let resolver = Arc::new(RenderRequestResolver::new(
            cache,
            Arc::new(MojangClient::new(Arc::new(config))?),
        ));
        let cached_req = RenderRequest::new_from_excluded_features(
            RenderRequestMode::Skin,
            RenderRequestEntry::MojangPlayerUuid(cached_id),
            None,
            enumset::EnumSet::empty(),
            None,
        );
        let slow_req = RenderRequest::new_from_excluded_features(
            RenderRequestMode::Skin,
            RenderRequestEntry::MojangPlayerUuid(slow_id),
            None,
            enumset::EnumSet::empty(),
            None,
        );
        let _ = resolver.resolve(&cached_req).await?;
        let r2 = resolver.clone();
        let slow = tokio::spawn(async move { r2.resolve(&slow_req).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let start = std::time::Instant::now();
        let hit = resolver.resolve(&cached_req).await?;
        let elapsed = start.elapsed();
        slow.await.unwrap()?;
        std::fs::remove_dir_all(dir).unwrap();
        assert!(!hit.is_stale);
        assert!(elapsed < Duration::from_millis(250));
        Ok(())
    }
}
