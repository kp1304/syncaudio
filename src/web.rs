use crate::engine::{Cmd, Engine, Snapshot};
use crate::settings::{OutputSettings, SourceSettings};
use crate::serve::{Conn, HostInfo, Hosting};
use axum::extract::{ConnectInfo, FromRef, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use std::sync::Arc;
use axum::response::Html;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;

#[derive(Clone)]
pub struct App {
    pub engine: Engine,
    pub hosting: Arc<Hosting>,
}

impl FromRef<App> for Engine {
    fn from_ref(a: &App) -> Engine {
        a.engine.clone()
    }
}

impl FromRef<App> for Arc<Hosting> {
    fn from_ref(a: &App) -> Arc<Hosting> {
        a.hosting.clone()
    }
}

pub fn router(engine: Engine, hosting: Arc<Hosting>) -> Router {
    let app = App { engine, hosting: hosting.clone() };
    Router::new()
        .route("/api/host", get(host))
        .route("/api/network", post(set_network))
        .route("/api/firewall", post(fix_firewall))
        .route("/api/hotspot", get(hotspot_status).post(hotspot_set))
        .route("/api/hotspot/config", post(hotspot_config))
        .route("/api/hotspot/check", get(hotspot_check))
        .route("/api/install", post(start_install))
        .route("/api/diag", get(diag_report))
        .route("/api/diag/clear", post(diag_clear))
        .route("/api/diag/mark", post(diag_mark))
        .route("/api/control", get(control_info))
        .route("/api/control/request", post(control_request))
        .route("/api/control/decide", post(control_decide))
        .route("/api/control/revoke", post(control_revoke))
        .route("/api/control/mode", post(control_mode))
        .route("/api/control/rename", post(control_rename))
        .route("/api/media", get(media_info).post(media_action))
        .route("/", get(index))
        .route("/diag", get(diag_page))
        .route("/api/state", get(state))
        .route("/api/levels", get(levels))
        .route("/ws/listen", get(listen_ws))
        .route("/listen.js", get(listen_js))
        .route("/favicon.svg", get(|| async { ([(axum::http::header::CONTENT_TYPE, "image/svg+xml")], include_str!("../web/favicon.svg")) }))
        .route("/icon-180.png", get(|| async { ([(axum::http::header::CONTENT_TYPE, "image/png")], include_bytes!("../web/icon-180.png").as_slice()) }))
        .route("/vendor/opus-decoder.min.js", get(opus_js))
        .route("/api/source", post(set_source))
        .route("/api/output", post(set_output))
        .route("/api/master", post(set_master))
        .route("/api/boost", post(set_boost))
        .route("/api/extra-boost", post(set_extra_boost))
        .route("/api/limiter", post(set_limiter))
        .route("/api/quality", post(set_quality))
        .route("/api/master-source", post(set_master_source))
        .route("/api/lane", post(set_lane))
        .route("/api/force-sync", post(set_force_sync))
        .route("/api/align", get(align_status))
        .route("/api/align/start", post(align_start))
        .route("/api/align/cancel", post(align_cancel))
        .route("/api/align/apply", post(align_apply))
        .route("/api/align/auto", post(align_auto))
        .route("/api/align/forget", post(align_forget))
        .route("/api/micsync", get(micsync_status).post(micsync_set))
        .route("/api/micsync/curve", get(micsync_curve))
        .route("/api/micsync/trim", post(micsync_trim))
        .route("/api/micsync/fix", post(micsync_fix))
        .route("/api/experimental", post(set_experimental))
        .route("/api/local-sync", post(set_local_sync))
        .layer(middleware::from_fn_with_state(hosting, guard))
        .with_state(app)
}

/// Refuse requests that arrive on a network that has been switched off
/// (e.g. an old keep-alive connection from before the switch).
/// Also: changing settings and pressing media keys needs control rights
/// (see control.rs).
async fn guard(State(h): State<Arc<Hosting>>, ConnectInfo(c): ConnectInfo<Conn>, req: Request, next: Next) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !h.allows(&c.local) {
        return StatusCode::FORBIDDEN.into_response();
    }
    h.note_reached(&c);
    if needs_control(req.method(), req.uri().path()) && !h.control.can_control(h.is_host(&c), device_key(req.headers()).as_deref()) {
        return (StatusCode::FORBIDDEN, "no control: ask the host for control").into_response();
    }
    next.run(req).await
}

