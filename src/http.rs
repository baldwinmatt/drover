//! Loopback HTTP service: serves the web UI and proxies owner actions to the
//! hub daemon over its Unix socket. It holds no durable state of its own.

mod snapshot;

use crate::browser_login::Sessions;
use crate::daemon::{call, Request};
use axum::extract::{Path, Query, RawQuery, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

/// The browser page, assembled from the parts under `src/ui/` in this fixed
/// order: head, styles, body (which ends by opening the `<script>`), the script
/// parts (one classic global scope, so the order is the load order), then the
/// foot (which closes the script and the document).
const INDEX_PARTS: &[&str] = &[
    include_str!("ui/head.html"),
    include_str!("ui/styles.css"),
    include_str!("ui/body.html"),
    include_str!("ui/script-api.js"),
    include_str!("ui/script-state.js"),
    include_str!("ui/script-runs.js"),
    include_str!("ui/script-rail.js"),
    include_str!("ui/script-new-project.js"),
    include_str!("ui/script-detail.js"),
    include_str!("ui/script-lead.js"),
    include_str!("ui/script-prompts.js"),
    include_str!("ui/script-pane.js"),
    include_str!("ui/script-batch.js"),
    include_str!("ui/script-maps.js"),
    include_str!("ui/script-settings.js"),
    include_str!("ui/script-outcomes.js"),
    include_str!("ui/script-render.js"),
    include_str!("ui/script-data.js"),
    include_str!("ui/script-events.js"),
    include_str!("ui/foot.html"),
];

/// The assembled page before the build label is substituted, joined once.
fn index_template() -> &'static str {
    static INDEX: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    INDEX.get_or_init(|| INDEX_PARTS.concat())
}

fn index_html() -> String {
    index_template()
        .replace("{{BUILD_LABEL}}", env!("DROVER_BUILD_LABEL"))
        .replace("{{BUILD_CLASS}}", env!("DROVER_BUILD_CLASS"))
}

pub struct App {
    pub socket: PathBuf,
    pub token: String,
    cookie_name: String,
    sessions: Sessions,
    tickets: Arc<crate::browser_login::Tickets>,
    service: Option<(crate::paths::Layout, Option<String>)>,
}

type Shared = Arc<App>;

pub fn router(socket: PathBuf, token: String, port: u16) -> Router {
    router_with_tickets(
        socket,
        token,
        port,
        Arc::new(crate::browser_login::Tickets::default()),
    )
}

pub fn router_with_tickets(
    socket: PathBuf,
    token: String,
    port: u16,
    tickets: Arc<crate::browser_login::Tickets>,
) -> Router {
    build_router(socket, token, port, tickets, None)
}

pub fn router_with_service(
    socket: PathBuf,
    token: String,
    port: u16,
    tickets: Arc<crate::browser_login::Tickets>,
    layout: crate::paths::Layout,
    generation: Option<String>,
) -> Router {
    build_router(socket, token, port, tickets, Some((layout, generation)))
}

fn build_router(
    socket: PathBuf,
    token: String,
    port: u16,
    tickets: Arc<crate::browser_login::Tickets>,
    service: Option<(crate::paths::Layout, Option<String>)>,
) -> Router {
    let app: Shared = Arc::new(App {
        socket,
        token,
        cookie_name: format!("drover_session_{port}"),
        tickets,
        sessions: Sessions::default(),
        service,
    });
    let api = Router::new()
        .route("/session/activity", post(record_activity))
        .route("/logout", post(logout))
        .route("/logout-all", post(logout_everywhere))
        .route("/diagnostics/:id", get(diagnostics))
        .route("/authentication/:id", get(authentication_status))
        .route("/authentication/confirm", post(confirm_authentication))
        .route(
            "/authentication/confirm/:id",
            get(authentication_confirmation_status),
        )
        .route("/service", get(service_status))
        .route("/service/restart", post(restart_service))
        .route("/settings", get(get_settings).post(save_settings))
        .route("/snapshot", get(snapshot::snapshot))
        .route("/overview", get(overview))
        .route("/planning", get(planning))
        .route("/projects/:id/default-workstream", post(default_workstream))
        .route("/projects/:id/maps", post(register_map))
        .route("/maps/:id/refresh", post(refresh_map))
        .route("/maps/:id/gates", get(map_gates))
        .route("/maps/:id/lifecycle/preview", post(preview_map_lifecycle))
        .route("/maps/:id/lifecycle", post(apply_map_lifecycle))
        .route(
            "/maps/:id/retired/:ticket/release",
            post(release_retired_ticket),
        )
        .route("/maps/:id/decisions/:ticket", post(resolve_map_decision))
        .route(
            "/maps/:id/decisions/:ticket/prepare",
            post(prepare_map_decision),
        )
        .route(
            "/maps/:id/decisions/:ticket/requests/:request_id",
            get(map_decision_status),
        )
        .route("/source-launches/preview", post(preview_source))
        .route("/source-launches/batch-preview", post(preview_source_batch))
        .route("/source-launches/batch-row", post(rederive_batch_row))
        .route("/source-launches", post(launch_source))
        .route("/source-launches/:id", get(source_launch_status))
        .route("/artifacts", get(artifacts))
        .route("/artifacts/attach", post(attach_artifact))
        .route("/artifacts/:id/type", post(set_artifact_type))
        .route("/artifacts/:id/register-map", post(register_artifact_map))
        .route("/artifacts/:id/map-preview", post(preview_artifact_map))
        .route("/artifacts/:id/markview", post(open_markview))
        .route("/markview/:id/stop", post(stop_markview))
        .route("/attachments/:id/detach", post(detach_artifact))
        .route("/artifact-attention/:id/ack", post(acknowledge_artifact))
        .route("/attention/ack", post(ack_attention))
        .route("/projects/:id/github/watches", post(watch_repository))
        .route(
            "/projects/:id/github/watches/needs-you",
            post(count_watch_for_needs_you),
        )
        .route("/github/refresh", post(refresh_github))
        .route("/ledger", get(ledger))
        .route("/outcomes", get(outcomes))
        .route("/ledger/:id/delete", post(delete_ledger_event))
        .route("/projects", post(create_project))
        .route("/projects/:id/edit", post(edit_project))
        .route("/workstreams/:id/edit", post(edit_workstream))
        .route("/references/resolve", post(resolve_reference))
        .route("/projects/:id/execution", post(configure_project))
        .route(
            "/hosts/:id/directory",
            get(check_directory).post(create_directory),
        )
        .route("/projects/:id/workflows", post(save_workflow))
        .route("/workstreams/:id/preview", post(preview_workflow))
        .route("/workstreams/:id/history", get(workstream_history))
        .route("/workstreams/:id/workflow-runs", post(launch_workflow))
        .route("/workflow-launches/:id", get(workflow_launch_status))
        .route("/projects/:id/priority", post(set_project_priority))
        .route("/workstreams/:id/priority", post(set_workstream_priority))
        .route("/projects/:id/move", post(move_project))
        .route("/workstreams/:id/move", post(move_workstream))
        .route("/projects/:id/workstreams", post(create_workstream))
        .route("/panes", get(panes))
        .route("/host-warning/dismiss", post(dismiss_host_warning))
        .route("/run-summaries/v1", get(run_summaries))
        .route("/runs/:id/detail/v1", get(run_detail))
        .route("/runs/:id/summary/v1", get(run_summary))
        .route("/hosts", get(hosts))
        .route("/hosts/:id/dismiss", post(dismiss_host))
        .route("/hosts/:id/rebind", post(rebind_host))
        .route("/workstreams/:id/runs", post(launch_run))
        .route("/workstreams/:id/adopt", post(adopt_pane))
        .route("/runs/:id/focus", post(focus_run))
        .route("/runs/:id/screen", get(run_screen))
        .route("/runs/:id/input", post(run_input))
        .route("/runs/:id/name", post(name_run))
        .route("/deletions/preview", post(preview_deletion))
        .route("/deletions", post(delete_records))
        .route("/scopes/lifecycle", post(scope_lifecycle))
        .route("/runs/:id/controls", get(run_controls).post(control_run))
        .route("/runs/:id/continuations", get(continuations))
        .route(
            "/runs/:id/continuations/preview",
            post(preview_continuation),
        )
        .route("/continuation-requests", post(continue_run))
        .route("/continuation-requests/:id", get(continuation_status))
        .route("/runs/:id/auto-close/keep-open", post(keep_auto_close_open))
        .route("/runs/:id/auto-close/close-now", post(close_auto_close_now))
        .route(
            "/runs/:id/exited-approval/dismiss",
            post(dismiss_exited_approval),
        )
        .route(
            "/runs/:id/controls/still-running",
            post(confirm_control_running),
        )
        .route("/runs/:id/archive", post(archive_run))
        .route("/runs/:id/restore", post(restore_run))
        .route("/run-archive/candidates", get(archivable_runs))
        .route("/run-archive/preview", post(preview_archive_runs))
        .route("/run-archive", post(archive_runs))
        .route("/runs/:id/trust", post(decide_trust))
        .route(
            "/runs/:id/owner-prompts",
            get(owner_prompts).post(queue_owner_prompt),
        )
        .route(
            "/runs/:id/owner-prompts/:request_id/drop",
            post(drop_owner_prompt),
        )
        .route(
            "/runs/:id/owner-prompts/:request_id/edit",
            post(edit_owner_prompt),
        )
        .route(
            "/runs/:id/uncertainty/ack",
            post(acknowledge_uncertain_input),
        )
        .route("/questions", get(questions))
        .route("/questions/:id/answer", post(answer_question))
        .route("/questions/:id/dismiss", post(dismiss_question))
        .route("/question-batches/:id/answer", post(answer_question_batch))
        .route(
            "/question-batches/:id/dismiss",
            post(dismiss_question_batch),
        )
        .route_layer(middleware::from_fn_with_state(app.clone(), require_auth));
    Router::new()
        .route("/", get(|| async { Html(index_html()) }))
        .route(
            "/favicon.svg",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "image/svg+xml")],
                    include_str!("favicon.svg"),
                )
            }),
        )
        .route("/login", get(ticket_login))
        .route("/api/login", post(login))
        .route("/api/session", get(session))
        .nest("/api", api)
        .layer(middleware::from_fn(require_same_origin))
        .layer(middleware::from_fn(require_loopback_host))
        .layer(middleware::from_fn(forbid_framing))
        .with_state(app)
}

