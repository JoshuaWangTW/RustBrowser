# Changelog

All notable changes to RustBrowser are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/), and this project adheres to
[Semantic Versioning](https://semver.org/) from `1.0.0` onward (see
[Stability & versioning](README.md#穩定性與版本-stability--versioning)).

## [1.10.0]

**Numbered marks and region zoom**: a screenshot can now say what is on it.

### Added
- `screenshot_url` takes `marks`: it draws a labelled box on each visible link,
  button and form field and lists them with their ids, text and page position.
  Ids come from the extractor behind `observe_url`. At most 100 are drawn;
  `marks_omitted` says how many were left out.
- `screenshot_url` takes `region`: it captures one part of the page, enlarged up
  to 4x, including parts below the fold.
- The JSON next to the image now also has `view`, `page_width` and `page_height`.

### Fixed
- A malformed header sent to the local screening proxy stopped the MCP server.
  Web pages could not trigger this; another program on the machine could.

## [1.9.1]

### Security
- **DOM renders now use the screening proxy**: until now a script on a public
  page could make headless Chrome load an internal address, and RB returned the
  result through `fetch_url`, `observe_url` or a session. Every headless browser
  RB starts now reaches the network only through `src/proxy.rs`.
- **Renders that start together no longer share a browser**: profile directories
  were named by timestamp only, and two could match. The renders then shared one
  Chrome, including any session cookies in it, and could fail or mix up pages.

### Changed
- `render::render_html` and `render::render_html_cdp` refuse local targets. Use
  the new `render_html_with`, or `CdpRender::allow_local`, to opt in. The CLI and
  MCP `allow_local` options work as before.
- Headless Chrome no longer uses the system proxy settings.
- When Chrome shows its own error page, the render fails and RB keeps the HTTP
  snapshot.

## [1.9.0]

**Screenshots on request**: RB can now show a page, not only read it.

### Added
- **`screenshot_url`** (MCP) and `render::screenshot` (library): a JPEG of the
  viewport, for layout, charts, canvas and WebGL. It runs only when called; no
  other tool returns images. It cannot click, scroll or use session cookies.
- **Screening proxy** (`src/proxy.rs`): the screenshot browser reaches the
  network only through RB, so redirects, iframes and subresources get the same
  SSRF block-list as a normal fetch. See `SECURITY.md`.

### Fixed
- The `session_start.js` description said session cookies are not carried into
  the fallback browser. They have been since 1.7.

## [1.8.0]

**Jev planner** — the technique from `browser-use/jev-ultrafast` grafted onto
RB's existing dynamic indexed action space. Hints only; RB still never
executes anything on its own.

### Added
- **`session_start.goal`** — with a natural-language goal and
  `TYPESAFE_API_KEY` in the server environment, every settled step asks
  TypeSafe's Jev (System One) two typed questions in one request — *which
  operation* (`follow` / `submit_form` / `done` / `blocked`, only those with
  candidates) and *which target* (speculative fan-out over `action_id`s). The
  answer replaces the heuristic `loop.recommended_next_actions` with one hint
  carrying a calibrated `confidence`. Non-GET forms stay `dangerous`.
- **`loop.planner`** (`jev` / `heuristic`) and **`loop.planner_note`** (why
  Jev was skipped/failed this step). `RecommendedAction.confidence?`.
- Env: `TYPESAFE_API_KEY`, `TYPESAFE_MODEL` (default `jev-latest`),
  `TYPESAFE_ENDPOINT` (default `https://api.typesafe.ai/v1/systemone`).
- Answers are validated like jev-ultrafast's `validate_choice` (offered id,
  full sane distribution, argmax) — anything off = no hint, heuristics stand.

All additive; no schema breaks.

## [1.7.0]

**From the fixed suite to the real world** — the Browser-Use loop's promises
are now continuously measured against real websites, and its two biggest
real-world gaps (login-gated JS pages, unbounded session steps) are closed.

### ⚠️ Security default change — fallback renders now carry session cookies

Up to 1.6, the docs promised the session cookie jar was **never** shared with
the fallback browser. **1.7 changes that default**: when a session step
escalates to the Chrome Fallback Broker and the session holds cookies for the
exact URL being re-rendered, those cookies are injected (CDP
`Network.setCookie`, scoped by URL) into a fresh, single-use Chrome
`--user-data-dir`. Only that URL's cookies are sent — never the whole jar —
cookie names/values are never written to `operation_log` or any diagnostic
output, `Network.clearBrowserCookies` runs before teardown, and the temp
profile is deleted (with retries on Windows file locking). A login-gated JS
page can now render as logged-in in the fallback; anonymous sessions are
unaffected. Set `RUSTBROWSER_FALLBACK_NO_COOKIES=1` to restore the pre-1.7
anonymous-only behaviour. `SECURITY.md`, `README.md`, and `docs/API.md` were
rewritten accordingly.

### Added
- **Nightly live-site CI** (`tests/live.rs` + `.github/workflows/nightly-live.yml`)
  — five `#[ignore]`d shape-invariant tests against real sites (canary,
  markdown passthrough, MDN, docs.rs actions, docs.rs session), run nightly on
  a schedule that cannot block merges (no PR trigger, failures open a
  `live-regression` issue). Its very first run caught real drift: the v1.6
  issue URL (codex-manual.md) now serves `application/octet-stream` and no
  longer reaches passthrough — logged in `RB_FETCH_ISSUES.md`, lock retargeted
  to a tag-pinned raw.githubusercontent file.
- **`render::render_html_cdp_with` + `CdpRender`** — additive render API:
  optional wait-selector (`None` now waits on `document.readyState` instead of
  probing an empty selector) and optional cookie injection. The existing
  `render_html_cdp` signature is preserved as a thin wrapper.
- **`Session::step_budget()`** — the wall-clock budget of one session step,
  derived from existing knobs (`(max_action_retries + 1) × timeout`, maxed
  with `js_wait`, plus margin). No new MCP parameters.
- **Login smoke test** (`tests/smoke_login.rs`, `#[ignore]`, needs Chrome) —
  wiremock login site + real Chrome proves the cookie actually reaches the
  fallback render (and the kill switch verifiably disables it).

### Fixed
- **Session steps are now bounded** — all four MCP session tools
  (`session_start` previously had no bound at all) wrap their work in
  `step_budget()`; a genuine overrun returns a clean error stating the session
  is unchanged and still usable, instead of hanging until the client drops the
  transport. A timed-out **confirmed non-GET** submit says explicitly that the
  request may have been sent and must not be retried (and never is,
  automatically).
- **`Session::settle()` is cancellation-safe** — refactored into
  `prepare_settle` (`&self`, the only `await`) + `commit_settle` (synchronous):
  the five state fields (`current_url`, `last_snapshot`, `redirect_history`,
  `last_failure`, `last_fallback`) now change together or not at all, so an
  outer timeout can no longer strand the session between them. This is the
  prerequisite that made the session deadlines safe to add.
- **CDP temp-profile removal retries on Windows** — a just-exited Chrome can
  transiently lock the directory; now that it may contain injected cookies,
  removal retries and loudly warns instead of silently giving up.

## [1.6.0]

**Robustness** — closing real-world gaps found by an architecture audit after
the Browser-Use roadmap. The headline is the last open field issue: an MCP
`fetch_url` that "waited a long time, then Transport closed".

### Fixed
- **MCP handler wall-clock deadline** — every fetch tool (`fetch_url`,
  `observe_url`, `fetch_urls`) now wraps its work in an overall timeout. The
  reqwest `timeout` only bounded the HTTP leg; headless render and synchronous
  extraction could push a call well past the caller's expected `timeout_secs`
  with no deadline, so a slow page looked like a hang and the client dropped
  the transport. The budget is `(max_retries + 1) × timeout_secs` plus a margin
  for render/extract, so a legitimately retrying request is not cut off; only a
  genuine overrun returns a clean error while the server stays alive.
- **CDP render leak & unbounded hang** — the `--js-wait-for` (CDP) path now
  sets `kill_on_drop` on Chrome, bounds the whole DevTools session with a
  timeout, and removes its temp `user-data-dir` via a `Drop` guard. Previously a
  cancelled or unresponsive render could orphan a Chrome process and leak a temp
  directory (notably on Windows).
- **Transient errors no longer cached** — a `429`/`5xx` response is no longer
  written to the on-disk cache, so a brief server hiccup can't be served back
  for the full `cache_ttl`. Stable responses (including `404`) still cache.

### Added
- **Non-HTML passthrough** — `text/markdown`, `text/x-markdown`, and
  `text/plain` responses are emitted as-is instead of being run through the HTML
  extractor. Distilling already-clean Markdown as HTML was escaping its special
  characters and *inflating* the output (a real `.md` doc measured raw
  127,767 → output 131,539 tokens); passthrough now preserves it 1:1.
- **MCP default output cap** — the fetch tools default `max_output_tokens` to
  `20000` (pass `0` to opt out). The MCP consumer is always an LLM, so an
  unbounded result could blow past a client's tool-result limit. Library and CLI
  defaults are unchanged (no cap).
- **`Retry-After` HTTP-date** — the retry path now honours the IMF-fixdate form
  (`Wed, 21 Oct 2026 07:28:00 GMT`), not just delta-seconds, using the
  `httpdate` crate already present in the dependency tree. Past dates retry
  immediately; future dates are still capped.

### Notes
- Session tools (`session_*`) intentionally keep their existing per-step retry
  and fallback bounds and are not wrapped by the new handler deadline — their
  `settle()` mutates loop state around the await, so an outer cancel is a
  follow-up, not a drop-in.

## [1.5.0]

Fifth (final roadmap) Browser-Use step: **Safety + Eval** — the loop's
behaviour is now measured, not just asserted.

### Added
- **Browser-Use benchmark** (`tests/benchmark.rs`) — six task archetypes from
  the roadmap (search page, docs site, paginated list, form submit,
  login-then-fetch, JS-heavy SPA), each driven through the real `Session`
  against deterministic wiremock sites.
- **Metrics per task**: RB-only vs Chrome-fallback, HTTP request count, output
  tokens, unsafe-action blocks, steps, latency — printed as a table in test
  logs.
- **Locked targets**: ordinary lookup / docs / search tasks stay **RB-only
  (≥ 70% roadmap bar — 100% on the fixed suite)**; the SPA archetype is the
  only one that engages the fallback broker; every dangerous submit is blocked
  until explicitly confirmed.

## [1.4.0]

Fourth Browser-Use step: the **Chrome Fallback Broker** — RB stays first, and
escalation to a real browser is explicit, bounded, and explainable.

### Added
- **`rustbrowser::fallback`** — pure, explainable fallback decisions. A settled
  session step escalates only for an explicit `FallbackReason`: `challenge`
  (anti-bot/captcha interstitial markers), `js_app` (unrendered client-side
  app / canvas / shadow-DOM shell with thin extracted content), `no_actions`
  (action extraction found nothing operable on a script-heavy page), or
  `forced` (`js=always`).
- **Session Chrome fallback** — when the broker says RB-only extraction is
  insufficient, the session runs ONE bounded headless render of the settled
  URL and re-distills it through the same token-lean pipeline. The LLM still
  receives compressed content + action tree — never a raw DOM or screenshot.
  A failed render is non-fatal (the HTTP snapshot stands) and is logged as
  `chrome_fallback_failed`.
- **`loop.state.fallback_reason`** in the session view and
  `Session::last_fallback()` in the library; `chrome_fallback` /
  `chrome_fallback_failed` operation-log outcomes.
- **`session_start` params `js` (`off`/`auto`/`always`, default `auto`) and
  `js_wait` (ms)** to control the broker per session.

### Safety
- Only **idempotent** steps escalate (observe / follow / GET submit). A
  confirmed non-GET submit's result page is **never** re-fetched by a browser.
- The fallback render reuses the existing hardened headless path (sandbox ON by
  default, streamed DOM cap). The session's **cookies are NOT carried** into
  the fallback browser — a page behind a session login may render differently;
  the planner can see this via `fallback_reason` + `used_headless`.

### Fixed
- Release uploads now use `gh release upload --clobber` with retries instead of
  `action-gh-release` (whose attach step flaked on transient GitHub API 401s).

## [1.3.0]

Third Browser-Use step: the **Action Loop** — every session reply is now a
planner-friendly view, idempotent steps are verified and retried within bounds,
and a debug log records what happened.

### Added
- **Planner-friendly session view** — session tools now also return a `loop`
  object: `state` (url/status/title/excerpt + health flags), `available_actions`
  (links/forms/buttons/downloads flattened to one shape with `action_id`, `kind`,
  `label`, `target`, form `method`/`fields`, and a `dangerous` flag), and
  `recommended_next_actions` (cheap heuristics pointing at real `action_id`s —
  hints only, never auto-executed).
- **Verify step + bounded auto-retry** — after an idempotent step (observe /
  follow / GET submit) the snapshot is verified; a retryable failure (429/5xx or
  a transient transport error) is retried up to `max_action_retries` times
  (`session_start` param; default 1, capped at 2), honouring per-host rate
  limits. Each loop attempt is one HTTP attempt, so the retry budget is not
  multiplied by lower-level fetch retries; retries back off exponentially (with
  jitter) and honour the server's `Retry-After`. A discarded retry never
  advances session state. `failure_reason` surfaces an HTTP error to the
  planner.
- **Operation log** — a per-session `operation_log` (step/op/target/status/
  attempt/outcome/failure_reason) for debugging the loop.
- New library surface: `rustbrowser::planner` (`LoopView`, `PageState`,
  `AvailableAction`, `RecommendedAction`, `OpLogEntry`, `verify`),
  `Session::loop_view` / `log` / `last_failure` / `with_max_action_retries`.

### Safety
- **Dangerous (non-GET) submits are never auto-executed or auto-retried** — the
  confirmation gate is unchanged and the retry path applies only to idempotent
  steps.

### Compatibility
- The session view is **additive**: the 1.x fields (`session_id`, `current_url`,
  `redirect_history`, `snapshot`) are unchanged; `loop` and `operation_log` are
  added alongside them.

## [1.2.0]

Second Browser-Use step: **stateful sessions** so an agent can act, not just
observe.

### Added
- **Sessions** (`Session` in the library; `session_start` / `session_observe` /
  `session_follow` / `session_submit_form` / `session_close` MCP tools) — keep
  a cookie jar, current URL, redirect history, and the last snapshot's action
  tree.
- **HTML form submission** — GET forms become a query string; POST forms send a
  urlencoded body. The form's own defaults (hidden CSRF fields, selected
  options) are merged with the caller's values automatically. POST is single-
  attempt (never silently retried).
