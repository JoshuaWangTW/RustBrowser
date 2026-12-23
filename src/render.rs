//! Optional headless rendering via the system browser's `--dump-dom`.
//!
//! Zero compile-time dependency on a browser engine: when a page looks like an
//! unrendered single-page app, we shell out to the user's existing Chrome (or
//! Edge — both are Chromium), let it run the JS, and capture the rendered DOM.
//! The lean HTTP path stays the default; this is strictly a fallback.

#[cfg(feature = "js")]
use std::path::Path;
#[cfg(feature = "js")]
use std::process::Stdio;
#[cfg(feature = "js")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
#[cfg(feature = "js")]
use std::time::Instant;

#[cfg(feature = "js")]
use anyhow::Context;
use anyhow::{Result, bail};
#[cfg(feature = "js")]
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
#[cfg(feature = "js")]
use serde_json::{Value, json};
#[cfg(feature = "js")]
use tokio::net::TcpStream;
#[cfg(feature = "js")]
use tokio::process::{Child, Command};
#[cfg(feature = "js")]
use tokio::time::timeout;
#[cfg(feature = "js")]
use tokio_tungstenite::tungstenite::Message;
#[cfg(feature = "js")]
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

#[cfg(feature = "js")]
use crate::actions::{ActionLimits, MARK_ATTR, extract_actions};
#[cfg(feature = "js")]
use crate::fetch::validate_cached_url;
#[cfg(feature = "js")]
use crate::proxy::ScreeningProxy;

/// Below this many characters of extracted text, an Auto-mode page is a
/// candidate for headless re-rendering (if it also looks like a JS app).
pub const JS_TEXT_THRESHOLD: usize = 200;

/// Hard cap on the rendered DOM we retain. Headless rendering of a hostile (or
/// merely enormous) page could otherwise return an unbounded amount of HTML and
/// blow up memory/tokens. 16 MiB is generous for real content.
pub const MAX_RENDER_BYTES: usize = 16 * 1024 * 1024;

/// Heuristic: does this HTML look like a client-rendered app whose real content
/// only appears after JavaScript runs?
pub fn looks_like_js_app(html: &str) -> bool {
    const MARKERS: &[&str] = &[
        "__NEXT_DATA__",
        "id=\"__next\"",
        "id=\"root\"",
        "id=\"app\"",
        "data-reactroot",
        "ng-app",
        "<app-root",
        "data-server-rendered",
        "window.__NUXT__",
    ];
    if MARKERS.iter().any(|m| html.contains(m)) {
        return true;
    }
    // No explicit framework marker, but a script-heavy page is a good bet for
    // client-side rendering — especially combined (by the caller) with very
    // little extracted body text.
    html.matches("<script").count() >= 2
}

/// Locate a Chrome/Chromium/Edge executable, honouring `RUSTBROWSER_CHROME`.
#[cfg(feature = "js")]
fn find_chrome() -> Option<String> {
    if let Ok(p) = std::env::var("RUSTBROWSER_CHROME")
        && !p.is_empty()
        && Path::new(&p).exists()
    {
        return Some(p);
    }
    const CANDIDATES: &[&str] = &[
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files\Chromium\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    ];
    CANDIDATES
        .iter()
        .find(|c| Path::new(c).exists())
        .map(|c| c.to_string())
}

/// Parse a truthy environment-flag value (`1`/`true`/`yes`/anything non-empty
/// that isn't `0`/`false`).
#[cfg(feature = "js")]
fn is_truthy_flag(v: &str) -> bool {
    let v = v.trim();
    !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false")
}

/// Whether to pass Chrome `--no-sandbox`. The sandbox is a primary defense when
/// rendering untrusted web pages, so it stays ENABLED by default. Users in
/// containers or running as root (where Chrome's sandbox can't initialize) can
/// opt out by setting `RUSTBROWSER_NO_SANDBOX=1`.
#[cfg(feature = "js")]
fn no_sandbox_requested() -> bool {
    std::env::var("RUSTBROWSER_NO_SANDBOX")
        .map(|v| is_truthy_flag(&v))
        .unwrap_or(false)
}

/// Headless flags shared by both render paths. Keeps the sandbox on unless
/// explicitly opted out via `no_sandbox_requested`.
#[cfg(feature = "js")]
fn base_headless_args() -> Vec<String> {
    let mut args: Vec<String> = vec![
        "--headless=new".into(),
        "--disable-gpu".into(),
        "--disable-dev-shm-usage".into(),
    ];
    if no_sandbox_requested() {
        args.push("--no-sandbox".into());
    }
    args
}

/// Chrome renders its own page when a navigation fails or is refused. That is
/// not the site's content and must not replace the HTTP snapshot.
#[cfg(feature = "js")]
fn reject_error_page(html: String) -> Result<String> {
    if html.contains("id=\"main-frame-error\"") && html.contains("class=\"neterror\"") {
        bail!("headless browser could not load the page");
    }
    Ok(html)
}

/// Truncate a rendered DOM string to `MAX_RENDER_BYTES`, respecting char
/// boundaries so the result stays valid UTF-8.
#[cfg(feature = "js")]
fn cap_dom(mut html: String) -> String {
    if html.len() > MAX_RENDER_BYTES {
        let mut end = MAX_RENDER_BYTES;
        while end > 0 && !html.is_char_boundary(end) {
            end -= 1;
        }
        html.truncate(end);
    }
    html
}