/// Forbid embedding any response in a frame (click-capture defence).
async fn forbid_framing(req: axum::extract::Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(
        header::X_FRAME_OPTIONS,
        header::HeaderValue::from_static("DENY"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        header::HeaderValue::from_static("frame-ancestors 'none'"),
    );
    response
}

/// Refuse a state-changing request that a page from another origin sent.
/// Browsers attach Origin and Sec-Fetch-Site to such requests; ports are not
/// part of SameSite, so the cookie alone cannot tell this origin from another
/// port on the same host name. A request with neither header is not a browser
/// cross-origin request and carries no ambient cookie risk.
async fn require_same_origin(
    headers: HeaderMap,
    req: axum::extract::Request,
    next: Next,
) -> Response {
    use axum::http::Method;
    let safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if !safe && !same_origin(&headers) {
        return (
            StatusCode::FORBIDDEN,
            "Drover only accepts changes from its own page",
        )
            .into_response();
    }
    next.run(req).await
}

fn same_origin(headers: &HeaderMap) -> bool {
    if let Some(site) = headers.get("sec-fetch-site") {
        if !matches!(site.to_str(), Ok("same-origin" | "none")) {
            return false;
        }
    }
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
    match (
        origin.to_str().ok().and_then(|o| o.strip_prefix("http://")),
        host,
    ) {
        (Some(origin), Some(host)) => origin.eq_ignore_ascii_case(host),
        _ => false,
    }
}

async fn diagnostics(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    forward(&app, Request::Diagnostics { host_id: id }).await
}

#[derive(Default, Deserialize)]
struct ServiceStatusQuery {
    request_id: Option<String>,
}

async fn service_status(
    State(app): State<Shared>,
    Query(query): Query<ServiceStatusQuery>,
) -> Response {
    let Some((layout, generation)) = &app.service else {
        return Json(
            json!({"service":null,"error":"This HTTP instance has no native service context"}),
        )
        .into_response();
    };
    let result = async {
        let receipt = query
            .request_id
            .as_deref()
            .map(|id| crate::service::restart_receipt(&layout.state, id))
            .transpose()?
            .flatten();
        let service = crate::service::status(layout, generation.as_deref()).await?;
        Ok::<_, anyhow::Error>((service, receipt))
    }
    .await;
    match result {
        Ok((service, receipt)) => {
            Json(json!({"service":service,"receipt":receipt})).into_response()
        }
        Err(error) => (
            StatusCode::CONFLICT,
            Json(json!({"error":error.to_string()})),
        )
            .into_response(),
    }
}

async fn restart_service(
    State(app): State<Shared>,
    Json(request): Json<crate::service::RestartRequest>,
) -> Response {
    let Some((layout, Some(generation))) = &app.service else {
        return (StatusCode::CONFLICT,Json(json!({"error":"This hub is not service-managed. Use drover service install/start explicitly."}))).into_response();
    };
    match crate::service::request_restart(layout, generation, request).await {
        Ok(receipt) => (StatusCode::ACCEPTED, Json(json!({"receipt":receipt}))).into_response(),
        Err(error) => (
            StatusCode::CONFLICT,
            Json(json!({"error":error.to_string()})),
        )
            .into_response(),
    }
}

/// Reject requests whose Host is not a loopback name (DNS-rebinding defence).
async fn require_loopback_host(
    headers: HeaderMap,
    req: axum::extract::Request,
    next: Next,
) -> Response {
    let allowed = headers
        .get(header::HOST)
        .and_then(|header| header.to_str().ok())
        .filter(|host| !host.contains('@'))
        .and_then(|host| host.parse::<axum::http::uri::Authority>().ok())
        .is_some_and(|authority| {
            let host = authority.host();
            // Only an optional ":port" may follow the host.
            let rest = &authority.as_str()[host.len()..];
            if !rest.is_empty() && (!rest.starts_with(':') || authority.port().is_none()) {
                return false;
            }
            let name = host.strip_suffix('.').unwrap_or(host);
            name.eq_ignore_ascii_case("localhost")
                || host
                    .strip_prefix('[')
                    .and_then(|ip| ip.strip_suffix(']'))
                    .unwrap_or(host)
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        });
    if allowed {
        next.run(req).await
    } else {
        (
            StatusCode::FORBIDDEN,
            "Drover only answers on loopback host names",
        )
            .into_response()
    }
}

/// Every value offered under the session cookie's name. Another page on this
/// host can plant a same-named cookie with a longer Path that browsers list
/// first, so any live session among them must authenticate.
fn cookie_values<'a>(
    headers: &'a HeaderMap,
    cookie_name: &'a str,
) -> impl Iterator<Item = &'a str> + 'a {
    headers
        .get_all(header::COOKIE)
        .iter()
        .flat_map(|header| header.as_bytes().split(|byte| *byte == b';'))
        .filter_map(|pair| std::str::from_utf8(pair).ok()?.trim().split_once('='))
        .filter(move |(name, _)| *name == cookie_name)
        .map(|(_, value)| value)
}

