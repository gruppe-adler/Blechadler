//! Client for the gallery on the homepage, see `gallery.router.ts` in gruppe-adler/gruppe-adler.de

use std::time::Duration;

use anyhow::{Context as _, bail};
use bytes::{Bytes, BytesMut};
use reqwest::{
    Client, RequestBuilder, StatusCode, Url,
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue},
    redirect::Policy,
};
use serde::{Deserialize, Serialize};
use tracing::warn;

pub const MAX_IMAGE_BYTES: u64 = 40 * 1024 * 1024;
pub const MAX_IMAGE_PIXELS: u64 = 100_000_000;
pub const IMAGE_TYPES: [&str; 3] = ["image/jpeg", "image/png", "image/webp"];
pub const MAX_TEXT_LENGTH: u16 = 200;

const MIN_TOKEN_LENGTH: usize = 32;
const MAX_TRIES: u32 = 4;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
/// The server processes one image at a time, so it can take a while until it's our turn
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Size {
    Full,
    #[default]
    Half,
    Third,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Fields {
    /// Nothing is added twice with the same source
    pub source: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub author: String,
    pub size: Size,
    /// ISO 8601
    pub created_at: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Added {
    New,
    AlreadyThere,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum UploadError {
    /// Only this item doesn't work
    #[error("{0}")]
    Rejected(String),
    /// The next items would fail as well
    #[error("{0}")]
    Unavailable(String),
}

pub struct GalleryClient {
    api: Client,
    /// A separate client, so that the token is never sent to Discord
    downloads: Client,
    base_url: String,
    retry_delay: Duration,
}

impl GalleryClient {
    pub fn new(base_url: &str, token: &str, retry_delay: Duration) -> anyhow::Result<Self> {
        let url = Url::parse(base_url).context("gallery url is invalid")?;
        if url.scheme() != "https" && !matches!(url.host_str(), Some("localhost" | "127.0.0.1")) {
            bail!("gallery url has to start with https://, otherwise the token isn't encrypted");
        }
        if token.len() < MIN_TOKEN_LENGTH {
            bail!("GALLERY_TOKEN needs at least {MIN_TOKEN_LENGTH} characters");
        }

        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))
            .context("GALLERY_TOKEN contains invalid characters")?;
        authorization.set_sensitive(true);

        Ok(Self {
            api: Client::builder()
                .default_headers(HeaderMap::from_iter([(AUTHORIZATION, authorization)]))
                .redirect(Policy::none()) // a redirect would lose the image
                .timeout(UPLOAD_TIMEOUT)
                .build()?,
            downloads: Client::builder().timeout(DOWNLOAD_TIMEOUT).build()?,
            base_url: base_url.trim_end_matches('/').to_owned(),
            retry_delay,
        })
    }

    /// Downloads an attachment from Discord
    pub async fn download(&self, url: &str) -> Result<Bytes, UploadError> {
        let mut attempt = 1;
        loop {
            match self.try_download(url).await {
                Ok(result) => return result,
                Err(error) if attempt == MAX_TRIES => {
                    warn!(error = %error.without_url(), "could not download attachment");
                    return Err(UploadError::Rejected(
                        "konnte nicht von Discord geladen werden".to_owned(),
                    ));
                }
                Err(_) => self.wait(&mut attempt).await,
            }
        }
    }

    /// The outer error can be retried
    async fn try_download(&self, url: &str) -> Result<Result<Bytes, UploadError>, reqwest::Error> {
        let mut response = self.downloads.get(url).send().await?;
        let status = response.status();
        if status.is_client_error() && status != StatusCode::TOO_MANY_REQUESTS {
            return Ok(Err(UploadError::Rejected(
                "gibt es bei Discord nicht mehr".to_owned(),
            )));
        }
        response.error_for_status_ref()?;

        let mut data = BytesMut::new();
        while let Some(chunk) = response.chunk().await? {
            if (data.len() + chunk.len()) as u64 > MAX_IMAGE_BYTES {
                return Ok(Err(UploadError::Rejected("ist zu groß".to_owned())));
            }
            data.extend_from_slice(&chunk);
        }
        Ok(Ok(data.freeze()))
    }

    pub async fn add_image(
        &self,
        data: Bytes,
        content_type: &str,
        fields: &Fields,
    ) -> Result<Added, UploadError> {
        let request = self
            .api
            .post(format!("{}/image", self.base_url))
            .query(fields)
            .header(CONTENT_TYPE, content_type)
            .body(data);
        self.send(request).await
    }

    pub async fn add_video(&self, video_id: &str, fields: &Fields) -> Result<Added, UploadError> {
        #[derive(Serialize)]
        struct Video<'a> {
            url: String,
            #[serde(flatten)]
            fields: &'a Fields,
        }

        let request = self
            .api
            .post(format!("{}/video", self.base_url))
            .json(&Video {
                url: format!("https://www.youtube.com/watch?v={video_id}"),
                fields,
            });
        self.send(request).await
    }

    /// Trying again is safe, because the source is always sent
    async fn send(&self, request: RequestBuilder) -> Result<Added, UploadError> {
        let mut attempt = 1;
        loop {
            let request = request.try_clone().expect("body is not a stream");
            let problem = match request.send().await {
                Ok(response) => {
                    let status = response.status();
                    match status {
                        StatusCode::CREATED => return Ok(Added::New),
                        StatusCode::OK => return Ok(Added::AlreadyThere),
                        _ => {}
                    }
                    let message = error_message(&response.bytes().await.unwrap_or_default());
                    let problem = format!("{status} {}", message.as_deref().unwrap_or_default());

                    if status == StatusCode::PAYLOAD_TOO_LARGE {
                        return Err(UploadError::Rejected("ist zu groß".to_owned()));
                    }
                    if matches!(
                        status,
                        StatusCode::UNSUPPORTED_MEDIA_TYPE | StatusCode::UNPROCESSABLE_ENTITY
                    ) {
                        warn!(problem, "gallery rejected item");
                        return Err(UploadError::Rejected(
                            message.unwrap_or_else(|| "wurde abgelehnt".to_owned()),
                        ));
                    }
                    if !status.is_server_error() && status != StatusCode::TOO_MANY_REQUESTS {
                        warn!(
                            problem,
                            "gallery does not work, check url and GALLERY_TOKEN"
                        );
                        return Err(UploadError::Unavailable(
                            "die Homepage lehnt mich ab, sag bitte einem Admin Bescheid".to_owned(),
                        ));
                    }
                    problem
                }
                Err(error) => error.without_url().to_string(),
            };

            warn!(problem, attempt, "gallery request failed");
            if attempt == MAX_TRIES {
                return Err(UploadError::Unavailable(
                    "die Homepage antwortet gerade nicht richtig".to_owned(),
                ));
            }
            self.wait(&mut attempt).await;
        }
    }

    async fn wait(&self, attempt: &mut u32) {
        tokio::time::sleep(self.retry_delay * 2_u32.pow(*attempt)).await;
        *attempt += 1;
    }
}

