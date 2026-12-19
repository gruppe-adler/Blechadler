//! Tests the client against a fake homepage

use std::time::Duration;

use blechadler::gallery::{Added, Fields, GalleryClient, Size, UploadError};
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_bytes, body_json, header, method, path, query_param, query_param_is_missing},
};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn client(server: &MockServer) -> GalleryClient {
    GalleryClient::new(
        &format!("{}/gallery", server.uri()),
        TOKEN,
        Duration::from_millis(1),
    )
    .unwrap()
}

fn fields() -> Fields {
    Fields {
        source: "discord:1".into(),
        title: "Über & drüber".into(),
        author: String::new(),
        size: Size::Full,
        created_at: "2026-12-19T12:00:00.000000+00:00".into(),
    }
}

async fn add_image(server: &MockServer) -> Result<Added, UploadError> {
    client(server)
        .add_image(b"image".as_slice().into(), "image/png", &fields())
        .await
}

#[tokio::test]
async fn sends_image_as_raw_body_and_fields_in_the_query() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/gallery/image"))
        .and(header("Authorization", format!("Bearer {TOKEN}")))
        .and(header("Content-Type", "image/png"))
        .and(query_param("source", "discord:1"))
        .and(query_param("title", "Über & drüber"))
        .and(query_param("size", "full"))
        .and(query_param("createdAt", "2026-12-19T12:00:00.000000+00:00"))
        .and(query_param_is_missing("author"))
        .and(body_bytes(b"image"))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&server)
        .await;

    assert_eq!(add_image(&server).await, Ok(Added::New));
}

#[tokio::test]
async fn sends_video_as_json() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/gallery/video"))
        .and(header("Authorization", format!("Bearer {TOKEN}")))
        .and(body_json(json!({
            "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "source": "discord:1",
            "title": "Über & drüber",
            "size": "full",
            "createdAt": "2026-12-19T12:00:00.000000+00:00",
        })))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let result = client(&server).add_video("dQw4w9WgXcQ", &fields()).await;
    assert_eq!(result, Ok(Added::AlreadyThere));
}

#[tokio::test]
async fn tries_again_after_server_errors() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(502))
        .up_to_n_times(2)
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&server)
        .await;

    assert_eq!(add_image(&server).await, Ok(Added::New));
}

#[tokio::test]
async fn gives_up_after_four_tries() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(4)
        .mount(&server)
        .await;

    assert!(matches!(
        add_image(&server).await,
        Err(UploadError::Unavailable(_))
    ));
}

#[tokio::test]
async fn does_not_repeat_rejected_requests() {
    for (status, body, is_unavailable) in [
        (401, json!({}), true),
        (404, json!({}), true),
        (302, json!({}), true),
        (413, json!({}), false),
        (415, json!({ "error": "Kein Bild" }), false),
        (
            422,
            json!({ "errors": [{ "msg": "Invalid value" }] }),
            false,
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;

        let error = add_image(&server).await.unwrap_err();
        assert_eq!(
            matches!(error, UploadError::Unavailable(_)),
            is_unavailable,
            "{status}: {error}"
        );
    }
}

#[tokio::test]
async fn token_is_not_sent_to_discord() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"image"))
        .mount(&server)
        .await;

    let data = client(&server)
        .download(&format!("{}/image.png", server.uri()))
        .await
        .unwrap();

    assert_eq!(data, b"image".as_slice());
    let requests = server.received_requests().await.unwrap();
    assert!(!requests[0].headers.contains_key("Authorization"));
}

#[tokio::test]
async fn expired_attachment_is_rejected() {
    let server = MockServer::start().await; // answers with 404
    let result = client(&server).download(&server.uri()).await;

    assert!(matches!(result, Err(UploadError::Rejected(_))));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}