- **Dangerous-action confirmation** — a non-GET submit is described but **not
  sent** unless the caller passes `confirm=true`.
- **Session lifecycle guardrails** — `session_close` forgets cookies/snapshots,
  and the MCP server caps live sessions.
- **POST redirect hardening** — 307/308 POST redirects only preserve submitted
  body on same-origin hops; cross-origin body forwarding is blocked.
- Every session request reuses the same SSRF-screened path as a plain fetch.

## [1.1.0]

First step toward **RB-first Browser Use**: RB can now tell an agent what is
*operable* on a page, not just what it says.

### Added
- **Action tree** (`--actions` / MCP `extract_actions`) — extracts links, forms
  (with their fields and a `submit_id`), standalone buttons, and downloads, each
  with a stable `action_id` (e.g. `link_3`, `form_0.submit`). Per-category caps
  (`--max-actions`) keep it token-lean.
- **MCP `observe_url` tool** — returns a page's distilled content plus its action
  tree as JSON, for "what can I do next?" decisions. `fetch_url` / `fetch_urls`
  stay backward compatible (opt in via `extract_actions`).
- `Diagnostics.action_count`; an `actions` fixture + eval coverage.

## [1.0.0]

First stable release. The public surface is now **frozen under semver**: CLI
flags, MCP tool parameters, and the library's public API will not break within
`1.x`.