/// Read up to `max` bytes from `reader`, stopping the moment the cap is reached
/// rather than buffering the entire stream first. This is what makes the render
/// cap a real memory bound: a hostile page that emits gigabytes of DOM costs us
/// at most ~`max` bytes before we stop reading and tear the browser down.
#[cfg(feature = "js")]
async fn read_capped<R>(reader: &mut R, max: usize) -> std::io::Result<Vec<u8>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    while buf.len() < max {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            break; // EOF
        }
        let take = n.min(max - buf.len());
        buf.extend_from_slice(&chunk[..take]);
        if take < n {
            break; // hit the cap mid-chunk
        }
    }
    Ok(buf)
}

#[cfg(feature = "js")]
fn cdp_byte_capped_outer_html_expr(max: usize) -> String {
    format!(
        r#"(() => {{
const html = document.documentElement.outerHTML;
const encoder = new TextEncoder();
const bytes = encoder.encode(html);
const capped = bytes.length > {max} ? bytes.slice(0, {max}) : bytes;
return new TextDecoder("utf-8", {{ fatal: false }}).decode(capped);
}})()"#
    )
}

/// Render `url` with a headless browser and return the post-JavaScript DOM.
///
/// `wait` doubles as the virtual-time budget — how long to let JS run. Local
/// targets are refused; use [`render_html_with`] to opt in.
pub async fn render_html(url: &str, wait: Duration) -> Result<String> {
    render_html_with(url, wait, false).await
}

/// [`render_html`], with `allow_local` freeing loopback for the page and
/// everything it loads. Chrome's traffic goes through [`crate::proxy`].
#[cfg(feature = "js")]
pub async fn render_html_with(url: &str, wait: Duration, allow_local: bool) -> Result<String> {
    let chrome = find_chrome()
        .context("no Chrome/Chromium/Edge found; set RUSTBROWSER_CHROME to its full path")?;

    let budget = wait.as_millis().max(1000).to_string();
    let proxy = ScreeningProxy::start(allow_local).await?;
    let mut args = screened_args(proxy.addr());
    args.push(format!("--virtual-time-budget={budget}"));
    args.push("--dump-dom".into());
    args.push(url.to_string());

    let mut child = Command::new(&chrome)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("launching headless browser")?;

    let mut stdout = child
        .stdout
        .take()
        .context("capturing headless browser stdout")?;

    // Stream the DOM with a hard cap instead of buffering all of stdout: this is
    // what actually bounds memory. The whole read is bounded by the timeout.
    let bytes = timeout(
        wait + Duration::from_secs(15),
        read_capped(&mut stdout, MAX_RENDER_BYTES),
    )
    .await
    .context("headless render timed out")?
    .context("reading headless DOM")?;

    let hit_cap = bytes.len() == MAX_RENDER_BYTES;
    if hit_cap {
        // We intentionally stop reading once the cap is reached; kill Chrome so
        // it cannot keep writing a huge DOM into the pipe.
        let _ = child.kill().await;
    } else {
        let status = child.wait().await.context("waiting for headless browser")?;
        if !status.success() {
            bail!("headless browser exited unsuccessfully");
        }
    }

    let html = String::from_utf8_lossy(&bytes).into_owned();
    if html.trim().is_empty() {
        bail!("headless render produced an empty DOM");
    }
    reject_error_page(html)
}

/// Stub used when built without the `js` feature.
#[cfg(not(feature = "js"))]
pub async fn render_html_with(_url: &str, _wait: Duration, _allow_local: bool) -> Result<String> {
    bail!("headless rendering requires the 'js' feature")
}

/// Options for [`render_html_cdp_with`]: which selector (if any) to wait for
/// before capturing the DOM, and which cookies (if any) to inject into the
/// isolated render profile before navigating.
#[derive(Debug, Default)]
pub struct CdpRender<'a> {
    /// CSS selector to wait for before capturing the DOM. `None` waits for
    /// `document.readyState === "complete"` instead.
    pub wait_for: Option<&'a str>,
    /// `Cookie:`-header-style `name=value; name2=value2` pairs to inject into
    /// the isolated render profile before navigating. Only sent to the exact
    /// `url` being rendered — never a whole jar, never logged.
    pub cookies: Option<&'a str>,
    /// Permit loopback targets, for the page and everything it loads.
    pub allow_local: bool,
}

#[cfg(feature = "js")]
type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Removes the Chrome `--user-data-dir` temp directory on drop, so cleanup
/// still runs if `render_html_cdp`'s future is cancelled or panics before
/// reaching its normal teardown path (a plain end-of-function cleanup call
/// would miss both cases). Retries a few times on Windows, where an
/// about-to-exit Chrome process can transiently hold the directory (or a
/// cookie file inside it) locked — leaving injected cookies on disk would be
/// a security regression, so we don't give up after one attempt.
#[cfg(feature = "js")]
struct TempDirGuard(std::path::PathBuf);

#[cfg(feature = "js")]
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if !self.0.exists() {
            return;
        }
        for attempt in 0..3 {
            match std::fs::remove_dir_all(&self.0) {
                Ok(()) => return,
                Err(_) if attempt < 2 => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => eprintln!(
                    "rustbrowser: could not remove render temp profile {} after 3 attempts: {e}",
                    self.0.display()
                ),
            }
        }
    }
}

/// Render `url` over the Chrome DevTools Protocol, waiting until `wait_for` (a
/// CSS selector) appears in the DOM before capturing it. If the selector never
/// shows up within `budget`, we capture whatever is present. Heavier than
/// `--dump-dom`, but lets you wait for content that loads asynchronously.
///
/// Thin wrapper over [`render_html_cdp_with`] for callers that only need the
/// selector-wait behaviour (no cookie injection).
#[cfg(feature = "js")]
pub async fn render_html_cdp(url: &str, wait_for: &str, budget: Duration) -> Result<String> {
    render_html_cdp_with(
        url,
        budget,
        CdpRender {
            wait_for: Some(wait_for),
            ..Default::default()
        },
    )
    .await
}