/// Error bodies are `{ error }`, `{ errors: [{ msg }] }` or empty
fn error_message(body: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct ErrorBody {
        error: Option<String>,
        #[serde(default)]
        errors: Vec<FieldError>,
    }
    #[derive(Deserialize)]
    struct FieldError {
        msg: String,
        path: Option<String>,
    }

    let body: ErrorBody = serde_json::from_slice(body).ok()?;
    body.error.or_else(|| {
        let errors: Vec<_> = body
            .errors
            .into_iter()
            .map(|error| match error.path {
                Some(path) => format!("{} ({path})", error.msg),
                None => error.msg,
            })
            .collect();
        (!errors.is_empty()).then(|| errors.join(", "))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_all_kinds_of_errors() {
        assert_eq!(
            error_message(br#"{"error":"Kein Bild"}"#).as_deref(),
            Some("Kein Bild")
        );
        assert_eq!(
            error_message(br#"{"errors":[{"type":"field","msg":"Invalid value","path":"size"}]}"#)
                .as_deref(),
            Some("Invalid value (size)")
        );
        assert_eq!(error_message(b""), None);
        assert_eq!(error_message(b"<html>"), None);
    }

    #[test]
    fn token_is_only_sent_encrypted() {
        let token = "x".repeat(32);
        let new = |url: &str, token: &str| GalleryClient::new(url, token, Duration::ZERO);

        assert!(new("https://example.org/gallery", &token).is_ok());
        assert!(new("http://localhost:3000/gallery", &token).is_ok());
        assert!(new("http://example.org/gallery", &token).is_err());
        assert!(new("https://example.org/gallery", "too short").is_err());
    }
}