fn is_authed(app: &App, headers: &HeaderMap) -> bool {
    let now = SystemTime::now();
    cookie_values(headers, &app.cookie_name).any(|id| app.sessions.live(id, now))
}

async fn require_auth(
    State(app): State<Shared>,
    req: axum::extract::Request,
    next: Next,
) -> Response {
    if is_authed(&app, req.headers()) {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "not authenticated"})),
        )
            .into_response()
    }
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

#[derive(Deserialize)]
struct Login {
    token: String,
}

async fn login(State(app): State<Shared>, Json(body): Json<Login>) -> Response {
    if !ct_eq(body.token.trim(), &app.token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "invalid token"})),
        )
            .into_response();
    }
    session_response(&app, Json(json!({"ok": true})).into_response())
}

#[derive(Deserialize)]
struct TicketLogin {
    ticket: String,
}

async fn ticket_login(State(app): State<Shared>, Query(body): Query<TicketLogin>) -> Response {
    let mut response = axum::response::Redirect::to("/").into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if app.tickets.redeem(&body.ticket) {
        session_response(&app, response)
    } else {
        // Redirect also removes rejected/expired credentials from the URL.
        response
    }
}

fn session_cookie(app: &App, value: &str) -> String {
    format!(
        "{}={value}; HttpOnly; SameSite=Strict; Path=/",
        app.cookie_name
    )
}

fn session_response(app: &App, mut resp: Response) -> Response {
    let sid = app.sessions.open(SystemTime::now());
    let cookie = session_cookie(app, &sid);
    resp.headers_mut()
        .insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap());
    resp.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_static("drover_session=; Max-Age=0; HttpOnly; SameSite=Strict; Path=/"),
    );
    resp
}

async fn session(State(app): State<Shared>, headers: HeaderMap) -> Json<Value> {
    Json(json!({"authenticated": is_authed(&app, &headers)}))
}

/// The page calls this on the owner's own input. No other request counts as
/// activity.
async fn record_activity(State(app): State<Shared>, headers: HeaderMap) -> Json<Value> {
    let now = SystemTime::now();
    for id in cookie_values(&headers, &app.cookie_name) {
        app.sessions.touch(id, now);
    }
    Json(json!({"ok": true}))
}

async fn logout(State(app): State<Shared>, headers: HeaderMap) -> Response {
    for id in cookie_values(&headers, &app.cookie_name) {
        app.sessions.end(id);
    }
    signed_out(&app)
}

/// End every browser's session and any sign-in link not yet used. The login
/// token stays valid.
async fn logout_everywhere(State(app): State<Shared>) -> Response {
    app.tickets.revoke_all();
    app.sessions.end_all();
    signed_out(&app)
}

fn signed_out(app: &App) -> Response {
    let cookie = format!("{}; Max-Age=0", session_cookie(app, ""));
    ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true}))).into_response()
}

/// A 400 with the standard `{"ok": false, "error": ...}` body.
fn bad_request(error: impl std::fmt::Display) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"ok": false, "error": error.to_string()})),
    )
        .into_response()
}

/// Forward to the daemon; map transport failure to 502 and daemon-reported
/// errors to 400.
async fn forward(app: &App, req: Request) -> Response {
    match call(&app.socket, &req).await {
        Ok(v) if v.get("ok") == Some(&Value::Bool(true)) => Json(v).into_response(),
        Ok(v) => (StatusCode::BAD_REQUEST, Json(v)).into_response(),
        Err(e) => unreachable_hub(e),
    }
}

fn unreachable_hub(error: anyhow::Error) -> Response {
    (StatusCode::BAD_GATEWAY, Json(error_body(&error))).into_response()
}

fn error_body(error: &anyhow::Error) -> Value {
    json!({"ok": false, "error": format!("{error:#}")})
}

#[derive(Deserialize)]
struct AuthenticationQuery {
    #[serde(default)]
    force: bool,
}
async fn authentication_status(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<AuthenticationQuery>,
) -> Response {
    forward(
        &app,
        Request::AuthenticationStatus {
            host_id: id,
            force: q.force,
        },
    )
    .await
}
#[derive(Deserialize)]
struct AuthenticationConfirm {
    confirmation_id: String,
}
async fn confirm_authentication(
    State(app): State<Shared>,
    Json(body): Json<AuthenticationConfirm>,
) -> Response {
    forward(
        &app,
        Request::ConfirmAuthentication {
            confirmation_id: body.confirmation_id,
        },
    )
    .await
}

async fn authentication_confirmation_status(
    State(app): State<Shared>,
    Path(id): Path<String>,
) -> Response {
    forward(
        &app,
        Request::AuthenticationConfirmationStatus {
            confirmation_id: id,
        },
    )
    .await
}

async fn overview(State(app): State<Shared>) -> Response {
    forward(&app, Request::Overview).await
}
async fn panes(State(app): State<Shared>) -> Response {
    forward(&app, Request::Panes).await
}