/// Requests that change the hub (host-only routes check for the host themselves).
fn needs_control(m: &axum::http::Method, path: &str) -> bool {
    m == axum::http::Method::POST
        && matches!(
            path,
            "/api/source" | "/api/output" | "/api/master" | "/api/boost" | "/api/extra-boost" | "/api/limiter"
                | "/api/quality" | "/api/master-source" | "/api/lane" | "/api/media" | "/api/force-sync"
                | "/api/align/start" | "/api/align/cancel" | "/api/align/apply" | "/api/align/auto" | "/api/align/forget"
                | "/api/micsync" | "/api/micsync/trim" | "/api/micsync/fix" | "/api/experimental"
        )
}

/// The device's secret key (made by its browser, see control.rs).
fn device_key(h: &axum::http::HeaderMap) -> Option<String> {
    h.get("x-syncaudio-key").and_then(|v| v.to_str().ok()).filter(|k| crate::control::valid_key(k)).map(str::to_string)
}

#[derive(Deserialize, Default)]
struct ControlQuery {
    #[serde(default)]
    name: String,
}

async fn control_info(
    State(h): State<Arc<Hosting>>,
    ConnectInfo(c): ConnectInfo<Conn>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(q): axum::extract::Query<ControlQuery>,
) -> Json<crate::control::ControlInfo> {
    let key = device_key(&headers);
    let is_host = h.is_host(&c);
    if let (false, Some(k)) = (is_host, &key) {
        h.control.saw(k, &q.name, &c.remote.ip().to_string());
    }
    Json(h.control.info(is_host, key.as_deref()))
}

#[derive(Deserialize)]
struct ControlRequest {
    name: String,
}

/// Another device asks the host for control.
async fn control_request(
    State(h): State<Arc<Hosting>>,
    ConnectInfo(c): ConnectInfo<Conn>,
    headers: axum::http::HeaderMap,
    Json(r): Json<ControlRequest>,
) -> Result<Json<crate::control::ControlInfo>, StatusCode> {
    let key = device_key(&headers).ok_or(StatusCode::BAD_REQUEST)?;
    let is_host = h.is_host(&c);
    if !is_host {
        h.control.request(&key, &r.name, &c.remote.ip().to_string());
    }
    Ok(Json(h.control.info(is_host, Some(&key))))
}

#[derive(Deserialize)]
struct DecideReq {
    id: String,
    #[serde(default)]
    allow: bool,
}

async fn control_decide(
    State(h): State<Arc<Hosting>>,
    ConnectInfo(c): ConnectInfo<Conn>,
    Json(r): Json<DecideReq>,
) -> Result<Json<crate::control::ControlInfo>, StatusCode> {
    if !h.is_host(&c) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !h.control.decide(&r.id, r.allow) && !(r.allow && h.control.allow_seen(&r.id)) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(h.control.info(true, None)))
}

async fn control_revoke(
    State(h): State<Arc<Hosting>>,
    ConnectInfo(c): ConnectInfo<Conn>,
    Json(r): Json<DecideReq>,
) -> Result<Json<crate::control::ControlInfo>, StatusCode> {
    if !h.is_host(&c) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !h.control.revoke(&r.id) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(h.control.info(true, None)))
}

#[derive(Deserialize)]
struct RenameReq {
    id: String,
    name: String,
}

