use super::{bbmodel_export::internal_bbmodel_export, NMSRState};
use crate::{
    error::{RenderRequestError, Result},
    model::request::{RenderRequest, RenderRequestMode},
    routes::render_model::internal_render_model,
    routes::render_skin::internal_render_skin_or_cape,
};
use axum::{
    extract::State,
    http::HeaderValue,
    response::{IntoResponse, Response},
};
use http::HeaderName;
use hyper::{
    header::{CACHE_CONTROL, CONTENT_TYPE, ETAG},
    Method,
};
use tracing::instrument;
use xxhash_rust::xxh3::xxh3_64;

const IMAGE_PNG_MIME: &str = "image/png";

#[axum::debug_handler]
pub async fn render_post_warning() -> Result<Response> {
    return Err(RenderRequestError::WrongHttpMethodError("POST", "GET").into());
}

#[axum::debug_handler]
pub async fn render_get_warning() -> Result<Response> {
    return Err(RenderRequestError::WrongHttpMethodError("GET", "POST").into());
}

const NMSR_FALLBACK_HEADER: HeaderName = HeaderName::from_static("x-nmsr-fallback");
const NMSR_FALLBACK_TRUE_VALUE: HeaderValue = HeaderValue::from_static("True");

#[axum::debug_handler]
#[instrument(skip(state, method))]
pub async fn render(
    state: State<NMSRState<'static>>,
    method: Method,
    mut request: RenderRequest,
) -> Result<Response> {
    let resolved = state.resolver.resolve(&request).await?;
    let fallback = resolved.is_fallback_textures;
    let is_stale = resolved.is_stale;
    let mut res = if request.mode.is_blockbench_export() {
        internal_bbmodel_export(state, method, request, resolved).await?
    } else if method == Method::HEAD {
        ([(CONTENT_TYPE, HeaderValue::from_static(IMAGE_PNG_MIME))]).into_response()
    } else {
        let result = match request.mode {
            RenderRequestMode::Skin | RenderRequestMode::Cape => {
                internal_render_skin_or_cape(&request, resolved).await
            }
            _ => internal_render_model(&mut request, &state, &resolved).await,
        }?;

        let hash = xxh3_64(&result);
        let mut image = create_image_response(result, &state, &request);
        if let Ok(value) = HeaderValue::from_str(&format!("\"{hash:x}\"")) {
            image.headers_mut().insert(ETAG, value);
        }
        image
    };
    if fallback || is_stale {
        let header = if fallback {
            NMSR_FALLBACK_HEADER
        } else {
            HeaderName::from_static("x-nmsr-stale")
        };
        res.headers_mut().insert(header, NMSR_FALLBACK_TRUE_VALUE);
        res.headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    Ok(res)
}

fn create_image_response<T>(
    skin: T,
    State(state): &State<NMSRState>,
    request: &RenderRequest,
) -> Response
where
    T: IntoResponse,
{
    let mut response = skin.into_response();
    let cache_ctrl = state.get_cache_control_for_request(request);

    if let Ok(cache_ctrl) = HeaderValue::from_str(&cache_ctrl) {
        response.headers_mut().insert(CACHE_CONTROL, cache_ctrl);
    }

    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(IMAGE_PNG_MIME));

    response
}
