use axum::http::{HeaderName, HeaderValue};
use http::StatusCode;
use http_body_util::{BodyExt, Empty};
use hyper::{body::Bytes, Method, Request};
use hyper_tls::{native_tls::TlsConnector, HttpsConnector};
use hyper_util::{
    client::legacy::{connect::HttpConnector, Client},
    rt::TokioExecutor,
};
use std::{net::IpAddr, time::Duration};
use tower::{
    balance::p2c::Balance,
    discover::ServiceList,
    load::{CompleteOnResponse, PeakEwmaDiscover},
    util::BoxCloneSyncService,
    ServiceBuilder, ServiceExt,
};
use tower_http::{set_header::SetRequestHeaderLayer, trace::TraceLayer};
use tracing::{instrument, trace, Span};

use crate::error::{MojangRequestError, MojangRequestResult};

pub const USER_AGENT: &str = concat!(
    "NMSR-as-a-Service/",
    env!("VERGEN_IS_LITERALLY_TRASH__IT_DOES_NOT_WORK_AND_IT_ACTUALLY_BREAKS_EVERY_TIME_I_UPDATE_IT__LIKE_SERIOUSLY_HOW_IS_THAT_POSSIBLE___STOP_CHANGING_THE_DAMN_IMPLEMENTATION___I_JUST_WANT_A_STUPID_GIT_HASH"),
);

type HttpService = BoxCloneSyncService<
    Request<Empty<Bytes>>,
    http::Response<
        tower_http::trace::ResponseBody<
            hyper::body::Incoming,
            tower_http::classify::NeverClassifyEos<tower_http::classify::ServerErrorsFailureClass>,
            (),
            (),
        >,
    >,
    tower::BoxError,
>;

pub struct NmsrHttpClient {
    inner: HttpService,
    timeout: Duration,
    retries: usize,
}

impl NmsrHttpClient {
    pub fn new(
        rate_limit_per_second: u64,
        request_timeout_seconds: u64,
        request_retries_count: usize,
        client_ips: &[IpAddr],
        user_agent: Option<&str>,
    ) -> Self {
        let capacity = rate_limit_per_second.saturating_mul(2) as usize;
        let client = |client_ip| {
            let mut http = HttpConnector::new();
            http.set_nodelay(true);
            http.enforce_http(false);
            http.set_local_address(client_ip);

            let tls = TlsConnector::new().expect("Expected TLS connector to be valid");

            let https = HttpsConnector::from((http, tls.into()));

            // A new higher level client from hyper is in the works, so we gotta use the legacy one
            let client = Client::builder(TokioExecutor::new())
                .http2_keep_alive_while_idle(true)
                .build(https);

            let tracing = TraceLayer::new_for_http().on_body_chunk(()).on_eos(());

            ServiceBuilder::new()
                .buffer(capacity)
                .rate_limit(rate_limit_per_second, Duration::from_secs(1))
                .layer(tracing)
                .layer(SetRequestHeaderLayer::overriding(
                    HeaderName::from_static("user-agent"),
                    HeaderValue::from_str(user_agent.unwrap_or(USER_AGENT))
                        .expect("Expected user-agent to be valid"),
                ))
                .map_request(move |request| {
                    if let Some(ip) = client_ip {
                        trace!("Outgoing request from IP: {}", ip);
                    }
                    request
                })
                .service(client)
        };

        let inner = match client_ips {
            [] => HttpService::new(client(None)),
            [ip] => HttpService::new(client(Some(*ip))),
            ips => {
                let clients = ips.iter().map(|ip| client(Some(*ip))).collect::<Vec<_>>();
                let load = PeakEwmaDiscover::new(
                    ServiceList::new(clients),
                    Duration::from_secs(1),
                    Duration::from_millis(50),
                    CompleteOnResponse::default(),
                );
                HttpService::new(
                    ServiceBuilder::new()
                        .buffer(capacity)
                        .service(Balance::new(load)),
                )
            }
        };

        Self {
            inner,
            timeout: Duration::from_secs(request_timeout_seconds),
            retries: request_retries_count,
        }
    }

    #[instrument(skip(self, parent_span, on_error), parent = parent_span, err)]
    pub(crate) async fn do_request(
        &self,
        url: &str,
        method: Method,
        parent_span: &Span,
        on_error: impl FnOnce() -> Option<MojangRequestError>,
    ) -> MojangRequestResult<Bytes> {
        let request = Request::builder()
            .method(method)
            .uri(url)
            .body(Empty::new())?;
        let exchange = async {
            let mut retries = self.retries;
            let response = loop {
                match self.inner.clone().oneshot(request.clone()).await {
                    Ok(response) => break response,
                    Err(_) if retries > 0 => retries -= 1,
                    Err(error) => return Err(MojangRequestError::BoxedRequestError(error)),
                }
            };
            if response.status() != StatusCode::OK {
                if let Some(error) = on_error() {
                    return Err(error);
                }
            }
            response
                .into_body()
                .collect()
                .await
                .map(http_body_util::Collected::to_bytes)
                .map_err(|error| MojangRequestError::BoxedRequestError(Box::new(error)))
        };
        tokio::time::timeout(self.timeout, exchange)
            .await
            .map_err(|error| MojangRequestError::BoxedRequestError(Box::new(error)))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stalled_body_times_out() {
        let app = axum::Router::new().route(
            "/",
            axum::routing::get(|| async {
                axum::body::Body::from_stream(
                    tokio_stream::pending::<Result<Bytes, std::io::Error>>(),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let client = NmsrHttpClient::new(10, 1, 2, &[], None);
        let span = Span::none();
        let request = client.do_request(&url, Method::GET, &span, || None);
        let result = tokio::time::timeout(Duration::from_secs(3), request)
            .await
            .unwrap();
        assert!(matches!(
            result,
            Err(MojangRequestError::BoxedRequestError(_))
        ));
    }
}