async fn control_rename(
    State(h): State<Arc<Hosting>>,
    ConnectInfo(c): ConnectInfo<Conn>,
    Json(r): Json<RenameReq>,
) -> Result<Json<crate::control::ControlInfo>, StatusCode> {
    if !h.is_host(&c) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !h.control.rename(&r.id, &r.name) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(h.control.info(true, None)))
}

#[derive(Deserialize)]
struct ModeReq {
    mode: crate::control::Mode,
}

async fn control_mode(
    State(h): State<Arc<Hosting>>,
    ConnectInfo(c): ConnectInfo<Conn>,
    Json(r): Json<ModeReq>,
) -> Result<Json<crate::control::ControlInfo>, StatusCode> {
    if !h.is_host(&c) {
        return Err(StatusCode::FORBIDDEN);
    }
    h.control.set_mode(r.mode);
    Ok(Json(h.control.info(true, None)))
}

/// What the host is playing (title, app) and which buttons work. Cached for
/// a moment so many open pages don't each ask Windows.
async fn media_info() -> Json<crate::media::NowPlaying> {
    static CACHE: parking_lot::Mutex<Option<(std::time::Instant, crate::media::NowPlaying)>> = parking_lot::Mutex::new(None);
    if let Some((t, np)) = CACHE.lock().clone() {
        if t.elapsed() < std::time::Duration::from_millis(800) {
            return Json(np);
        }
    }
    let np = tokio::task::spawn_blocking(crate::media::now_playing).await.unwrap_or_default();
    *CACHE.lock() = Some((std::time::Instant::now(), np.clone()));
    Json(np)
}

#[derive(Deserialize)]
struct MediaReq {
    action: crate::media::Action,
    /// Which app (Windows' id); missing = the one Windows considers current.
    #[serde(default)]
    app: Option<String>,
}

/// Play/pause, next, previous on the host (needs control rights, see guard).
async fn media_action(Json(r): Json<MediaReq>) -> Result<Json<crate::media::NowPlaying>, (StatusCode, String)> {
    tokio::task::spawn_blocking(move || crate::media::action(r.action, r.app.as_deref()))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    // Give the app a moment to change, then report the new state.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    Ok(Json(tokio::task::spawn_blocking(crate::media::now_playing).await.unwrap_or_default()))
}

#[derive(Deserialize)]
struct HotspotReq {
    on: bool,
}

/// Host only (the answer includes the hotspot password).
async fn hotspot_status(State(h): State<Arc<Hosting>>, ConnectInfo(c): ConnectInfo<Conn>) -> Result<Json<crate::hotspot::HotspotInfo>, StatusCode> {
    if !h.is_host(&c) {
        return Err(StatusCode::FORBIDDEN);
    }
    let info = tokio::task::spawn_blocking(|| crate::hotspot::run(crate::hotspot::Action::Status)).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(info))
}

/// Host only: turn the hotspot on or off (see hotspot.rs).
async fn hotspot_set(State(h): State<Arc<Hosting>>, ConnectInfo(c): ConnectInfo<Conn>, Json(r): Json<HotspotReq>) -> Result<Json<crate::hotspot::HotspotInfo>, StatusCode> {
    if !h.is_host(&c) {
        return Err(StatusCode::FORBIDDEN);
    }
    let a = if r.on { crate::hotspot::Action::Start } else { crate::hotspot::Action::Stop };
    let info = tokio::task::spawn_blocking(move || crate::hotspot::run(a)).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    // The hotspot is a new network connection: let the Networks list pick it up.
    h.refresh();
    Ok(Json(info))
}

/// Host only: everything the hotspot depends on (Linux; empty on Windows).
async fn hotspot_check(State(h): State<Arc<Hosting>>, ConnectInfo(c): ConnectInfo<Conn>) -> Result<Json<Vec<crate::hotspot::Check>>, StatusCode> {
    if !h.is_host(&c) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(Json(tokio::task::spawn_blocking(crate::hotspot::check).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?))
}