/// Stub used when built without the `js` feature.
#[cfg(not(feature = "js"))]
pub async fn render_html_cdp(_url: &str, _wait_for: &str, _budget: Duration) -> Result<String> {
    bail!("headless rendering requires the 'js' feature")
}

/// Render `url` over the Chrome DevTools Protocol with the given [`CdpRender`]
/// options: an optional selector to wait for, and optional cookies to inject
/// into an isolated, single-use Chrome profile before navigating (see
/// `SECURITY.md`). The profile is deleted and its cookies cleared on the way
/// out, whether or not cookies were injected.
#[cfg(feature = "js")]
pub async fn render_html_cdp_with(url: &str, budget: Duration, r: CdpRender<'_>) -> Result<String> {
    let proxy = ScreeningProxy::start(r.allow_local).await?;
    let mut chrome = CdpChrome::launch(screened_args(proxy.addr()))?;

    // Bound the whole session so a Chrome that connects but never responds
    // can't hang this future forever. The +15s margin mirrors render_html's
    // `wait + 15s` timeout convention. A failure here is non-fatal: the
    // caller falls back to the plain HTTP snapshot.
    let outcome = match timeout(
        budget + Duration::from_secs(15),
        cdp_session(url, r.wait_for, r.cookies, budget, &chrome.user_dir.0),
    )
    .await
    {
        Ok(r) => r,
        Err(_) => Err(anyhow::anyhow!("CDP render timed out")),
    };
    // Always tear the browser down; `kill_on_drop` is the backstop if this
    // future itself gets cancelled before reaching this line.
    let _ = chrome.child.kill().await;
    outcome
}

/// A new, empty profile directory. The guard removes it even on early return,
/// cancellation, or panic.
#[cfg(feature = "js")]
fn new_profile_dir() -> Result<TempDirGuard> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    // The clock alone repeats when renders start together; the counter does not.
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let uniq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("rustbrowser-cdp-{}-{uniq}-{n}", std::process::id()));
    std::fs::create_dir(&dir).context("creating the browser profile directory")?;
    Ok(TempDirGuard(dir))
}

/// A headless Chrome with a DevTools port and a single-use profile. Fields drop
/// in order: the process is killed before its profile directory is removed.
#[cfg(feature = "js")]
struct CdpChrome {
    child: Child,
    user_dir: TempDirGuard,
}