async fn hosts(State(app): State<Shared>) -> Response {
    forward(&app, Request::Hosts).await
}
#[derive(Deserialize)]
struct RemoteDismissBody {
    outage: u64,
}
#[derive(Deserialize)]
struct RebindHostBody {
    spoke_id: String,
}
async fn dismiss_host(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<RemoteDismissBody>,
) -> Response {
    forward(
        &app,
        Request::DismissHost {
            host_id: id,
            outage: body.outage,
        },
    )
    .await
}
async fn rebind_host(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<RebindHostBody>,
) -> Response {
    forward(
        &app,
        Request::RebindHost {
            host_id: id,
            spoke_id: body.spoke_id,
        },
    )
    .await
}

#[derive(Deserialize)]
struct LaunchBody {
    #[serde(default)]
    agent_kind: Option<crate::state::AgentKind>,
    cwd: String,
    #[serde(default)]
    cli: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    host: Option<String>,
}

async fn launch_run(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<LaunchBody>,
) -> Response {
    forward(
        &app,
        Request::LaunchRun {
            agent_kind: b.agent_kind,
            workstream_id: id,
            cwd: b.cwd,
            cli: b.cli,
            prompt: b.prompt,
            host: b.host,
        },
    )
    .await
}

#[derive(Deserialize)]
struct AdoptBody {
    #[serde(default)]
    agent_kind: Option<crate::state::AgentKind>,
    pane_id: String,
}

async fn adopt_pane(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<AdoptBody>,
) -> Response {
    forward(
        &app,
        Request::AdoptPane {
            agent_kind: b.agent_kind,
            workstream_id: id,
            pane_id: b.pane_id,
        },
    )
    .await
}

#[derive(Deserialize)]
struct ConfirmControlBody {
    request_id: String,
    expected: crate::run_controls::Identity,
}
async fn confirm_control_running(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<ConfirmControlBody>,
) -> Response {
    forward(
        &app,
        Request::ConfirmControlRunning {
            run_id: id,
            request_id: b.request_id,
            expected: b.expected,
        },
    )
    .await
}
#[derive(Deserialize)]
struct DismissExitedBody {
    expected_exited_ms: u64,
}
async fn dismiss_exited_approval(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<DismissExitedBody>,
) -> Response {
    forward(
        &app,
        Request::DismissExitedApproval {
            run_id: id,
            expected_exited_ms: b.expected_exited_ms,
        },
    )
    .await
}
#[derive(Deserialize)]
struct AutoCloseBody {
    expected_started_ms: u64,
}
async fn keep_auto_close_open(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<AutoCloseBody>,
) -> Response {
    forward(
        &app,
        Request::KeepAutoCloseOpen {
            run_id: id,
            expected_started_ms: b.expected_started_ms,
        },
    )
    .await
}
async fn close_auto_close_now(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<AutoCloseBody>,
) -> Response {
    forward(
        &app,
        Request::CloseAutoCloseNow {
            run_id: id,
            expected_started_ms: b.expected_started_ms,
        },
    )
    .await
}
async fn run_controls(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    forward(&app, Request::RunControls { run_id: id }).await
}
#[derive(Deserialize)]
struct ControlBody {
    request_id: String,
    action: crate::run_controls::Action,
    expected: crate::run_controls::Identity,
}
async fn control_run(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<ControlBody>,
) -> Response {
    forward(
        &app,
        Request::ControlRun {
            run_id: id,
            request_id: b.request_id,
            action: b.action,
            expected: b.expected,
        },
    )
    .await
}

#[derive(Deserialize)]
struct RunNameBody {
    agent_kind: crate::state::AgentKind,
    custom_name: Option<String>,
}
async fn name_run(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<RunNameBody>,
) -> Response {
    forward(
        &app,
        Request::NameRun {
            run_id: id,
            agent_kind: b.agent_kind,
            custom_name: b.custom_name,
        },
    )
    .await
}

#[derive(Deserialize)]
struct DeletionTargetBody {
    target: crate::deletion::Target,
}
#[derive(Deserialize)]
struct DeleteRecordsBody {
    expected: crate::deletion::Preview,
    confirmation: String,
}
async fn preview_deletion(
    State(app): State<Shared>,
    Json(b): Json<DeletionTargetBody>,
) -> Response {
    forward(&app, Request::PreviewDeletion { target: b.target }).await
}
async fn delete_records(State(app): State<Shared>, Json(b): Json<DeleteRecordsBody>) -> Response {
    forward(
        &app,
        Request::DeleteRecords {
            expected: Box::new(b.expected),
            confirmation: b.confirmation,
        },
    )
    .await
}

#[derive(Deserialize)]
struct ScopeLifecycleBody {
    scope: crate::lifecycle::Scope,
    archived: bool,
    /// Keys of the warnings the owner confirmed.
    #[serde(default)]
    acknowledged: Vec<String>,
}
async fn scope_lifecycle(State(app): State<Shared>, Json(b): Json<ScopeLifecycleBody>) -> Response {
    forward(
        &app,
        Request::SetScopeArchived {
            scope: b.scope,
            archived: b.archived,
            acknowledged: b.acknowledged,
        },
    )
    .await
}

#[derive(Deserialize)]
struct ArchivableRunsQuery {
    search: Option<String>,
}
async fn archivable_runs(
    State(app): State<Shared>,
    Query(q): Query<ArchivableRunsQuery>,
) -> Response {
    forward(&app, Request::ArchivableRunsV1 { search: q.search }).await
}
#[derive(Deserialize)]
struct PreviewArchiveBody {
    run_ids: Vec<String>,
}
async fn preview_archive_runs(
    State(app): State<Shared>,
    Json(b): Json<PreviewArchiveBody>,
) -> Response {
    forward(&app, Request::PreviewArchiveRuns { run_ids: b.run_ids }).await
}
#[derive(Deserialize)]
struct BulkArchiveBody {
    runs: Vec<crate::lifecycle::ConfirmedArchive>,
}
async fn archive_runs(State(app): State<Shared>, Json(b): Json<BulkArchiveBody>) -> Response {
    forward(&app, Request::ArchiveRuns { runs: b.runs }).await
}

#[derive(Deserialize)]
struct ArchiveBody {
    /// Keys of the warnings the owner confirmed.
    #[serde(default)]
    acknowledged: Vec<String>,
}
async fn archive_run(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<ArchiveBody>,
) -> Response {
    forward(
        &app,
        Request::ArchiveRun {
            run_id: id,
            acknowledged: b.acknowledged,
        },
    )
    .await
}
async fn continuations(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    forward(&app, Request::Continuations { run_id: id }).await
}
#[derive(Deserialize)]
struct ContinuationAction {
    action: crate::continuation::Action,
}
async fn preview_continuation(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<ContinuationAction>,
) -> Response {
    forward(
        &app,
        Request::PreviewContinuation {
            run_id: id,
            action: b.action,
        },
    )
    .await
}
#[derive(Deserialize)]
struct ContinueBody {
    request_id: String,
    expected: crate::continuation::Preview,
}
async fn continue_run(State(app): State<Shared>, Json(b): Json<ContinueBody>) -> Response {
    forward(
        &app,
        Request::ContinueRun {
            request_id: b.request_id,
            expected: Box::new(b.expected),
        },
    )
    .await
}
async fn continuation_status(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    forward(&app, Request::ContinuationStatus { request_id: id }).await
}