#[derive(Deserialize)]
struct HotspotConfigReq {
    ssid: String,
    pass: String,
}

/// Host only: change the hotspot's name and password (Linux; Windows keeps
/// them in its Settings). A running hotspot restarts with them.
async fn hotspot_config(
    State(h): State<Arc<Hosting>>,
    ConnectInfo(c): ConnectInfo<Conn>,
    Json(r): Json<HotspotConfigReq>,
) -> Result<Json<crate::hotspot::HotspotInfo>, (StatusCode, String)> {
    if !h.is_host(&c) {
        return Err((StatusCode::FORBIDDEN, "host only".into()));
    }
    crate::hotspot::configure(&r.ssid, &r.pass).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let info = tokio::task::spawn_blocking(|| crate::hotspot::run(crate::hotspot::Action::Restart))
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "status failed".into()))?;
    h.refresh();
    Ok(Json(info))
}

#[derive(Deserialize, Default)]
struct FirewallReq {
    /// "allow" (default) or "remove".
    #[serde(default)]
    action: Option<String>,
}

/// Host only: show the Windows administrator prompt to allow SyncAudio
/// through the firewall, or to remove its rules again.
async fn fix_firewall(
    State(h): State<Arc<Hosting>>,
    ConnectInfo(c): ConnectInfo<Conn>,
    body: Option<Json<FirewallReq>>,
) -> Result<Json<HostInfo>, (StatusCode, String)> {
    if !h.is_host(&c) {
        return Err((StatusCode::FORBIDDEN, "only the host can change its firewall".into()));
    }
    let remove = body.and_then(|b| b.0.action).as_deref() == Some("remove");
    let r = if remove { h.remove_firewall().await } else { h.fix_firewall().await };
    match r {
        Ok(()) => Ok(Json(h.info(&c))),
        Err(e) => Err((StatusCode::CONFLICT, e)),
    }
}

/// Host only: start the installer (it asks for confirmation itself, then
/// replaces this copy with the installed one).
async fn start_install(State(h): State<Arc<Hosting>>, ConnectInfo(c): ConnectInfo<Conn>) -> StatusCode {
    if !h.is_host(&c) {
        return StatusCode::FORBIDDEN;
    }
    // The page already asked; the installer runs without pop-ups of its own
    // (they would open behind the browser).
    match std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(["--install", "--quiet"]).spawn()) {
        Ok(_) => StatusCode::ACCEPTED,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// Host only: the stutter diagnostics log.
async fn diag_report(
    State(h): State<Arc<Hosting>>,
    ConnectInfo(c): ConnectInfo<Conn>,
) -> Result<Json<crate::diag::Report>, StatusCode> {
    if !h.is_host(&c) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(Json(crate::diag::report()))
}

async fn diag_clear(State(h): State<Arc<Hosting>>, ConnectInfo(c): ConnectInfo<Conn>) -> StatusCode {
    if !h.is_host(&c) {
        return StatusCode::FORBIDDEN;
    }
    crate::diag::clear();
    StatusCode::NO_CONTENT
}

/// "I heard a stutter" pressed on the host's own page (listeners send it
/// with their report instead).
async fn diag_mark(State(h): State<Arc<Hosting>>, ConnectInfo(c): ConnectInfo<Conn>) -> StatusCode {
    if !h.is_host(&c) {
        return StatusCode::FORBIDDEN;
    }
    crate::diag::log("host page", "heard_stutter", serde_json::json!({}));
    StatusCode::NO_CONTENT
}

async fn host(State(h): State<Arc<Hosting>>, ConnectInfo(c): ConnectInfo<Conn>) -> Json<HostInfo> {
    Json(h.info(&c))
}

#[derive(Deserialize)]
struct NetworkReq {
    name: String,
    on: bool,
}

/// Only the host may choose which networks SyncAudio is reachable on.
async fn set_network(
    State(a): State<App>,
    ConnectInfo(c): ConnectInfo<Conn>,
    Json(r): Json<NetworkReq>,
) -> Result<Json<HostInfo>, StatusCode> {
    if !a.hosting.is_host(&c) {
        return Err(StatusCode::FORBIDDEN);
    }
    a.engine.send(Cmd::SetNetwork { name: r.name, on: r.on });
    // Let the engine store the choice before the sockets are re-checked.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    a.hosting.refresh();
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    Ok(Json(a.hosting.info(&c)))
}

async fn diag_page() -> Html<&'static str> {
    Html(include_str!("../web/diag.html"))
}

