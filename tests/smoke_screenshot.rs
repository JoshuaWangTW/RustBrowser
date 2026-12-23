//! `screenshot_url`'s capture path against a real Chrome. Like `smoke_login`,
//! it needs a local Chrome/Chromium/Edge, so run it explicitly:
//!
//! ```text
//! cargo test --test smoke_screenshot -- --ignored
//! ```

use std::time::Duration;

use rustbrowser::render::{ScreenshotOptions, screenshot};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn serve(server: &MockServer, at: &str, html: &str) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(ResponseTemplate::new(200).set_body_raw(html, "text/html"))
        .mount(server)
        .await;
}

fn local() -> ScreenshotOptions {
    ScreenshotOptions {
        allow_local: true,
        settle: Duration::from_millis(300),
        ..Default::default()
    }
}

#[tokio::test]
#[ignore = "requires a local Chrome; run with --ignored"]
async fn captures_what_scripts_paint_on_a_canvas() {
    let server = MockServer::start().await;
    serve(&server, "/blank", "<title>Blank</title><canvas></canvas>").await;
    serve(
        &server,
        "/painted",
        "<title>Painted</title><canvas width=900 height=600></canvas><script>
         setTimeout(() => {
           const c = document.querySelector('canvas').getContext('2d');
           for (let i = 0; i < 400; i++) {
             c.fillStyle = `hsl(${i * 37} 90% 50%)`;
             c.fillRect((i * 97) % 880, (i * 61) % 580, 20, 20);
           }
           document.body.dataset.ready = 1;
         }, 700);
         </script>",
    )
    .await;

    let blank = screenshot(&format!("{}/blank", server.uri()), &local())
        .await
        .unwrap();
    let opts = ScreenshotOptions {
        wait_for: Some("body[data-ready]".into()),
        width: 5000,
        ..local()
    };
    let painted = screenshot(&format!("{}/painted", server.uri()), &opts)
        .await
        .unwrap();

    assert_eq!(painted.title, "Painted");
    assert_eq!((painted.width, painted.height), (1920, 800));
    assert!(painted.jpeg_base64.starts_with("/9j/"), "not a JPEG");
    assert!(
        painted.jpeg_base64.len() > blank.jpeg_base64.len() * 3,
        "canvas content missing: {} vs blank {}",
        painted.jpeg_base64.len(),
        blank.jpeg_base64.len()
    );
}

#[tokio::test]
#[ignore = "requires a local Chrome; run with --ignored"]
async fn a_page_that_moves_to_a_blocked_address_is_not_captured() {
    let server = MockServer::start().await;
    serve(
        &server,
        "/hop",
        "<script>location = 'http://169.254.169.254/latest/meta-data/'</script>",
    )
    .await;
    let opts = ScreenshotOptions {
        settle: Duration::from_secs(2),
        ..local()
    };
    let err = screenshot(&format!("{}/hop", server.uri()), &opts)
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("not allowed"), "{err:#}");
}