### Added
- **Stability guarantees** — documented semver policy for the CLI, MCP schema,
  and library API.
- **`SECURITY.md`** — threat model, the full SSRF/DNS-rebinding/resource-limit
  defence set, and a vulnerability-reporting process.
- **`docs/API.md`** — frozen reference for the CLI, the MCP tools, and the
  `Distilled` JSON output schema, plus a guard test that fails if the CLI flag
  set or MCP parameter set changes unexpectedly.
- **CI across Linux, Windows, and macOS**; release binaries for all three
  (Linux x86_64, Windows x86_64, macOS x86_64 + aarch64) with SHA-256
  checksums.

## [0.9.0]
### Added
- **Extraction profiles** — `article` (Readability, default), `full` (whole
  `<body>`, no Readability filtering), `metadata` (title + short summary).
- **Token-output budget** — `--max-output-tokens` truncates Markdown/text at a
  paragraph boundary; the truncation marker counts toward the hard cap.
- **Quality diagnostics** — `--diagnostics` reports extraction ratio, link/table
  counts, headless use, truncation, and a `low_content` warning.
- **`distill_html`** offline pipeline and a fixed extraction-quality eval set
  (`tests/fixtures/` + `tests/eval.rs`).

## [0.8.0]
### Added
- **Automatic retry** with exponential backoff + jitter for transient failures
  (connect/timeout, `429`, `5xx`), honouring `Retry-After`.