async fn index() -> Html<&'static str> {
    Html(include_str!("../web/index.html"))
}

/// Bundled Opus decoder (MIT, see web/vendor/opus-decoder.LICENSE.txt).
async fn opus_js() -> impl axum::response::IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "max-age=86400"),
        ],
        include_str!("../web/vendor/opus-decoder.min.js"),
    )
}

async fn listen_js() -> impl axum::response::IntoResponse {
    ([(axum::http::header::CONTENT_TYPE, "text/javascript; charset=utf-8")], include_str!("../web/listen.js"))
}

async fn levels(State(e): State<Engine>) -> Json<std::collections::HashMap<String, f32>> {
    Json(e.levels())
}

async fn state(State(e): State<Engine>) -> Json<Snapshot> {
    Json(e.snapshot())
}

#[derive(Deserialize)]
struct SourceReq {
    /// e.g. `loop:@default`, `loop:<output device>`, `in:<input device>`.
    key: String,
    enabled: bool,
    volume: f32,
    muted: bool,
}

async fn set_source(State(e): State<Engine>, Json(r): Json<SourceReq>) -> Json<Snapshot> {
    let cfg = SourceSettings { enabled: r.enabled, volume: r.volume, muted: r.muted };
    e.send(Cmd::SetSource(r.key, cfg));
    Json(e.snapshot())
}

#[derive(Deserialize)]
struct OutputReq {
    name: String,
    enabled: bool,
    volume: f32,
    muted: bool,
    delay_ms: f32,
}

async fn set_output(State(e): State<Engine>, Json(r): Json<OutputReq>) -> Json<Snapshot> {
    let cfg = OutputSettings {
        enabled: r.enabled,
        volume: r.volume.max(0.0), // the engine applies the current limit
        muted: r.muted,
        delay_ms: r.delay_ms,
        ..Default::default() // secondary-source rows are kept by the engine
    };
    e.send(Cmd::SetOutput(r.name, cfg));
    Json(e.snapshot())
}

// ---------------------------------------------------------------------------
// Automatic alignment (align.rs)

#[derive(serde::Serialize)]
struct AlignInfo {
    #[serde(flatten)]
    status: crate::align::AlignStatus,
    microphones: Vec<String>,
}

async fn align_status(State(h): State<Arc<Hosting>>) -> Json<AlignInfo> {
    let status = h.align.status.lock().clone();
    let microphones = tokio::task::spawn_blocking(crate::align::microphones).await.unwrap_or_default();
    Json(AlignInfo { status, microphones })
}

#[derive(Deserialize)]
struct AlignStartReq {
    mic: String,
}

async fn align_start(State(a): State<App>, Json(r): Json<AlignStartReq>) -> Result<StatusCode, (StatusCode, String)> {
    a.hosting.align.start(a.engine.clone(), r.mic).map_err(|e| (StatusCode::CONFLICT, e))?;
    Ok(StatusCode::ACCEPTED)
}

async fn align_cancel(State(h): State<Arc<Hosting>>) -> StatusCode {
    h.align.cancel();
    StatusCode::NO_CONTENT
}