#[cfg(feature = "js")]
impl CdpChrome {
    fn launch(mut args: Vec<String>) -> Result<Self> {
        let chrome = find_chrome()
            .context("no Chrome/Chromium/Edge found; set RUSTBROWSER_CHROME to its full path")?;

        let user_dir = new_profile_dir()?;

        args.push("--remote-debugging-port=0".into());
        args.push(format!("--user-data-dir={}", user_dir.0.display()));
        args.push("about:blank".into());

        let child = Command::new(&chrome)
            .args(&args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("launching headless Chrome for CDP")?;
        Ok(Self { child, user_dir })
    }
}

/// Stub used when built without the `js` feature.
#[cfg(not(feature = "js"))]
pub async fn render_html_cdp_with(
    _url: &str,
    _budget: Duration,
    _r: CdpRender<'_>,
) -> Result<String> {
    bail!("headless rendering requires the 'js' feature")
}

/// The JS expression used to decide whether the page is ready to capture:
/// wait for `wait_for` (a CSS selector) if given, otherwise fall back to
/// `document.readyState === "complete"` rather than probing for an empty
/// selector.
#[cfg(feature = "js")]
fn cdp_ready_probe(wait_for: Option<&str>) -> String {
    match wait_for {
        Some(sel) => {
            let selector_json = serde_json::to_string(sel).unwrap_or_else(|_| "\"\"".into());
            format!("!!document.querySelector({selector_json})")
        }
        None => "document.readyState === \"complete\"".to_string(),
    }
}

/// Parse a `Cookie:`-header-style string (`name=value; name2=value2`) into
/// `(name, value)` pairs, skipping malformed or empty segments.
#[cfg(feature = "js")]
fn parse_cookie_pairs(s: &str) -> Vec<(String, String)> {
    s.split(';')
        .filter_map(|part| {
            let part = part.trim();
            if part.is_empty() {
                return None;
            }
            let (name, value) = part.split_once('=')?;
            let (name, value) = (name.trim(), value.trim());
            (!name.is_empty()).then(|| (name.to_string(), value.to_string()))
        })
        .collect()
}

#[cfg(feature = "js")]
async fn cdp_session(
    url: &str,
    wait_for: Option<&str>,
    cookies: Option<&str>,
    budget: Duration,
    user_dir: &Path,
) -> Result<String> {
    let mut ws = cdp_connect(user_dir).await?;

    let mut id = 1u64;
    cdp_call(&mut ws, id, "Page.enable", json!({})).await?;
    id += 1;

    // Cookies are injected before navigation so they're present on the very
    // first request. `url` scopes each `Network.setCookie` call so Chrome
    // derives the right domain/path — only the URL being rendered ever sees
    // them, never a whole jar. Never logged: values only ever cross this
    // local CDP WebSocket.
    let cookie_pairs = cookies.map(parse_cookie_pairs).unwrap_or_default();
    if !cookie_pairs.is_empty() {
        cdp_call(&mut ws, id, "Network.enable", json!({})).await?;
        id += 1;
        for (name, value) in &cookie_pairs {
            cdp_call(
                &mut ws,
                id,
                "Network.setCookie",
                json!({ "name": name, "value": value, "url": url }),
            )
            .await?;
            id += 1;
        }
    }

    cdp_call(&mut ws, id, "Page.navigate", json!({ "url": url })).await?;
    id += 1;

    cdp_wait_ready(&mut ws, &mut id, wait_for, budget).await?;

    // Cap by UTF-8 bytes in the browser so the CDP payload itself is bounded.
    // `cap_dom` remains a byte-level backstop after JSON decoding.
    let expr = cdp_byte_capped_outer_html_expr(MAX_RENDER_BYTES);
    let dom = cdp_eval(&mut ws, id, &expr).await?;
    id += 1;

    // Teardown: clear any cookies we injected before the process (and its
    // temp profile directory, via TempDirGuard) go away.
    if !cookie_pairs.is_empty() {
        let _ = cdp_call(&mut ws, id, "Network.clearBrowserCookies", json!({})).await;
    }

    dom.as_str()
        .map(str::to_string)
        .map(cap_dom)
        .filter(|s| !s.trim().is_empty())
        .context("CDP render produced an empty DOM")
        .and_then(reject_error_page)
}

#[cfg(feature = "js")]
async fn cdp_connect(user_dir: &Path) -> Result<Ws> {
    let port = read_devtools_port(user_dir, Duration::from_secs(15)).await?;
    let ws_url = page_ws_url(port).await?;
    let (ws, _) = connect_async(&ws_url)
        .await
        .context("connecting to Chrome DevTools")?;
    Ok(ws)
}

/// Poll until the page is ready (see [`cdp_ready_probe`]). Running out of
/// `budget` is not an error: the caller captures whatever is there.
#[cfg(feature = "js")]
async fn cdp_wait_ready(
    ws: &mut Ws,
    id: &mut u64,
    wait_for: Option<&str>,
    budget: Duration,
) -> Result<()> {
    let probe = cdp_ready_probe(wait_for);
    let deadline = Instant::now() + budget;
    loop {
        let ready = cdp_eval(ws, *id, &probe).await?.as_bool() == Some(true);
        *id += 1;
        if ready || Instant::now() >= deadline {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Options for [`screenshot`]. Out-of-range values are clamped.
#[derive(Debug, Clone)]
pub struct ScreenshotOptions {
    /// Viewport size in CSS pixels (320–1920 × 240–2000).
    pub width: u32,
    pub height: u32,
    /// How long to wait for the page to load (1–60s).
    pub timeout: Duration,
    /// Extra real time after load, for animations and WebGL (at most 15s).
    pub settle: Duration,
    /// Wait for this CSS selector instead of the `load` event.
    pub wait_for: Option<String>,
    /// Permit loopback targets, for the page and everything it loads.
    pub allow_local: bool,
    /// Capture this part of the page, enlarged up to 4x, instead of the
    /// viewport. It may lie below the fold.
    pub region: Option<Rect>,
    /// Draw a labelled box on each visible action and list them in
    /// [`Screenshot::marks`].
    pub marks: bool,
}

/// A rectangle in CSS pixels, measured from the top left of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "mcp", derive(schemars::JsonSchema))]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// One labelled box on a screenshot.
#[derive(Debug, Clone, Serialize)]
pub struct Mark {
    /// `observe_url`'s id for the action; a form field is `form_N.<name>`.
    pub id: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub href: Option<String>,
    #[serde(rename = "box")]
    pub rect: Rect,
}

impl Default for ScreenshotOptions {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 800,
            timeout: Duration::from_secs(20),
            settle: Duration::from_secs(1),
            wait_for: None,
            allow_local: false,
            region: None,
            marks: false,
        }
    }
}

/// One captured image.
#[derive(Debug, Clone, Serialize)]
pub struct Screenshot {
    pub final_url: String,
    pub title: String,
    /// Image size in pixels.
    pub width: u32,
    pub height: u32,
    /// The part of the page the image shows.
    pub view: Rect,
    pub page_width: u32,
    pub page_height: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marks: Option<Vec<Mark>>,
    /// Visible actions left unlabelled because the page has more than 100.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marks_omitted: Option<usize>,
    /// The JPEG, base64-encoded as Chrome returns it and MCP expects it.
    #[serde(skip)]
    pub jpeg_base64: String,
}

/// Capture what `url` looks like in a fresh, cookie-less headless Chrome. All of
/// Chrome's traffic goes through [`crate::proxy`], so neither the page nor
/// anything it embeds can reach an address RB itself would refuse.
#[cfg(feature = "js")]
pub async fn screenshot(url: &str, opts: &ScreenshotOptions) -> Result<Screenshot> {
    validate_cached_url(url, opts.allow_local)?;
    capture(url, opts).await
}

/// Stub used when built without the `js` feature.
#[cfg(not(feature = "js"))]
pub async fn screenshot(_url: &str, _opts: &ScreenshotOptions) -> Result<Screenshot> {
    bail!("screenshots require the 'js' feature")
}

#[cfg(feature = "js")]
async fn capture(url: &str, opts: &ScreenshotOptions) -> Result<Screenshot> {
    let opts = ScreenshotOptions {
        width: opts.width.clamp(320, 1920),
        height: opts.height.clamp(240, 2000),
        timeout: opts
            .timeout
            .clamp(Duration::from_secs(1), Duration::from_secs(60)),
        settle: opts.settle.min(Duration::from_secs(15)),
        ..opts.clone()
    };
    let proxy = ScreeningProxy::start(opts.allow_local).await?;
    let mut chrome = CdpChrome::launch(screenshot_args(proxy.addr()))?;
    let outcome = timeout(
        opts.timeout + opts.settle + Duration::from_secs(15),
        screenshot_session(url, &opts, &chrome.user_dir.0),
    )
    .await;
    let _ = chrome.child.kill().await;
    outcome.context("screenshot timed out")?
}

#[cfg(feature = "js")]
fn screenshot_args(proxy: std::net::SocketAddr) -> Vec<String> {
    let mut args = screened_args(proxy);
    // WebGL needs the GPU; without it a 3D page captures as an empty canvas.
    args.retain(|a| a != "--disable-gpu");
    args
}

/// Flags for every headless launch: the shared ones, plus routing all of
/// Chrome's traffic through the screening proxy.
#[cfg(feature = "js")]
fn screened_args(proxy: std::net::SocketAddr) -> Vec<String> {
    let mut args = base_headless_args();
    args.push(format!("--proxy-server=http://{proxy}"));
    // Chrome skips the proxy for loopback unless told not to.
    args.push("--proxy-bypass-list=<-loopback>".into());
    args.push("--force-webrtc-ip-handling-policy=disable_non_proxied_udp".into());
    args
}

#[cfg(feature = "js")]
async fn screenshot_session(
    url: &str,
    opts: &ScreenshotOptions,
    user_dir: &Path,
) -> Result<Screenshot> {
    let mut ws = cdp_connect(user_dir).await?;
    let metrics = json!({
        "width": opts.width, "height": opts.height, "deviceScaleFactor": 1, "mobile": false
    });
    cdp_call(&mut ws, 1, "Emulation.setDeviceMetricsOverride", metrics).await?;
    let nav = cdp_call(&mut ws, 2, "Page.navigate", json!({ "url": url })).await?;
    if let Some(error) = nav.get("errorText").and_then(Value::as_str) {
        bail!("page could not be loaded: {error}");
    }

    let mut id = 3;
    cdp_wait_ready(&mut ws, &mut id, opts.wait_for.as_deref(), opts.timeout).await?;
    tokio::time::sleep(opts.settle).await;

    let page: PageInfo = serde_json::from_value(cdp_eval(&mut ws, id, PAGE_INFO_JS).await?)
        .context("reading the page size")?;
    id += 1;
    let final_url = page.url;
    validate_cached_url(&final_url, opts.allow_local)
        .context("page navigated to a URL that is not allowed or failed to load")?;

    let mut capture = json!({ "format": "jpeg", "quality": 70 });
    let (view, scale) = match opts.region {
        Some(region) => {
            let (view, scale) = fit_region(region, page.width, page.height, opts.width)?;
            capture["captureBeyondViewport"] = true.into();
            capture["clip"] = json!({
                "x": view.x, "y": view.y, "width": view.width, "height": view.height,
                "scale": scale
            });
            (view, scale)
        }
        None => {
            let view = Rect {
                x: page.scroll_x,
                y: page.scroll_y,
                width: opts.width,
                height: opts.height,
            };
            (view, 1.0)
        }
    };
    let (marks, omitted) = if opts.marks {
        let (marks, omitted) = draw_marks(&mut ws, &mut id, &final_url, view, scale).await?;
        (Some(marks), omitted)
    } else {
        (None, 0)
    };

    let shot = cdp_call(&mut ws, id, "Page.captureScreenshot", capture).await?;
    let jpeg_base64 = shot
        .get("data")
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty())
        .context("Chrome returned no image")?
        .to_string();
    Ok(Screenshot {
        final_url,
        title: page.title,
        width: (f64::from(view.width) * scale).round() as u32,
        height: (f64::from(view.height) * scale).round() as u32,
        view,
        page_width: page.width,
        page_height: page.height,
        marks,
        marks_omitted: (omitted > 0).then_some(omitted),
        jpeg_base64,
    })
}

#[cfg(feature = "js")]
#[derive(Deserialize)]
struct PageInfo {
    url: String,
    title: String,
    width: u32,
    height: u32,
    scroll_x: u32,
    scroll_y: u32,
}

#[cfg(feature = "js")]
const PAGE_INFO_JS: &str = "(() => {
  const d = document.documentElement, b = document.body;
  const n = v => Math.max(0, Math.round(v)) || 0;
  return {
    url: location.href, title: document.title.slice(0, 300),
    width: n(Math.max(d.scrollWidth, b?.scrollWidth ?? 0)),
    height: n(Math.max(d.scrollHeight, b?.scrollHeight ?? 0)),
    scroll_x: n(scrollX), scroll_y: n(scrollY),
  };
})()";