async fn restore_run(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    forward(&app, Request::RestoreRun { run_id: id }).await
}

async fn focus_run(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    forward(&app, Request::FocusRun { run_id: id }).await
}

/// A screen may show secrets, so no cache keeps a copy.
async fn run_screen(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    let response = forward(&app, Request::ReadScreen { run_id: id }).await;
    ([(header::CACHE_CONTROL, "no-store")], response).into_response()
}

#[derive(Deserialize)]
struct InputBody {
    identity: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    keys: Vec<String>,
}
async fn run_input(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<InputBody>,
) -> Response {
    forward(
        &app,
        Request::SendPaneInput {
            run_id: id,
            identity: b.identity,
            text: b.text,
            keys: b.keys,
        },
    )
    .await
}

#[derive(Deserialize)]
struct NameBody {
    name: String,
    #[serde(default)]
    slug: Option<String>,
}

#[derive(Deserialize)]
struct ProjectBody {
    name: String,
    #[serde(default)]
    slug: Option<String>,
    #[serde(flatten)]
    setup: crate::state::ProjectSetup,
}

async fn create_project(State(app): State<Shared>, Json(b): Json<ProjectBody>) -> Response {
    forward(
        &app,
        Request::CreateProject {
            name: b.name,
            slug: b.slug,
            setup: b.setup,
        },
    )
    .await
}

#[derive(Deserialize)]
struct DirectoryQuery {
    path: String,
}
async fn check_directory(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<DirectoryQuery>,
) -> Response {
    forward(
        &app,
        Request::CheckDirectory {
            host_id: id,
            path: q.path,
        },
    )
    .await
}

#[derive(Deserialize)]
struct DirectoryBody {
    path: String,
    #[serde(default)]
    git_init: bool,
}
async fn create_directory(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<DirectoryBody>,
) -> Response {
    forward(
        &app,
        Request::CreateDirectory {
            host_id: id,
            path: b.path,
            git_init: b.git_init,
        },
    )
    .await
}
async fn create_workstream(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<NameBody>,
) -> Response {
    forward(
        &app,
        Request::CreateWorkstream {
            project_id: id,
            name: b.name,
            slug: b.slug,
        },
    )
    .await
}

#[derive(Deserialize)]
struct EditNameBody {
    name: String,
    slug: String,
}
async fn edit_project(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<EditNameBody>,
) -> Response {
    forward(
        &app,
        Request::EditProject {
            project_id: id,
            name: b.name,
            slug: b.slug,
        },
    )
    .await
}
async fn edit_workstream(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<EditNameBody>,
) -> Response {
    forward(
        &app,
        Request::EditWorkstream {
            workstream_id: id,
            name: b.name,
            slug: b.slug,
        },
    )
    .await
}
#[derive(Deserialize)]
struct ReferenceBody {
    reference: String,
}
async fn resolve_reference(State(app): State<Shared>, Json(b): Json<ReferenceBody>) -> Response {
    forward(
        &app,
        Request::ResolveReference {
            reference: b.reference,
        },
    )
    .await
}

async fn questions(State(app): State<Shared>) -> Response {
    forward(&app, Request::Questions).await
}

async fn dismiss_question(State(app): State<Shared>, Path(question_id): Path<String>) -> Response {
    forward(&app, Request::DismissQuestion { question_id }).await
}

async fn dismiss_question_batch(
    State(app): State<Shared>,
    Path(batch_id): Path<String>,
) -> Response {
    forward(&app, Request::DismissQuestionBatch { batch_id }).await
}

async fn answer_question_batch(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(submission): Json<crate::state::BatchSubmission>,
) -> Response {
    forward(
        &app,
        Request::AnswerQuestionBatch {
            batch_id: id,
            submission,
        },
    )
    .await
}

#[derive(Deserialize)]
struct AnswerBody {
    answer: String,
}

async fn answer_question(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<AnswerBody>,
) -> Response {
    forward(
        &app,
        Request::AnswerQuestion {
            question_id: id,
            answer: b.answer,
        },
    )
    .await
}

#[derive(Deserialize)]
struct PriorityBody {
    priority: crate::state::Priority,
}

async fn set_project_priority(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<PriorityBody>,
) -> Response {
    forward(
        &app,
        Request::SetProjectPriority {
            project_id: id,
            priority: b.priority,
        },
    )
    .await
}

async fn set_workstream_priority(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<PriorityBody>,
) -> Response {
    forward(
        &app,
        Request::SetWorkstreamPriority {
            workstream_id: id,
            priority: b.priority,
        },
    )
    .await
}

#[derive(Deserialize)]
struct MoveBody {
    direction: crate::state::Direction,
}

async fn move_project(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<MoveBody>,
) -> Response {
    forward(
        &app,
        Request::MoveProject {
            project_id: id,
            direction: b.direction,
        },
    )
    .await
}

async fn move_workstream(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<MoveBody>,
) -> Response {
    forward(
        &app,
        Request::MoveWorkstream {
            workstream_id: id,
            direction: b.direction,
        },
    )
    .await
}

