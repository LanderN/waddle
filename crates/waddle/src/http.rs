//! The desktop window's HTTP client for GPUI: GET requests over hyper, which is what markdown
//! images from URLs and from a server on another machine need.

use std::future::Future;
use std::pin::Pin;

use axum::body::Bytes;
use gpui_kit::http_client::http::{HeaderValue, Request, Response, StatusCode, Uri, header};
use gpui_kit::http_client::{AsyncBody, HttpClient, RedirectPolicy, Url};
use http_body_util::{BodyExt, Empty, Limited};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;

/// The most a response body may hold; the largest image Waddle shows is 20 MB.
const MAX_BODY: usize = 32 << 20;

pub struct Http {
    client: Client<HttpsConnector<HttpConnector>, Empty<Bytes>>,
    runtime: tokio::runtime::Runtime,
}

impl Http {
    pub fn new() -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_provider_and_webpki_roots(rustls::crypto::aws_lc_rs::default_provider())
            .map_err(std::io::Error::other)?
            .https_or_http()
            .enable_http1()
            .enable_http2()
            .build();
        let client = Client::builder(TokioExecutor::new()).build(https);
        Ok(Self { client, runtime })
    }
}

impl HttpClient for Http {
    fn user_agent(&self) -> Option<&HeaderValue> {
        None
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(&self, req: Request<AsyncBody>) -> Pin<Box<dyn Future<Output = anyhow::Result<Response<AsyncBody>>> + Send>> {
        let redirects = match req.extensions().get::<RedirectPolicy>() {
            None | Some(RedirectPolicy::NoFollow) => 0,
            Some(RedirectPolicy::FollowLimit(n)) => *n,
            Some(RedirectPolicy::FollowAll) => 10,
        };
        let (client, mut uri) = (self.client.clone(), req.uri().clone());
        let task = self.runtime.spawn(async move {
            for _ in 0..=redirects {
                let res = client.request(Request::get(uri.clone()).body(Empty::new())?).await?;
                let location = res.headers().get(header::LOCATION).and_then(|l| l.to_str().ok());
                if let (true, Some(next)) = (res.status().is_redirection(), location) {
                    uri = Url::parse(&uri.to_string())?.join(next)?.as_str().parse::<Uri>()?;
                    continue;
                }
                let status = res.status();
                let body = Limited::new(res.into_body(), MAX_BODY).collect().await.map_err(|e| anyhow::anyhow!(e))?.to_bytes();
                return Ok(Response::builder().status(status).body(AsyncBody::from(body))?);
            }
            Ok(Response::builder().status(StatusCode::LOOP_DETECTED).body(AsyncBody::empty())?)
        });
        Box::pin(async move { task.await? })
    }
}