/// Cut `region` to the page and pick the scale that fills `target_width`, within
/// 4x and an image height of 2000.
#[cfg(feature = "js")]
fn fit_region(region: Rect, page_w: u32, page_h: u32, target_width: u32) -> Result<(Rect, f64)> {
    let view = Rect {
        width: region.width.min(page_w.saturating_sub(region.x)),
        height: region.height.min(page_h.saturating_sub(region.y)),
        ..region
    };
    if view.width == 0 || view.height == 0 {
        bail!("region is empty or outside the page, which is {page_w}x{page_h}");
    }
    let scale = (f64::from(target_width) / f64::from(view.width))
        .min(2000.0 / f64::from(view.height))
        .min(4.0);
    Ok((view, scale))
}

/// More boxes than this make the image unreadable and the list expensive.
#[cfg(feature = "js")]
const MAX_MARKS: usize = 100;

/// Actions of one kind read from the page; bounds memory on a hostile page.
#[cfg(feature = "js")]
const MAX_SCANNED: usize = 5000;

/// Label the actions visible in `view`. Returns them and how many were left out
/// by [`MAX_MARKS`]. Ids come from the same
/// extractor as `observe_url`, run on the live DOM.
#[cfg(feature = "js")]
async fn draw_marks(
    ws: &mut Ws,
    id: &mut u64,
    page_url: &str,
    view: Rect,
    scale: f64,
) -> Result<(Vec<Mark>, usize)> {
    // One evaluation, so page scripts cannot change the DOM between tag and read.
    let tag_and_read = format!(
        "[({TAG_VISIBLE_JS})({}, {MARK_ATTR:?}), {}]",
        json!(view),
        cdp_byte_capped_outer_html_expr(MAX_RENDER_BYTES)
    );
    let (boxes, html): (Vec<Rect>, String) =
        serde_json::from_value(cdp_eval(ws, *id, &tag_and_read).await?)
            .context("locating the page's actions")?;
    *id += 1;

    let actions = extract_actions(&html, page_url, ActionLimits::uniform(MAX_SCANNED));
    let mut marks: Vec<Mark> = actions
        .marked()
        .into_iter()
        .filter_map(|a| {
            Some(Mark {
                rect: *boxes.get(a.mark as usize)?,
                id: a.action_id,
                text: a.text,
                href: a.href,
            })
        })
        .collect();
    marks.sort_by_key(|m| (m.rect.y, m.rect.x));
    let omitted = marks.len().saturating_sub(MAX_MARKS);
    marks.truncate(MAX_MARKS);

    cdp_eval(ws, *id, &format!("({DRAW_JS})({}, {scale})", json!(marks))).await?;
    *id += 1;
    Ok((marks, omitted))
}