#[derive(Deserialize)]
struct UncertaintyBody {
    expected: Vec<String>,
}
async fn acknowledge_uncertain_input(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<UncertaintyBody>,
) -> Response {
    forward(
        &app,
        Request::AcknowledgeUncertainInput {
            run_id: id,
            expected: body.expected,
        },
    )
    .await
}
async fn owner_prompts(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    forward(&app, Request::OwnerPrompts { run_id: id }).await
}
/// The owner endpoint carries no origin: every prompt it queues is an owner prompt.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerPromptBody {
    request_id: String,
    content: String,
}
async fn queue_owner_prompt(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<OwnerPromptBody>,
) -> Response {
    forward(
        &app,
        Request::QueueOwnerPrompt {
            run_id: id,
            request_id: b.request_id,
            content: b.content,
        },
    )
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditPromptBody {
    content: String,
}
async fn edit_owner_prompt(
    State(app): State<Shared>,
    Path((id, request_id)): Path<(String, String)>,
    Json(b): Json<EditPromptBody>,
) -> Response {
    forward(
        &app,
        Request::EditOwnerPrompt {
            run_id: id,
            request_id,
            content: b.content,
        },
    )
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyBody {}
async fn drop_owner_prompt(
    State(app): State<Shared>,
    Path((id, request_id)): Path<(String, String)>,
    Json(_): Json<EmptyBody>,
) -> Response {
    forward(
        &app,
        Request::DropOwnerPrompt {
            run_id: id,
            request_id,
        },
    )
    .await
}

#[derive(Deserialize)]
struct TrustBody {
    request_id: String,
    allow: bool,
}
async fn decide_trust(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<TrustBody>,
) -> Response {
    forward(
        &app,
        Request::DecideTrust {
            run_id: id,
            request_id: b.request_id,
            allow: b.allow,
        },
    )
    .await
}

#[derive(Deserialize)]
struct ExecutionBody {
    default_host: Option<String>,
    checkouts: std::collections::BTreeMap<String, String>,
}
async fn configure_project(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<ExecutionBody>,
) -> Response {
    forward(
        &app,
        Request::ConfigureProject {
            project_id: id,
            default_host: b.default_host,
            checkouts: b.checkouts,
        },
    )
    .await
}
#[derive(Deserialize)]
struct WorkflowBody {
    workflow_id: Option<String>,
    #[serde(flatten)]
    fields: crate::workflow::WorkflowFields,
}
async fn save_workflow(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<WorkflowBody>,
) -> Response {
    forward(
        &app,
        Request::SaveWorkflow {
            project_id: id,
            workflow_id: b.workflow_id,
            fields: b.fields,
        },
    )
    .await
}
async fn preview_workflow(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(options): Json<crate::workflow::LaunchOptions>,
) -> Response {
    forward(
        &app,
        Request::PreviewWorkflow {
            workstream_id: id,
            options,
        },
    )
    .await
}
#[derive(Deserialize)]
struct WorkflowLaunchBody {
    request_id: String,
    options: crate::workflow::LaunchOptions,
    expected: crate::workflow::EffectiveLaunch,
}
async fn launch_workflow(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<WorkflowLaunchBody>,
) -> Response {
    forward(
        &app,
        Request::LaunchWorkflow {
            request_id: b.request_id,
            workstream_id: id,
            options: b.options,
            expected: Box::new(b.expected),
        },
    )
    .await
}

async fn workflow_launch_status(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    forward(&app, Request::WorkflowLaunchStatus { request_id: id }).await
}

#[derive(Deserialize)]
struct DismissHostBody {
    outage_id: String,
}
async fn dismiss_host_warning(
    State(app): State<Shared>,
    Json(b): Json<DismissHostBody>,
) -> Response {
    forward(
        &app,
        Request::DismissHostWarning {
            outage_id: b.outage_id,
        },
    )
    .await
}

async fn artifacts(State(app): State<Shared>) -> Response {
    forward(&app, Request::Artifacts).await
}
#[derive(Deserialize)]
struct AttachBody {
    scope: crate::artifacts::AttachmentScope,
    reference: Option<crate::artifacts::ArtifactReference>,
    artifact_id: Option<String>,
    group: Option<crate::artifacts::ArtifactGroup>,
    #[serde(default)]
    title: String,
}
async fn attach_artifact(State(app): State<Shared>, Json(b): Json<AttachBody>) -> Response {
    forward(
        &app,
        Request::AttachArtifact {
            scope: b.scope,
            reference: b.reference,
            artifact_id: b.artifact_id,
            group: b.group,
            title: b.title,
        },
    )
    .await
}
#[derive(Deserialize)]
struct ArtifactTypeBody {
    owner_override: Option<crate::artifacts::ArtifactType>,
}
async fn set_artifact_type(
    State(app): State<Shared>,
    Path(artifact_id): Path<String>,
    Json(b): Json<ArtifactTypeBody>,
) -> Response {
    forward(
        &app,
        Request::SetArtifactType {
            artifact_id,
            owner_override: b.owner_override,
        },
    )
    .await
}
#[derive(Deserialize)]
struct ArtifactMapPreviewBody {
    project_id: String,
}
async fn preview_artifact_map(
    State(app): State<Shared>,
    Path(artifact_id): Path<String>,
    Json(b): Json<ArtifactMapPreviewBody>,
) -> Response {
    forward(
        &app,
        Request::PreviewArtifactMap {
            artifact_id,
            project_id: b.project_id,
        },
    )
    .await
}
#[derive(Deserialize)]
struct ArtifactMapBody {
    project_id: String,
    checkout: String,
    path: String,
}
async fn register_artifact_map(
    State(app): State<Shared>,
    Path(artifact_id): Path<String>,
    Json(b): Json<ArtifactMapBody>,
) -> Response {
    forward(
        &app,
        Request::RegisterArtifactMap {
            artifact_id,
            project_id: b.project_id,
            checkout: b.checkout,
            path: b.path,
        },
    )
    .await
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct OpenMarkviewBody {
    #[serde(default)]
    review: bool,
}
async fn open_markview(
    State(app): State<Shared>,
    Path(artifact_id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let review = if body.is_empty() {
        false
    } else {
        match serde_json::from_slice::<OpenMarkviewBody>(&body) {
            Ok(b) => b.review,
            Err(e) => return bad_request(format!("invalid request body: {e}")),
        }
    };
    forward(
        &app,
        Request::OpenMarkview {
            artifact_id,
            review,
        },
    )
    .await
}
async fn stop_markview(State(app): State<Shared>, Path(session_id): Path<String>) -> Response {
    forward(&app, Request::StopMarkview { session_id }).await
}
#[derive(Deserialize)]
struct DetachBody {
    revision: u64,
}
async fn detach_artifact(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<DetachBody>,
) -> Response {
    forward(
        &app,
        Request::DetachArtifact {
            attachment_id: id,
            expected_revision: body.revision,
        },
    )
    .await
}
#[derive(Deserialize)]
struct AckAttentionBody {
    item_id: String,
    version: u64,
}
async fn ack_attention(State(app): State<Shared>, Json(b): Json<AckAttentionBody>) -> Response {
    forward(
        &app,
        Request::AckAttention {
            item_id: b.item_id,
            version: b.version,
        },
    )
    .await
}
async fn acknowledge_artifact(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    forward(&app, Request::AcknowledgeArtifact { attention_id: id }).await
}
#[derive(Deserialize)]
struct WatchBody {
    repository: String,
    owner_login: String,
    enabled: bool,
}
async fn watch_repository(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<WatchBody>,
) -> Response {
    forward(
        &app,
        Request::WatchRepository {
            project_id: id,
            repository: b.repository,
            owner_login: b.owner_login,
            enabled: b.enabled,
        },
    )
    .await
}
#[derive(Deserialize)]
struct CountWatchBody {
    repository: String,
    counted: bool,
}
async fn count_watch_for_needs_you(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<CountWatchBody>,
) -> Response {
    forward(
        &app,
        Request::CountWatchForNeedsYou {
            project_id: id,
            repository: b.repository,
            counted: b.counted,
        },
    )
    .await
}
async fn refresh_github(State(app): State<Shared>) -> Response {
    forward(&app, Request::RefreshGitHub).await
}
async fn ledger(State(app): State<Shared>) -> Response {
    forward(
        &app,
        Request::Ledger {
            workstream_id: None,
        },
    )
    .await
}
async fn map_gates(Path(map_id): Path<String>, State(app): State<Shared>) -> Response {
    forward(&app, Request::MapGates { map_id }).await
}
/// What agents did across runs, from the ledger alone. `since` is Unix
/// milliseconds; it is read from the raw query so a repeated or malformed one is
/// the same JSON 400 as any other bad value.
async fn outcomes(RawQuery(query): RawQuery, State(app): State<Shared>) -> Response {
    let now = crate::state::now_ms();
    let mut since = query
        .as_deref()
        .unwrap_or_default()
        .split('&')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (key == "since").then_some(value)
        });
    let (first, second) = (since.next(), since.next());
    let parsed = match second {
        Some(_) => Err(crate::outcomes::BAD_SINCE),
        None => crate::outcomes::parse_since(first, now),
    };
    match parsed {
        Ok(since_ms) => {
            forward(
                &app,
                Request::Outcomes {
                    since_ms,
                    until_ms: now,
                },
            )
            .await
        }
        Err(message) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": message})),
        )
            .into_response(),
    }
}
#[derive(Deserialize)]
struct HistoryQuery {
    cursor: Option<String>,
    report_day: Option<u64>,
}
async fn workstream_history(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Query(query): Query<HistoryQuery>,
) -> Response {
    forward(
        &app,
        Request::WorkstreamHistory {
            workstream_id: id,
            cursor: query.cursor,
            report_day: query.report_day,
        },
    )
    .await
}
async fn delete_ledger_event(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    forward(&app, Request::DeleteLedgerEvent { event_id: id }).await
}

async fn planning(State(app): State<Shared>) -> Response {
    forward(&app, Request::Planning).await
}
#[derive(Deserialize)]
struct DefaultWorkstreamBody {
    workstream_id: String,
}
async fn default_workstream(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<DefaultWorkstreamBody>,
) -> Response {
    forward(
        &app,
        Request::SetDefaultWorkstream {
            project_id: id,
            workstream_id: b.workstream_id,
        },
    )
    .await
}
#[derive(Deserialize)]
struct MapBody {
    map_id: Option<String>,
    host: String,
    path: String,
    workstream_id: Option<String>,
}
async fn register_map(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<MapBody>,
) -> Response {
    forward(
        &app,
        Request::RegisterMap {
            map_id: b.map_id,
            project_id: id,
            host: b.host,
            path: b.path,
            workstream_id: b.workstream_id,
        },
    )
    .await
}
#[derive(Deserialize)]
struct RetiredTicketBody {
    registration_revision: u64,
}
async fn release_retired_ticket(
    State(app): State<Shared>,
    Path((id, ticket)): Path<(String, u32)>,
    Json(body): Json<RetiredTicketBody>,
) -> Response {
    forward(
        &app,
        Request::ReleaseRetiredTicket {
            map_id: id,
            ticket,
            registration_revision: body.registration_revision,
        },
    )
    .await
}
#[derive(Deserialize)]
struct MapLifecyclePreviewBody {
    action: crate::planning::MapAction,
}
async fn preview_map_lifecycle(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<MapLifecyclePreviewBody>,
) -> Response {
    forward(
        &app,
        Request::PreviewMapLifecycle {
            map_id: id,
            action: body.action,
        },
    )
    .await
}
#[derive(Deserialize)]
struct MapLifecycleBody {
    action: crate::planning::MapAction,
    registration_revision: u64,
}
async fn apply_map_lifecycle(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<MapLifecycleBody>,
) -> Response {
    forward(
        &app,
        Request::ApplyMapLifecycle {
            map_id: id,
            action: body.action,
            registration_revision: body.registration_revision,
        },
    )
    .await
}
async fn refresh_map(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    forward(&app, Request::RefreshMap { map_id: id }).await
}
#[derive(Deserialize)]
struct MapDecisionBody {
    authority: crate::planning::DecisionAuthority,
    revision: String,
    request_id: String,
    answer: String,
}
async fn prepare_map_decision(
    State(app): State<Shared>,
    Path((id, ticket)): Path<(String, u32)>,
    Json(body): Json<MapDecisionBody>,
) -> Response {
    forward(
        &app,
        Request::PrepareMapDecision {
            map_id: id,
            ticket,
            authority: body.authority,
            revision: body.revision,
            request_id: body.request_id,
            answer: body.answer,
        },
    )
    .await
}
async fn map_decision_status(
    State(app): State<Shared>,
    Path((id, ticket, request_id)): Path<(String, u32, String)>,
) -> Response {
    forward(
        &app,
        Request::MapDecisionStatus {
            map_id: id,
            ticket,
            request_id,
        },
    )
    .await
}
async fn resolve_map_decision(
    State(app): State<Shared>,
    Path((id, ticket)): Path<(String, u32)>,
    Json(b): Json<MapDecisionBody>,
) -> Response {
    forward(
        &app,
        Request::ResolveMapDecision {
            map_id: id,
            ticket,
            authority: b.authority,
            revision: b.revision,
            request_id: b.request_id,
            answer: b.answer,
        },
    )
    .await
}
#[derive(Deserialize)]
struct SourcePreviewBody {
    request: crate::planning::SourceRequest,
    #[serde(default)]
    options: crate::planning::SourceOptions,
}
async fn preview_source(State(app): State<Shared>, Json(b): Json<SourcePreviewBody>) -> Response {
    forward(
        &app,
        Request::PreviewSource {
            request: b.request,
            options: b.options,
        },
    )
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceBatchBody {
    map_id: String,
    tickets: Vec<crate::planning::BatchTicket>,
    #[serde(default)]
    options: crate::planning::SourceOptions,
}
/// Batch bodies refuse unknown fields with a 400 naming the field, so a per-ticket
/// override Drover does not support is never silently ignored.
fn strict_body<T: serde::de::DeserializeOwned>(body: Value) -> Result<T, Response> {
    serde_json::from_value(body).map_err(bad_request)
}
async fn preview_source_batch(State(app): State<Shared>, Json(body): Json<Value>) -> Response {
    let b: SourceBatchBody = match strict_body(body) {
        Ok(b) => b,
        Err(refusal) => return refusal,
    };
    forward(
        &app,
        Request::PreviewSourceBatch {
            map_id: b.map_id,
            tickets: b.tickets,
            options: b.options,
        },
    )
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchRowBody {
    expected: crate::planning::SourcePreview,
    ticket_digest: String,
}
async fn rederive_batch_row(State(app): State<Shared>, Json(body): Json<Value>) -> Response {
    let b: BatchRowBody = match strict_body(body) {
        Ok(b) => b,
        Err(refusal) => return refusal,
    };
    forward(
        &app,
        Request::RederiveBatchRow {
            expected: Box::new(b.expected),
            ticket_digest: b.ticket_digest,
        },
    )
    .await
}
#[derive(Deserialize)]
struct SourceLaunchBody {
    request_id: String,
    expected: crate::planning::SourcePreview,
}
async fn launch_source(State(app): State<Shared>, Json(b): Json<SourceLaunchBody>) -> Response {
    forward(
        &app,
        Request::LaunchSource {
            request_id: b.request_id,
            expected: Box::new(b.expected),
        },
    )
    .await
}
async fn source_launch_status(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    forward(&app, Request::SourceLaunchStatus { request_id: id }).await
}

#[derive(Deserialize)]
struct RunPageQuery {
    #[serde(default)]
    attention: bool,
    workstream_id: Option<String>,
    host: Option<String>,
    map_id: Option<String>,
    search: Option<String>,
    #[serde(default)]
    unarchived: bool,
    sort: Option<crate::run_list::SortColumn>,
    #[serde(default)]
    descending: bool,
    cursor: Option<String>,
    limit: Option<usize>,
}
async fn run_summaries(State(app): State<Shared>, Query(q): Query<RunPageQuery>) -> Response {
    forward(
        &app,
        Request::RunSummariesV1 {
            filter: crate::run_list::RunFilter {
                attention: q.attention,
                workstream_id: q.workstream_id,
                host: q.host,
                map_id: q.map_id,
                search: q.search,
                ids: Vec::new(),
                unarchived: q.unarchived,
                sort: q.sort,
                descending: q.descending,
            },
            cursor: q.cursor,
            limit: q.limit,
        },
    )
    .await
}
async fn run_detail(State(app): State<Shared>, Path(run_id): Path<String>) -> Response {
    forward(&app, Request::RunDetailV1 { run_id }).await
}

async fn run_summary(State(app): State<Shared>, Path(run_id): Path<String>) -> Response {
    forward(&app, Request::RunSummaryV1 { run_id }).await
}

async fn get_settings(State(app): State<Shared>) -> Response {
    forward(&app, Request::Settings).await
}
#[derive(Deserialize)]
struct SaveSettingsBody {
    revision: u64,
    config: crate::settings::Config,
}
async fn save_settings(State(app): State<Shared>, Json(b): Json<SaveSettingsBody>) -> Response {
    forward(
        &app,
        Request::SaveSettings {
            revision: b.revision,
            config: b.config,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn refusal(response: Response) -> (StatusCode, String) {
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    /// The number that follows `before` in `text`, up to the first non-digit.
    fn number_after(text: &str, before: &str) -> usize {
        let start = text
            .find(before)
            .unwrap_or_else(|| panic!("missing `{before}`"))
            + before.len();
        let digits: String = text[start..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        digits
            .parse()
            .unwrap_or_else(|_| panic!("no number after `{before}`"))
    }

    /// The assembled page (src/ui/) and the owner docs hard-code limits the hub enforces; they must move together.
    #[test]
    fn ui_and_docs_state_the_queue_and_batch_limits_the_hub_enforces() {
        assert!(
            index_template().contains(&format!(
                ".length}} of {} waiting)</h4>",
                crate::state::DELIVERY_QUEUE_CAP
            )),
            "ui \"of N waiting\" vs DELIVERY_QUEUE_CAP"
        );
        assert_eq!(
            number_after(index_template(), "const dispatchBatchMax="),
            crate::planning::MAX_BATCH_ROWS,
            "ui dispatchBatchMax vs MAX_BATCH_ROWS"
        );
        assert!(
            include_str!("../docs/run-controls.md").contains(&format!(
                "At most {} owner prompts may be `queued` for a run",
                crate::state::DELIVERY_QUEUE_CAP
            )),
            "docs/run-controls.md queue limit vs DELIVERY_QUEUE_CAP"
        );
    }

    /// The owner confirms a build commander on the page's copy of the skill's limits.
    #[test]
    fn ui_states_what_a_build_commander_invocation_authorizes() {
        let skill = include_str!("../.agents/skills/build-commander/SKILL.md");
        let section = skill
            .split_once("## What the invocation authorizes")
            .and_then(|(_, rest)| rest.split_once("\n## "))
            .expect("the skill lists what it authorizes")
            .0;
        let (mut may, mut other) = (String::new(), Vec::new());
        for line in section.lines().filter(|line| !line.is_empty()) {
            let text = line.replace('`', "");
            match text.strip_prefix("- ") {
                Some(item) => may += &format!(" {},\n", serde_json::to_string(item).unwrap()),
                None => other.push(text),
            }
        }
        let [scope, never] = other.as_slice() else {
            panic!("the page shows one scope line and one Never paragraph: {other:?}");
        };
        let page = index_template();
        assert!(page.contains(&format!("<p>{scope}</p>")), "{scope}");
        let never = serde_json::to_string(never).unwrap();
        assert!(
            page.contains(&format!(
                "const COMMANDER_MAY=[\n{may}];\nconst COMMANDER_NEVER={never};"
            )),
            "the page's authorization differs from the skill's"
        );
    }

    /// The served page is made of every file under `src/ui/` and nothing else: a
    /// file left out of `INDEX_PARTS`, or text added to the page, changes the sum.
    #[test]
    fn assembled_page_holds_every_ui_source_file_and_nothing_else() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui");
        let page = index_template();
        let mut total = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let is_source = path
                .extension()
                .is_some_and(|ext| ["js", "css", "html"].iter().any(|e| ext == *e));
            if !is_source {
                continue;
            }
            let source = std::fs::read_to_string(&path).unwrap();
            assert!(
                page.contains(&source),
                "{} is not in the page",
                path.display()
            );
            total += source.len();
        }
        assert_eq!(page.len(), total);
    }

    #[tokio::test]
    async fn a_strict_body_refusal_is_a_400_with_the_error_text() {
        #[derive(Debug, Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Strict {
            #[allow(dead_code)]
            name: String,
        }
        let refused = strict_body::<Strict>(json!({"name": "a", "extra": 1})).unwrap_err();
        let (status, body) = refusal(refused).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body,
            r#"{"error":"unknown field `extra`, expected `name`","ok":false}"#
        );
    }

    #[tokio::test]
    async fn bad_request_is_a_400_with_the_error_text_for_text_and_displayed_errors() {
        let (status, body) = refusal(bad_request("needs \"anyway\"")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, r#"{"error":"needs \"anyway\"","ok":false}"#);
        let (status, body) = refusal(bad_request(format!("invalid request body: {}", 7))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, r#"{"error":"invalid request body: 7","ok":false}"#);
    }
}