/// Switch automatic delays from measured lags on or off.
async fn align_auto(State(a): State<App>, Json(r): Json<OnReq>) -> Json<Snapshot> {
    a.engine.send(Cmd::SetAutoAlign(r.on));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    Json(a.engine.snapshot())
}

#[derive(Deserialize)]
struct NameReq {
    name: String,
}

async fn align_forget(State(a): State<App>, Json(r): Json<NameReq>) -> Json<Snapshot> {
    a.engine.send(Cmd::ForgetMeasured(r.name));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    Json(a.engine.snapshot())
}

/// Background microphone check (micsync.rs).
async fn micsync_status(State(h): State<Arc<Hosting>>) -> Json<crate::micsync::MicSyncStatus> {
    Json(h.micsync.status.lock().clone())
}

/// Debug: the last match curve around the strongest echo.
async fn micsync_curve(State(h): State<Arc<Hosting>>) -> Json<serde_json::Value> {
    let (at, from, per, v) = h.micsync.curve.lock().clone();
    Json(serde_json::json!({ "at": at, "fromMs": from, "msPer": per, "values": v }))
}

#[derive(Deserialize)]
struct TrimReq {
    name: String,
    ms: f32,
}

/// Set a Wi-Fi device's fine trim (0 = reset).
async fn micsync_trim(State(a): State<App>, Json(r): Json<TrimReq>) -> Json<Snapshot> {
    a.engine.set_mic_trim(&r.name, r.ms);
    Json(a.engine.snapshot())
}

/// "Fix it": apply a device's latest measured gap now.
async fn micsync_fix(State(a): State<App>, Json(r): Json<NameReq>) -> StatusCode {
    a.hosting.micsync.fix_now(&r.name);
    StatusCode::ACCEPTED
}

/// Host only (Linux): keep this PC's own speakers in sync too.
async fn set_local_sync(State(a): State<App>, ConnectInfo(c): ConnectInfo<Conn>, Json(r): Json<OnReq>) -> Result<Json<Snapshot>, StatusCode> {
    if !a.hosting.is_host(&c) {
        return Err(StatusCode::FORBIDDEN);
    }
    a.engine.send(Cmd::SetLocalSync(r.on));
    // It talks to the sound server, then the sources switch over.
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    Ok(Json(a.engine.snapshot()))
}

async fn set_experimental(State(a): State<App>, Json(r): Json<OnReq>) -> Json<Snapshot> {
    a.engine.send(Cmd::SetExperimental(r.on));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    Json(a.engine.snapshot())
}

#[derive(Deserialize)]
struct MicSyncReq {
    mode: String,
    #[serde(default)]
    mic: String,
}

async fn micsync_set(State(a): State<App>, Json(r): Json<MicSyncReq>) -> Json<Snapshot> {
    a.engine.send(Cmd::SetMicSync { mode: r.mode, mic: r.mic });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    Json(a.engine.snapshot())
}

/// Save the measured lags: from now on outputs line up with each other
/// automatically, whichever of them are connected.
async fn align_apply(State(a): State<App>) -> Result<Json<Snapshot>, (StatusCode, String)> {
    let list: Vec<(String, f32)> = {
        let mut st = a.hosting.align.status.lock();
        if st.state != "done" {
            return Err((StatusCode::CONFLICT, "nothing measured yet".into()));
        }
        st.state = "applied".into();
        st.results.iter().filter_map(|r| r.late_ms.map(|l| (r.name.clone(), l))).collect()
    };
    if list.is_empty() {
        return Err((StatusCode::CONFLICT, "no output was heard".into()));
    }
    a.engine.send(Cmd::SetMeasured(list));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    Ok(Json(a.engine.snapshot()))
}

#[derive(Deserialize)]
struct ForceSyncReq {
    name: String,
    on: bool,
}

async fn set_force_sync(State(e): State<Engine>, Json(r): Json<ForceSyncReq>) -> Json<Snapshot> {
    e.send(Cmd::SetForceSync { name: r.name, on: r.on });
    Json(e.snapshot())
}