/// Tag each visible, uncovered control in `view` with its index in the returned
/// list of boxes.
#[cfg(feature = "js")]
const TAG_VISIBLE_JS: &str = "(view, attr) => {
  document.querySelectorAll(`[${attr}]`).forEach(e => e.removeAttribute(attr));
  const boxes = [];
  for (const e of document.querySelectorAll('a[href],button,input,select,textarea')) {
    const r = e.getBoundingClientRect();
    if (r.width < 2 || r.height < 2) continue;
    if (!e.checkVisibility({ opacityProperty: true, visibilityProperty: true })) continue;
    const x = Math.round(r.left + scrollX), y = Math.round(r.top + scrollY);
    if (x < 0 || y < 0 || x >= view.x + view.width || y >= view.y + view.height) continue;
    if (x + r.width <= view.x || y + r.height <= view.y) continue;
    const top = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
    if (top && !e.contains(top) && !top.contains(e)) continue;
    e.setAttribute(attr, boxes.length);
    boxes.push({ x, y, width: Math.round(r.width), height: Math.round(r.height) });
  }
  return boxes;
}";

/// Sizes are divided by the scale so labels look the same in an enlarged region.
#[cfg(feature = "js")]
const DRAW_JS: &str = "(marks, scale) => {
  const px = v => v / scale + 'px';
  const colors = { link: '#c2185b', button: '#1565c0', form: '#2e7d32', download: '#e65100' };
  const add = (parent, style, text) => {
    const e = document.createElement('div');
    e.style.all = 'initial';
    Object.assign(e.style, { position: 'absolute', boxSizing: 'border-box' }, style);
    if (text) e.textContent = text;
    return parent.appendChild(e);
  };
  const layer = add(document.documentElement,
    { left: 0, top: 0, zIndex: 2147483647, pointerEvents: 'none' });
  // A positioned <html> would shift the layer; put it back at the page origin.
  const at = layer.getBoundingClientRect();
  layer.style.left = -(at.left + scrollX) + 'px';
  layer.style.top = -(at.top + scrollY) + 'px';
  for (const { id, box: b } of marks) {
    const color = colors[id.split('_')[0]];
    add(layer, { left: b.x + 'px', top: b.y + 'px', width: b.width + 'px',
      height: b.height + 'px', border: `${px(1.5)} solid ${color}` });
    add(layer, { left: b.x + 'px', top: Math.max(0, b.y - 11 / scale) + 'px',
      background: color, color: '#fff', font: `bold ${px(9)}/${px(11)} Arial, sans-serif`,
      padding: `0 ${px(2)}`, whiteSpace: 'nowrap' }, id);
  }
}";