- **Per-host concurrency** limit and optional **per-host rate limit**.
- **robots.txt** support (opt-in `--respect-robots`) via `texting_robots`,
  enforced per request hop (redirects included) and on cache hits.

## [0.7.0]
### Fixed
- Headless DOM cap now **streams** stdout and bounds memory for real.
- `cache` subcommand returns a non-zero exit code on failure.
- MCP server handles transport disconnects/errors cleanly with explicit exit
  codes; diagnostics never pollute stdout.

## [0.6.0]
### Added
- End-to-end integration tests (wiremock).
- `--allow-local` loopback opt-in (private/link-local/metadata stay blocked).
- `cache info` / `prune` / `clear` maintenance subcommands.
### Changed
- Headless sandbox kept enabled by default (`RUSTBROWSER_NO_SANDBOX` to opt out);
  rendered DOM size cap.

## [0.5.0]
### Added
- Whole-page link extraction; headless wait controls (`--js-wait`,
  CDP `--js-wait-for`); release-binary automation.

## [0.4.0]
### Added
- Automatic headless fallback for JS-rendered pages; structured link/table
  extraction.

## [0.3.0]
### Added
- MCP server exposing `fetch_url` / `fetch_urls`.

## [0.2.0]
### Added
- On-disk cache (layered fetch + render) and concurrent batch fetching.

## [0.1.0]
### Added
- Initial pipeline: fetch → Readability → Markdown → token stats, with a CLI.