#[derive(Deserialize)]
struct MasterReq {
    volume: f32,
    muted: bool,
}

async fn set_master(State(e): State<Engine>, Json(r): Json<MasterReq>) -> Json<Snapshot> {
    e.send(Cmd::SetMaster { volume: r.volume, muted: r.muted });
    Json(e.snapshot())
}

#[derive(Deserialize)]
struct BoostReq {
    allow: bool,
}

async fn set_boost(State(e): State<Engine>, Json(r): Json<BoostReq>) -> Json<Snapshot> {
    e.send(Cmd::SetBoost(r.allow));
    Json(e.snapshot())
}

#[derive(Deserialize)]
struct MasterSourceReq {
    key: String,
}

async fn set_master_source(State(e): State<Engine>, Json(r): Json<MasterSourceReq>) -> Json<Snapshot> {
    e.send(Cmd::SetMasterSource(r.key));
    Json(e.snapshot())
}

#[derive(Deserialize)]
struct LaneReq {
    output: String,
    key: String,
    volume: f32,
    delay_ms: f32,
}

async fn set_lane(State(e): State<Engine>, Json(r): Json<LaneReq>) -> Json<Snapshot> {
    let lane = crate::settings::LaneSettings { volume: r.volume, delay_ms: r.delay_ms };
    e.send(Cmd::SetLane { output: r.output, key: r.key, lane });
    Json(e.snapshot())
}

#[derive(Deserialize)]
struct OnReq {
    on: bool,
}

async fn set_extra_boost(State(e): State<Engine>, Json(r): Json<OnReq>) -> Json<Snapshot> {
    e.send(Cmd::SetExtraBoost(r.on));
    Json(e.snapshot())
}

#[derive(Deserialize)]
struct QualityReq {
    high: bool,
}

async fn set_quality(State(e): State<Engine>, Json(r): Json<QualityReq>) -> Json<Snapshot> {
    e.send(Cmd::SetQuality { high: r.high });
    Json(e.snapshot())
}

async fn set_limiter(State(e): State<Engine>, Json(r): Json<OnReq>) -> Json<Snapshot> {
    e.send(Cmd::SetLimiter(r.on));
    Json(e.snapshot())
}

// ---------------------------------------------------------------------------
// Wi-Fi listeners

#[derive(Deserialize)]
struct ListenQuery {
    id: String,
    #[serde(default)]
    name: String,
    /// "opus" (small, needs the decoder) or "pcm" (plain audio, the default
    /// for older pages).
    #[serde(default)]
    codec: String,
}

async fn listen_ws(
    ws: axum::extract::ws::WebSocketUpgrade,
    axum::extract::Query(q): axum::extract::Query<ListenQuery>,
    State(e): State<Engine>,
    State(h): State<Arc<Hosting>>,
    ConnectInfo(c): ConnectInfo<Conn>,
) -> axum::response::Response {
    // Listener ids come from the browser: keep them short and plain.
    let id: String = q.id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(40).collect();
    let name: String = q.name.chars().take(60).collect();
    let opus = q.codec == "opus";
    ws.on_upgrade(move |socket| listener_session(socket, e, h, c, id, name, opus))
}