/// Send one CDP request and return the `result` of the matching-id response.
#[cfg(feature = "js")]
async fn cdp_call(ws: &mut Ws, id: u64, method: &str, params: Value) -> Result<Value> {
    let req = json!({ "id": id, "method": method, "params": params });
    ws.send(Message::Text(req.to_string().into()))
        .await
        .context("sending CDP request")?;
    while let Some(msg) = ws.next().await {
        if let Message::Text(text) = msg.context("CDP stream error")? {
            let v: Value = serde_json::from_str(&text).context("parsing CDP message")?;
            if v.get("id").and_then(Value::as_u64) == Some(id) {
                return Ok(v.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }
    bail!("CDP connection closed before response")
}

/// `Runtime.evaluate`, returning the JS value (by value).
#[cfg(feature = "js")]
async fn cdp_eval(ws: &mut Ws, id: u64, expr: &str) -> Result<Value> {
    let r = cdp_call(
        ws,
        id,
        "Runtime.evaluate",
        json!({ "expression": expr, "returnByValue": true }),
    )
    .await?;
    Ok(r.pointer("/result/value").cloned().unwrap_or(Value::Null))
}

/// Read the port Chrome wrote to `DevToolsActivePort` in its user-data dir.
#[cfg(feature = "js")]
async fn read_devtools_port(user_dir: &Path, wait: Duration) -> Result<u16> {
    let path = user_dir.join("DevToolsActivePort");
    let deadline = Instant::now() + wait;
    loop {
        if let Ok(content) = std::fs::read_to_string(&path)
            && let Some(line) = content.lines().next()
            && let Ok(port) = line.trim().parse::<u16>()
        {
            return Ok(port);
        }
        if Instant::now() >= deadline {
            bail!("Chrome did not expose a debugging port in time");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Ask Chrome's HTTP endpoint for the first page target's WebSocket URL.
#[cfg(feature = "js")]
async fn page_ws_url(port: u16) -> Result<String> {
    let url = format!("http://127.0.0.1:{port}/json/list");
    let body = reqwest::get(&url)
        .await
        .context("querying CDP targets")?
        .text()
        .await
        .context("reading CDP targets")?;
    let targets: Vec<Value> = serde_json::from_str(&body).context("parsing CDP targets")?;
    targets
        .iter()
        .find(|t| t.get("type").and_then(Value::as_str) == Some("page"))
        .and_then(|t| t.get("webSocketDebuggerUrl").and_then(Value::as_str))
        .map(str::to_string)
        .context("no CDP page target found")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_spa_markers() {
        assert!(looks_like_js_app(r#"<div id="root"></div>"#));
        assert!(looks_like_js_app(r#"<script>window.__NUXT__={}</script>"#));
        assert!(looks_like_js_app(r#"<app-root></app-root>"#));
    }

    #[test]
    fn plain_article_is_not_a_js_app() {
        let html = "<html><body><article><h1>Title</h1><p>Real content here.</p>\
                    </article></body></html>";
        assert!(!looks_like_js_app(html));
    }

    #[test]
    fn script_heavy_page_is_flagged() {
        let html = "<html><head><script src=\"a.js\"></script>\
                    <script>var x = 1;</script></head><body><div></div></body></html>";
        assert!(looks_like_js_app(html));
    }

    #[cfg(feature = "js")]
    #[test]
    fn truthy_flag_parsing() {
        assert!(is_truthy_flag("1"));
        assert!(is_truthy_flag("true"));
        assert!(is_truthy_flag("YES"));
        assert!(!is_truthy_flag("0"));
        assert!(!is_truthy_flag("false"));
        assert!(!is_truthy_flag("False"));
        assert!(!is_truthy_flag(""));
        assert!(!is_truthy_flag("   "));
    }

    #[cfg(feature = "js")]
    #[test]
    fn base_args_keep_sandbox_by_default() {
        // We can't safely mutate process env in parallel tests, but we can assert
        // the static invariant: the base flags never hard-code --no-sandbox.
        let args = base_headless_args();
        assert!(args.iter().any(|a| a == "--headless=new"));
        // --no-sandbox only ever appears via the explicit opt-in path.
        assert_eq!(
            args.iter().any(|a| a == "--no-sandbox"),
            no_sandbox_requested()
        );
    }

    #[cfg(feature = "js")]
    #[test]
    fn cap_dom_truncates_oversized_input() {
        let big = "a".repeat(MAX_RENDER_BYTES + 1000);
        let capped = cap_dom(big);
        assert!(capped.len() <= MAX_RENDER_BYTES);
    }

    #[cfg(feature = "js")]
    #[test]
    fn cap_dom_passes_small_input_through() {
        let small = "<html><body>hi</body></html>".to_string();
        assert_eq!(cap_dom(small.clone()), small);
    }

    #[cfg(feature = "js")]
    #[tokio::test]
    async fn read_capped_stops_at_limit() {
        let data = vec![b'x'; 100_000];
        let mut src: &[u8] = &data;
        let out = read_capped(&mut src, 4096).await.unwrap();
        assert_eq!(out.len(), 4096); // stopped at the cap, did not read all 100 KB
    }

    #[cfg(feature = "js")]
    #[tokio::test]
    async fn read_capped_returns_all_when_under_limit() {
        let data = vec![b'y'; 1000];
        let mut src: &[u8] = &data;
        let out = read_capped(&mut src, 4096).await.unwrap();
        assert_eq!(out.len(), 1000); // whole stream fits under the cap
    }

    #[cfg(feature = "js")]
    #[test]
    fn cdp_capture_expression_caps_utf8_bytes_in_browser() {
        let expr = cdp_byte_capped_outer_html_expr(4096);
        assert!(expr.contains("new TextEncoder()"));
        assert!(expr.contains("bytes.slice(0, 4096)"));
        assert!(!expr.contains("outerHTML.slice"));
    }

    #[cfg(feature = "js")]
    #[test]
    fn cap_dom_respects_char_boundaries() {
        // A multi-byte char straddling the cap must not be split into invalid
        // UTF-8 (truncation only happens past the limit; just assert validity).
        let s = "界".repeat(MAX_RENDER_BYTES); // 3 bytes each → well over the cap
        let capped = cap_dom(s);
        assert!(capped.len() <= MAX_RENDER_BYTES);
        // If it compiled to a String it is valid UTF-8; round-trip to be sure.
        assert!(std::str::from_utf8(capped.as_bytes()).is_ok());
    }

    #[cfg(feature = "js")]
    #[test]
    fn ready_probe_waits_for_selector_when_given() {
        let probe = cdp_ready_probe(Some("#root"));
        assert!(probe.contains("querySelector"));
        assert!(probe.contains("#root"));
    }

    #[cfg(feature = "js")]
    #[test]
    fn ready_probe_falls_back_to_document_ready_state_without_selector() {
        assert_eq!(
            cdp_ready_probe(None),
            "document.readyState === \"complete\""
        );
    }

    /// Two renders sharing a profile would share one Chrome and its cookies.
    #[cfg(feature = "js")]
    #[test]
    fn concurrent_renders_never_share_a_profile() {
        // Start every round together; names collide only within one clock tick.
        let start = std::sync::Arc::new(std::sync::Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let start = start.clone();
                std::thread::spawn(move || {
                    (0..200)
                        .map(|_| {
                            start.wait();
                            new_profile_dir().unwrap()
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let guards: Vec<_> = threads
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect();
        let unique: std::collections::HashSet<_> = guards.iter().map(|g| g.0.clone()).collect();
        assert_eq!(unique.len(), guards.len());
    }

    #[cfg(feature = "js")]
    #[test]
    fn regions_are_cut_to_the_page_and_enlarged_within_limits() {
        let rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let fit = |r| fit_region(r, 1000, 5000, 1280);
        assert_eq!(fit(rect(0, 0, 640, 100)).unwrap().1, 2.0);
        assert_eq!(fit(rect(0, 0, 10, 10)).unwrap().1, 4.0);
        // A whole-page overview shrinks to the height limit.
        assert_eq!(
            fit(rect(0, 0, 1000, 9000)).unwrap(),
            (rect(0, 0, 1000, 5000), 0.4)
        );
        assert_eq!(
            fit(rect(900, 4990, 500, 500)).unwrap().0,
            rect(900, 4990, 100, 10)
        );
        assert!(fit(rect(0, 5000, 10, 10)).is_err());
        assert!(fit(rect(0, 0, 0, 10)).is_err());
        assert!(fit(rect(u32::MAX, u32::MAX, u32::MAX, u32::MAX)).is_err());
    }

    #[cfg(feature = "js")]
    #[test]
    fn every_headless_launch_is_routed_through_the_proxy() {
        let proxy = std::net::SocketAddr::from(([127, 0, 0, 1], 4321));
        for args in [screened_args(proxy), screenshot_args(proxy)] {
            for flag in [
                "--proxy-server=http://127.0.0.1:4321",
                "--proxy-bypass-list=<-loopback>",
            ] {
                assert!(args.iter().any(|a| a == flag), "{flag} missing");
            }
        }
    }

    /// The caller has not opted in to local targets, so neither DOM render may
    /// let Chrome touch loopback, whatever the page asks for.
    #[cfg(feature = "js")]
    #[tokio::test]
    #[ignore = "requires a local Chrome; run with --ignored"]
    async fn dom_renders_cannot_reach_internal_addresses() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_raw("<p>internal secret</p>", "text/html"),
            )
            .mount(&server)
            .await;
        let budget = Duration::from_secs(1);
        let dumped = render_html(&server.uri(), budget).await;
        let over_cdp = render_html_cdp_with(&server.uri(), budget, CdpRender::default()).await;
        assert!(dumped.is_err(), "{dumped:?}");
        assert!(over_cdp.is_err(), "{over_cdp:?}");
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    /// `allow_local` frees loopback only, and Chrome's error page must not come
    /// back as if it were the site's content.
    #[cfg(feature = "js")]
    #[tokio::test]
    #[ignore = "requires a local Chrome; run with --ignored"]
    async fn dom_renders_fail_when_the_page_moves_to_a_blocked_address() {
        let server = wiremock::MockServer::start().await;
        let hop = "<p>before</p><script>location = 'http://169.254.169.254/'</script>";
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_raw(hop, "text/html"))
            .mount(&server)
            .await;
        let budget = Duration::from_secs(3);
        let dumped = render_html_with(&server.uri(), budget, true).await;
        let r = CdpRender {
            wait_for: Some("#never"),
            allow_local: true,
            ..Default::default()
        };
        let over_cdp = render_html_cdp_with(&server.uri(), budget, r).await;
        assert!(dumped.is_err(), "{dumped:?}");
        assert!(over_cdp.is_err(), "{over_cdp:?}");
    }

    /// Calls `capture` directly to skip the URL check `screenshot` does first:
    /// the proxy alone must stop Chrome from reaching loopback.
    #[cfg(feature = "js")]
    #[tokio::test]
    #[ignore = "requires a local Chrome; run with --ignored"]
    async fn chrome_cannot_bypass_the_screening_proxy() {
        let server = wiremock::MockServer::start().await;
        let err = capture(&server.uri(), &ScreenshotOptions::default())
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("page could not be loaded"),
            "{err:#}"
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[cfg(feature = "js")]
    #[test]
    fn parses_cookie_header_into_pairs() {
        assert_eq!(
            parse_cookie_pairs("sid=abc; theme=dark"),
            vec![
                ("sid".to_string(), "abc".to_string()),
                ("theme".to_string(), "dark".to_string()),
            ]
        );
    }

    #[cfg(feature = "js")]
    #[test]
    fn parse_cookie_pairs_skips_malformed_or_empty_segments() {
        assert_eq!(
            parse_cookie_pairs("sid=abc; ; malformed; =novalue; k=v"),
            vec![
                ("sid".to_string(), "abc".to_string()),
                ("k".to_string(), "v".to_string()),
            ]
        );
    }

    #[cfg(feature = "js")]
    #[test]
    fn temp_dir_guard_removes_dir_on_drop() {
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "rustbrowser-test-guard-{}-{uniq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(dir.exists());

        {
            let _guard = TempDirGuard(dir.clone());
        } // guard drops here, removing the directory

        assert!(!dir.exists());
    }
}
