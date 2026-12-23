//! `screenshot_url`'s capture path against a real Chrome. Like `smoke_login`,
//! it needs a local Chrome/Chromium/Edge, so run it explicitly:
//!
//! ```text
//! cargo test --test smoke_screenshot -- --ignored
//! ```

use std::time::Duration;

use rustbrowser::render::{Rect, ScreenshotOptions, screenshot};
use rustbrowser::{DistillOptions, JsMode, Profile, distill};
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

const CONTROLS: &str = r#"<title>Controls</title><style>
  body { margin: 0; height: 3000px } a, button, form { position: absolute; left: 50px }
</style>
<a href="/hidden" style="top: 10px; display: none">Hidden</a>
<a href="/covered" style="top: 40px">Covered</a>
<div style="position: absolute; top: 30px; width: 400px; height: 40px; background: #ddd"></div>
<a href="/docs" style="top: 100px">Docs</a>
<a href="/files/report.pdf" style="top: 140px">Report</a>
<button style="top: 180px">Menu</button>
<form action="/search" style="top: 220px"><input name="q"><button>Go</button></form>
<a href="/bottom" style="top: 2500px">Bottom</a>"#;

#[tokio::test]
#[ignore = "requires a local Chrome; run with --ignored"]
async fn marks_name_the_visible_actions_as_observe_does() {
    let server = MockServer::start().await;
    serve(&server, "/", CONTROLS).await;
    let opts = ScreenshotOptions {
        marks: true,
        ..local()
    };
    let shot = screenshot(&server.uri(), &opts).await.unwrap();
    let marks = shot.marks.unwrap();
    let ids: Vec<_> = marks.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "link_2",
            "download_0",
            "button_0",
            "form_0.q",
            "form_0.submit"
        ]
    );
    assert_eq!((marks[0].rect.x, marks[0].rect.y), (50, 100));

    let observed = distill(
        &server.uri(),
        &DistillOptions {
            allow_local: true,
            use_cache: false,
            js_mode: JsMode::Always,
            profile: Profile::Full,
            extract_actions: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let links = observed.actions.unwrap().links;
    let docs = links.iter().find(|l| l.action_id == "link_2").unwrap();
    assert_eq!(Some(&docs.href), marks[0].href.as_ref());
}

#[tokio::test]
#[ignore = "requires a local Chrome; run with --ignored"]
async fn marks_survive_a_page_that_reacts_to_dom_changes() {
    let server = MockServer::start().await;
    let page = r#"<a href="/docs">Docs</a><script>
      new MutationObserver(() => {
        for (const e of document.querySelectorAll('[data-rb-mark]')) e.removeAttribute('data-rb-mark');
      }).observe(document, { subtree: true, attributes: true });
    </script>"#;
    serve(&server, "/", page).await;
    let opts = ScreenshotOptions {
        marks: true,
        ..local()
    };
    let shot = screenshot(&server.uri(), &opts).await.unwrap();
    assert_eq!(shot.marks.unwrap().len(), 1);
}

#[tokio::test]
#[ignore = "requires a local Chrome; run with --ignored"]
async fn marks_left_out_of_a_crowded_page_are_counted() {
    let server = MockServer::start().await;
    let links: String = (0..120)
        .map(|i| format!("<a href='/{i}'>{i}</a> "))
        .collect();
    serve(&server, "/", &links).await;
    let opts = ScreenshotOptions {
        marks: true,
        ..local()
    };
    let shot = screenshot(&server.uri(), &opts).await.unwrap();
    assert_eq!(shot.marks.unwrap().len(), 100);
    assert_eq!(shot.marks_omitted, Some(20));
}

#[tokio::test]
#[ignore = "requires a local Chrome; run with --ignored"]
async fn a_region_below_the_fold_is_enlarged() {
    let server = MockServer::start().await;
    serve(&server, "/", CONTROLS).await;
    let region = Rect {
        x: 0,
        y: 2480,
        width: 320,
        height: 100,
    };
    let opts = ScreenshotOptions {
        region: Some(region),
        marks: true,
        ..local()
    };
    let shot = screenshot(&server.uri(), &opts).await.unwrap();
    assert_eq!(shot.view, region);
    assert_eq!((shot.width, shot.height), (1280, 400));
    assert_eq!(shot.page_height, 3000);
    let marks = shot.marks.unwrap();
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].text, "Bottom");

    let opts = ScreenshotOptions {
        region: Some(Rect { y: 9000, ..region }),
        ..local()
    };
    let err = screenshot(&server.uri(), &opts).await.unwrap_err();
    assert!(err.to_string().contains("outside the page"), "{err:#}");
}