/// Messages a listener sends (text, JSON).
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum FromListener {
    /// Clock sync: `t` is the listener's own clock, echoed back.
    Ping { t: f64 },
    Stats(crate::net::ListenerStats),
    Name { name: String },
    /// Its own volume (the phone app's slider). A listener can only change
    /// itself: this arrives on its own connection.
    Volume { volume: f32, #[serde(default)] muted: bool },
    /// Stutter diagnostics (see Diag in listen.js).
    Diag(serde_json::Value),
}

async fn listener_session(socket: axum::extract::ws::WebSocket, e: Engine, h: Arc<Hosting>, c: Conn, id: String, name: String, opus: bool) {
    use axum::extract::ws::Message;
    use futures_util::{SinkExt, StreamExt};
    use tokio::sync::broadcast::error::RecvError;

    if id.is_empty() {
        return;
    }
    let mut packets = e.listener_connect(&id, &name);
    let mut clicks = e.listener_clicks();
    let (mut tx, mut rx) = socket.split();
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(1000));

    let config = |e: &Engine| -> Message {
        let mut v = serde_json::to_value(e.listener_config(&id)).unwrap_or_default();
        v["type"] = "config".into();
        Message::Text(v.to_string().into())
    };

    loop {
        tokio::select! {
            p = packets.recv() => match p {
                Ok(pkt) => {
                    let bytes = if opus && !pkt.opus.is_empty() { pkt.opus } else { pkt.pcm };
                    if e.listener_config(&id).enabled {
                        let t0 = std::time::Instant::now();
                        if tx.send(Message::Binary(bytes)).await.is_err() {
                            break;
                        }
                        // A send that blocks means the device isn't taking data
                        // as fast as we send it (weak Wi-Fi, busy device).
                        let ms = t0.elapsed().as_millis();
                        if ms >= 50 {
                            crate::diag::log(&format!("listener:{id}"), "slow_send", serde_json::json!({ "ms": ms }));
                        }
                    }
                }
                Err(RecvError::Lagged(n)) => {
                    // This device fell so far behind that audio was dropped for it.
                    crate::diag::log(&format!("listener:{id}"), "hub_dropped_audio", serde_json::json!({ "messages": n, "ms": n * (crate::net::BATCH as u64) * 10 }));
                    continue;
                }
                Err(RecvError::Closed) => break,
            },
            m = rx.next() => match m {
                Some(Ok(Message::Text(t))) => match serde_json::from_str::<FromListener>(&t) {
                    Ok(FromListener::Ping { t }) => {
                        let pong = serde_json::json!({ "type": "pong", "t": t, "hub": crate::engine::hub_ms() });
                        if tx.send(Message::Text(pong.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Ok(FromListener::Stats(s)) => e.listener_report(&id, s),
                    Ok(FromListener::Name { name }) => e.send(Cmd::SetListenerName { id: id.clone(), name }),
                    Ok(FromListener::Volume { volume, muted }) if volume.is_finite() => {
                        e.send(Cmd::SetListenerVolume { id: id.clone(), volume, muted });
                    }
                    Ok(FromListener::Volume { .. }) => {}
                    Ok(FromListener::Diag(v)) => crate::diag::listener_report(&id, &name, v),
                    Err(_) => {}
                },
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => {}
            },
            c = clicks.recv() => {
                // Alignment chirp for this listener (see align.rs).
                if let Ok((who, at)) = c {
                    if who == id {
                        let m = serde_json::json!({ "type": "click", "at": at });
                        if tx.send(Message::Text(m.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
            _ = tick.tick() => {
                // Network switched off on the host: hang up.
                if !h.allows(&c.local) {
                    let _ = tx.send(Message::Close(None)).await;
                    break;
                }
                if tx.send(config(&e)).await.is_err() {
                    break;
                }
            }
        }
    }
    e.listener_disconnect(&id);
}

#[cfg(test)]
mod tests {
    use super::FromListener;

    #[test]
    fn listener_can_send_its_own_volume() {
        let m: FromListener = serde_json::from_str(r#"{"type":"volume","volume":0.6,"muted":true}"#).unwrap();
        assert!(matches!(m, FromListener::Volume { volume, muted: true } if (volume - 0.6).abs() < 1e-6));
        let m: FromListener = serde_json::from_str(r#"{"type":"volume","volume":1}"#).unwrap();
        assert!(matches!(m, FromListener::Volume { muted: false, .. }));
        assert!(serde_json::from_str::<FromListener>(r#"{"type":"volume"}"#).is_err());
    }
}
