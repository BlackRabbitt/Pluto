use super::Service;
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response as HttpResponse},
    routing::{any, get, post},
};
use pluto::api::{Request, Response, write_message};
use serde::Serialize;
use std::{
    fs,
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::UnixStream as StdUnixStream,
    },
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{self, AsyncBufReadExt, BufReader, DuplexStream},
    net::UnixListener,
    sync::{Mutex, Semaphore},
    time::{sleep_until, timeout},
};

const LIMIT: usize = 256 * 1024;
const API_TIMEOUT: Duration = Duration::from_secs(30);
const TURN_TIMEOUT: Duration = Duration::from_secs(600);
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(120);

struct Web {
    service: Arc<Service>,
    turns: Semaphore,
    actions: Semaphore,
    cpu: Mutex<Option<CpuSample>>,
    memory: reqwest::Client,
}

pub(super) async fn start(service: Arc<Service>, path: &Path) {
    if let Err(error) = launch(service, path).await {
        eprintln!("Could not start Pluto Web: {error:#}");
    }
}

async fn launch(service: Arc<Service>, path: &Path) -> Result<()> {
    if let Ok(file) = fs::symlink_metadata(path) {
        ensure!(
            file.file_type().is_socket(),
            "Web socket path is not a socket"
        );
        match StdUnixStream::connect(path) {
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
                fs::remove_file(path)?;
            }
            _ => bail!("Web socket is already in use"),
        }
    }
    let app = routes(service)?;
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            eprintln!("Pluto Web stopped: {error}");
        }
    });
    Ok(())
}

fn routes(service: Arc<Service>) -> Result<Router> {
    let memory = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(API_TIMEOUT)
        .build()?;
    Ok(Router::new()
        .route(
            "/",
            get(|| async {
                asset(
                    "text/html; charset=utf-8",
                    include_bytes!("../web/index.html"),
                )
            }),
        )
        .route(
            "/app.css",
            get(|| async { asset("text/css; charset=utf-8", include_bytes!("../web/app.css")) }),
        )
        .route(
            "/app.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_bytes!("../web/app.js"),
                )
            }),
        )
        .route(
            "/markdown.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_bytes!("../web/markdown.js"),
                )
            }),
        )
        .route(
            "/chat-context.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_bytes!("../web/chat-context.js"),
                )
            }),
        )
        .route(
            "/chat-activity.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_bytes!("../web/chat-activity.js"),
                )
            }),
        )
        .route(
            "/chat-picker.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_bytes!("../web/chat-picker.js"),
                )
            }),
        )
        .route(
            "/pluto-icon.png",
            get(|| async { asset("image/png", include_bytes!("../web/pluto-icon.png")) }),
        )
        .route("/api/action", post(action))
        .route("/api/turn", get(upgrade))
        .route("/api/status", get(status))
        .route("/memory", get(memory_page))
        .route("/memory/{*path}", any(memory_page))
        .layer(DefaultBodyLimit::max(LIMIT))
        .layer(middleware::from_fn(browser_boundary))
        .with_state(Arc::new(Web {
            service,
            turns: Semaphore::new(1),
            actions: Semaphore::new(8),
            cpu: Mutex::new(None),
            memory,
        })))
}

fn asset(kind: &'static str, bytes: &'static [u8]) -> HttpResponse {
    ([(header::CONTENT_TYPE, kind)], bytes).into_response()
}

fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let entries = headers.get_all(name);
    let mut values = entries.iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn expected_origin(host: &str) -> Option<String> {
    let (name, port) = match host.split_once(':') {
        Some((name, port)) => (name, Some(port.parse::<u16>().ok().filter(|n| *n > 0)?)),
        None => (host, None),
    };
    if matches!(name, "127.0.0.1" | "localhost") {
        return Some(if let Some(p) = port.filter(|p| *p != 80) {
            format!("http://{name}:{p}")
        } else {
            format!("http://{name}")
        });
    }
    let tailnet = name.strip_suffix(".ts.net")?;
    let suffix = tailnet.split('.').collect::<Vec<_>>();
    (port.is_none_or(|p| p == 443)
        && suffix.len() >= 2
        && name.len() <= 253
        && suffix.iter().all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        }))
    .then(|| format!("https://{name}"))
}

async fn browser_boundary(req: axum::extract::Request, next: Next) -> HttpResponse {
    let host = single(req.headers(), "host").and_then(expected_origin);
    let origin = single(req.headers(), "origin");
    let path = req.uri().path();
    let memory = path == "/memory" || path.starts_with("/memory/");
    let origin_required =
        req.method() != Method::GET && req.method() != Method::HEAD || path == "/api/turn";
    // Serve strips client-supplied identity headers and adds them for signed-in tailnet users.
    // Funnel does not. This trusts only the Mac proxy on the other end of the SSH tunnel.
    let tailnet_without_identity = host
        .as_deref()
        .is_some_and(|origin| origin.starts_with("https://"))
        && single(req.headers(), "tailscale-user-login")
            .is_none_or(|value| value.trim().is_empty());
    if host.is_none()
        || tailnet_without_identity
        || ((origin_required || req.headers().contains_key("origin")) && origin != host.as_deref())
        || single(req.headers(), "sec-fetch-site") == Some("cross-site")
    {
        return (StatusCode::FORBIDDEN, "Use the same-origin Pluto Web URL.").into_response();
    }
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    let csp = if memory {
        "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"
    } else {
        "default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"
    };
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        header::HeaderValue::from_static(csp),
    );
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        header::HeaderValue::from_static("no-referrer"),
    );
    response
}

fn allowed_action(request: &Request) -> bool {
    matches!(
        request,
        Request::History
            | Request::OpenChat { .. }
            | Request::MoveChat { .. }
            | Request::ListSkillsAndMcpTools
            | Request::InspectSkill { .. }
            | Request::ModelCapabilities
            | Request::ModelSettings
            | Request::SaveModelSettings { .. }
            | Request::VmSettings
            | Request::SaveVmSettings { .. }
            | Request::SavedApprovals
            | Request::ForgetApproval { .. }
            | Request::BackgroundJobs { .. }
            | Request::SavedGoal { .. }
            | Request::SaveGoal { .. }
            | Request::SubmitGoal {
                scheduled_minute: None,
                ..
            }
            | Request::GoalRun { .. }
            | Request::ContinueGoalRun { .. }
            | Request::CancelGoalRun { .. }
            | Request::GoalSchedule { .. }
            | Request::SaveGoalSchedule { .. }
    )
}

async fn action(State(web): State<Arc<Web>>, Json(request): Json<Request>) -> HttpResponse {
    if !allowed_action(&request) {
        return (
            StatusCode::FORBIDDEN,
            "Action is not available in Pluto Web.",
        )
            .into_response();
    }
    let Ok(_permit) = web.actions.try_acquire() else {
        return (StatusCode::TOO_MANY_REQUESTS, "Pluto Web is busy.").into_response();
    };
    let result = timeout(API_TIMEOUT, call_api(&web.service, &request)).await;
    match result {
        Ok(Ok(response)) => Json(response).into_response(),
        Ok(Err(_)) => (StatusCode::BAD_GATEWAY, "Pluto VM API is unavailable.").into_response(),
        Err(_) => (
            StatusCode::GATEWAY_TIMEOUT,
            "Pluto VM API timed out. Check saved state before retrying.",
        )
            .into_response(),
    }
}

// Keep the browser on the same JSON session and service checks as the CLI,
// without opening another OS socket or sharing the general-purpose API listener.
fn session_stream(service: &Arc<Service>) -> DuplexStream {
    let (client, server) = io::duplex(16 * 1024);
    let service = Arc::clone(service);
    tokio::spawn(async move {
        let (input, mut output) = io::split(server);
        service
            .handle_io(&mut BufReader::new(input), &mut output)
            .await;
    });
    client
}

async fn call_api(service: &Arc<Service>, request: &Request) -> Result<Vec<Response>> {
    let (read, mut write) = io::split(session_stream(service));
    write_message(&mut write, request).await?;
    let mut lines = BufReader::new(read).lines();
    let mut responses = Vec::new();
    while let Some(line) = lines.next_line().await? {
        let response = serde_json::from_str::<Response>(&line)?;
        let terminal = matches!(response, Response::Complete | Response::Error { .. });
        responses.push(response);
        if terminal {
            return Ok(responses);
        }
        ensure!(responses.len() <= 8, "Unexpected number of API events");
    }
    bail!("API closed without a terminal event")
}

async fn upgrade(State(web): State<Arc<Web>>, ws: WebSocketUpgrade) -> HttpResponse {
    ws.max_message_size(LIMIT)
        .max_frame_size(LIMIT)
        .on_upgrade(move |mut ws| async move {
            if let Err(error) = chat(&web, &mut ws).await {
                let message = Response::Error {
                    message: error.to_string(),
                };
                let _ = timeout(Duration::from_secs(2), send_event(&mut ws, &message)).await;
            }
        })
}

async fn send_event(ws: &mut WebSocket, event: &Response) -> Result<()> {
    ws.send(Message::Text(serde_json::to_string(event)?.into()))
        .await?;
    Ok(())
}

async fn chat(web: &Web, ws: &mut WebSocket) -> Result<()> {
    let Some(Ok(Message::Text(first))) = timeout(Duration::from_secs(10), ws.recv()).await? else {
        bail!("Send one chat request to begin.")
    };
    let request = serde_json::from_str::<Request>(&first).context("Invalid chat request")?;
    ensure!(
        matches!(
            &request,
            Request::SendChat {
                desktop_packages: false,
                ..
            }
        ),
        "Only browser chat requests are accepted."
    );
    let _permit = web
        .turns
        .try_acquire()
        .context("A browser chat turn is already active")?;
    let (read, mut write) = io::split(session_stream(&web.service));
    write_message(&mut write, &request).await?;
    let mut lines = BufReader::new(read).lines();
    let mut pending = None;
    let mut deadline = tokio::time::Instant::now() + TURN_TIMEOUT;
    loop {
        tokio::select! {
            _ = sleep_until(deadline) => bail!("Turn timed out. Reopen saved history before retrying."),
            received = ws.recv() => {
                match received {
                    None | Some(Ok(Message::Close(_))) => return Ok(()),
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => (),
                    Some(Ok(Message::Text(text))) => {
                        let Ok(Request::Decision { id, accept, remember: None }) = serde_json::from_str::<Request>(&text) else {
                            bail!("Only a run-once or decline decision is accepted.")
                        };
                        ensure!(pending == Some(id), "Decision is not pending on this turn.");
                        pending = None;
                        deadline = tokio::time::Instant::now() + TURN_TIMEOUT;
                        write_message(&mut write, &Request::Decision { id, accept, remember: None }).await?;
                    }
                    _ => bail!("Unexpected browser message"),
                }
            }
            line = lines.next_line() => {
                let line = line?.context("The VM connection closed. Reopen saved history before retrying.")?;
                let event: Response = serde_json::from_str(&line)?;
                if let Response::Approval { id, .. } | Response::Retry { id, .. } = &event {
                    pending = Some(*id);
                    deadline = tokio::time::Instant::now() + APPROVAL_TIMEOUT;
                }
                let done = matches!(event, Response::Complete | Response::Error { .. });
                timeout(Duration::from_secs(10), send_event(ws, &event)).await??;
                if done { return Ok(()); }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct CpuSample {
    at: Instant,
    busy: u64,
    total: u64,
}

fn cpu_counters(stat: &str) -> Option<(u64, u64)> {
    let mut fields = stat.lines().next()?.split_whitespace();
    (fields.next()? == "cpu").then_some(())?;
    // guest and guest_nice are already included in user/nice.
    let values = fields
        .take(8)
        .map(str::parse::<u64>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .ok()?;
    if values.len() < 4 {
        return None;
    }
    let total = values
        .iter()
        .try_fold(0_u64, |sum, n| sum.checked_add(*n))?;
    let idle = values[3].checked_add(*values.get(4).unwrap_or(&0))?;
    Some((total.checked_sub(idle)?, total))
}

fn ram_bytes(meminfo: &str) -> Option<(u64, u64)> {
    let field = |key| -> Option<u64> {
        meminfo
            .lines()
            .find_map(|line| line.strip_prefix(key))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?
            .checked_mul(1024)
    };
    let total = field("MemTotal:")?;
    (total > 0).then_some((total.saturating_sub(field("MemAvailable:")?), total))
}

#[cfg(target_os = "linux")]
fn storage_counts(total_blocks: u64, free_blocks: u64, fragment_size: u64) -> Option<(u64, u64)> {
    let total = total_blocks.checked_mul(fragment_size)?;
    let used = total_blocks
        .checked_sub(free_blocks)?
        .checked_mul(fragment_size)?;
    (total > 0).then_some((used, total))
}

#[cfg(target_os = "linux")]
fn storage_bytes(path: &Path) -> Option<(u64, u64)> {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};

    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stats = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: path is a NUL-terminated C string; stats points to writable memory
    // of the right size and is only read after statvfs reports success.
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return None;
    }
    let stats = unsafe { stats.assume_init() };
    storage_counts(
        stats.f_blocks as u64,
        stats.f_bfree as u64,
        stats.f_frsize as u64,
    )
}

#[cfg(not(target_os = "linux"))]
fn storage_bytes(_path: &Path) -> Option<(u64, u64)> {
    None
}

#[derive(Serialize)]
struct VmStatus {
    cpu_percent: Option<f64>,
    ram_used: Option<u64>,
    ram_total: Option<u64>,
    storage_used: Option<u64>,
    storage_total: Option<u64>,
}

async fn status(State(web): State<Arc<Web>>) -> Json<VmStatus> {
    let settings = web.service.settings.clone();
    let (stat, meminfo, storage) = tokio::task::spawn_blocking(move || {
        (
            fs::read_to_string("/proc/stat").ok(),
            fs::read_to_string("/proc/meminfo").ok(),
            settings.parent().and_then(storage_bytes),
        )
    })
    .await
    .unwrap_or_default();
    let cpu_percent = if let Some((busy, total)) = stat.as_deref().and_then(cpu_counters) {
        let now = Instant::now();
        let mut previous = web.cpu.lock().await;
        let old = *previous;
        if old.is_none_or(|p| now.duration_since(p.at) >= Duration::from_millis(250)) {
            *previous = Some(CpuSample {
                at: now,
                busy,
                total,
            });
        }
        old.filter(|old| now.duration_since(old.at) <= Duration::from_secs(10))
            .and_then(|p| {
                let change = total.checked_sub(p.total)?;
                (change != 0).then_some(
                    (busy.checked_sub(p.busy)? as f64 * 100.0 / change as f64).clamp(0.0, 100.0),
                )
            })
    } else {
        None
    };
    let ram = meminfo.as_deref().and_then(ram_bytes);
    Json(VmStatus {
        cpu_percent,
        ram_used: ram.map(|(used, _)| used),
        ram_total: ram.map(|(_, total)| total),
        storage_used: storage.map(|(used, _)| used),
        storage_total: storage.map(|(_, total)| total),
    })
}

async fn memory_page(State(web): State<Arc<Web>>, method: Method, uri: Uri) -> HttpResponse {
    let path = match uri.path() {
        "/memory" | "/memory/" => "/",
        path => path.strip_prefix("/memory").unwrap_or(""),
    };
    let allowed = match (&method, path) {
        (
            &Method::GET,
            "/" | "/logs" | "/api/tree" | "/api/topic" | "/api/node" | "/api/ltm-progress"
            | "/api/source" | "/api/sources" | "/api/brief" | "/api/search" | "/api/logs"
            | "/api/health" | "/api/ltm-failures",
        ) => true,
        (&Method::POST, "/api/logs/clear" | "/api/ltm-retry") => true,
        _ => false,
    };
    if !allowed {
        return StatusCode::NOT_FOUND.into_response();
    }
    let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    let url = format!("http://127.0.0.1:18093{path}{query}");
    let mut builder = web.memory.request(method.clone(), url);
    if method == Method::POST {
        builder = builder.header(header::ORIGIN, "http://127.0.0.1:18093");
    }
    let Ok(result) = builder.send().await else {
        return (StatusCode::BAD_GATEWAY, "Memory Explorer is not available.").into_response();
    };
    let status = result.status();
    let kind = result
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| header::HeaderValue::from_static("text/plain"));
    let Ok(body) = result.bytes().await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    if kind.to_str().is_ok_and(|s| s.starts_with("text/html")) {
        let html = String::from_utf8_lossy(&body)
            .replace("/api/", "/memory/api/")
            .replace("href=\"/logs\"", "href=\"/memory/logs\"")
            .replace("href=\"/\"", "href=\"/memory\"")
            .replace(
                "</header>",
                "<a href=\"/\" style=\"color:inherit\">Back to Pluto</a></header>",
            );
        (status, [(header::CONTENT_TYPE, kind)], html).into_response()
    } else {
        (status, [(header::CONTENT_TYPE, kind)], body).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm_stats_ignore_duplicate_guest_ticks_and_use_available_ram() {
        assert_eq!(
            cpu_counters("cpu  10 5 15 50 10 2 3 5 9 2\ncpu0 0"),
            Some((40, 100))
        );
        assert_eq!(cpu_counters("cpu  4 2"), None);
        assert_eq!(
            ram_bytes("MemTotal: 1048576 kB\nMemFree: 1 kB\nMemAvailable: 524288 kB"),
            Some((536870912, 1073741824))
        );
        assert_eq!(ram_bytes("MemTotal: 16 kB"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn storage_reports_used_bytes_on_the_data_filesystem() {
        assert_eq!(storage_counts(100, 25, 4096), Some((307_200, 409_600)));
        assert_eq!(storage_counts(100, 101, 4096), None);
        assert_eq!(storage_counts(u64::MAX, 0, 4096), None);
        assert_eq!(storage_counts(100, 25, 0), None);
        let (used, total) = storage_bytes(&std::env::temp_dir()).expect("read temp filesystem");
        assert!(total > 0 && used <= total);
        assert_eq!(storage_bytes(Path::new("/dev/null/no-filesystem")), None);
    }

    #[test]
    fn browser_origins_are_loopback_or_https_tailnet_only() {
        for (host, origin) in [
            ("127.0.0.1:18094", "http://127.0.0.1:18094"),
            ("localhost:8080", "http://localhost:8080"),
            ("pluto.example.ts.net", "https://pluto.example.ts.net"),
        ] {
            assert_eq!(expected_origin(host).as_deref(), Some(origin));
        }
        for host in [
            "192.168.1.2:18094",
            "localhost.evil.net",
            "pluto.ts.net",
            "pluto.example.ts.net:81",
            "foo..bar.ts.net",
            "localhost:0",
            "127.0.0.1:1:2",
            "pluto.example.ts.net.evil.net",
        ] {
            assert_eq!(expected_origin(host), None);
        }
    }

    #[test]
    fn browser_does_not_expose_internal_or_generic_api_actions() {
        assert!(allowed_action(&Request::History));
        assert!(allowed_action(&Request::SubmitGoal {
            goal_id: "notes".into(),
            scheduled_minute: None
        }));
        assert!(!allowed_action(&Request::SubmitGoal {
            goal_id: "notes".into(),
            scheduled_minute: Some(0)
        }));
        assert!(!allowed_action(&Request::ClearLongTermMemory));
        assert!(!allowed_action(&Request::Decision {
            id: 1,
            accept: true,
            remember: None
        }));
    }
}

#[cfg(test)]
mod browser_test {
    use super::*;
    use std::process::Stdio;
    use tokio::{net::TcpListener, process::Command};

    #[tokio::test]
    async fn chromium_runs_desktop_and_phone_against_service() -> Result<()> {
        // Opt in: Chromium/Playwright aren't runtime or Cargo dependencies.
        if std::env::var_os("PLUTO_PLAYWRIGHT").is_none() {
            return Ok(());
        }
        let dir = std::env::temp_dir().join(format!(
            "pluto-browser-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::create_dir(&dir)?;
        let result = run(&dir).await;
        fs::remove_dir_all(&dir)?;
        result
    }

    async fn run(dir: &Path) -> Result<()> {
        let mut fixture = Command::new("python3")
            .args(["tests/fixture.py", "http"])
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut fixture_out =
            BufReader::new(fixture.stdout.take().context("missing model output")?).lines();
        let port = timeout(Duration::from_secs(10), fixture_out.next_line())
            .await??
            .context("missing model port")?
            .parse::<u16>()?;
        fs::write(
            dir.join("tools.toml"),
            format!(
                "[models]\nmode = \"open_ai_compatible\"\n[models.openai]\nurl = \"http://127.0.0.1:{port}/v1\"\nname = \"web-ui-fixture\"\ncontext_limit = 32768\n[mcp.fixture]\ntransport = \"http\"\nurl = \"http://127.0.0.1:{port}/mcp\"\n[mcp.alternate]\ntransport = \"http\"\nurl = \"http://127.0.0.1:{port}/mcp\"\n[skills.review-notes]\ndescription = \"Review notes\"\npath = {}\n[skills.review-sort]\ndescription = \"Review sort\"\npath = {}\n",
                serde_json::to_string(&concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/test-notes/SKILL.md"
                ))?,
                serde_json::to_string(&concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/test-sort/SKILL.md"
                ))?
            ),
        )?;
        let service = Arc::new(Service::open(dir)?);
        service.start_goal_workers();
        super::super::memory_http::start(
            dir.to_owned(),
            service.long_term.clone(),
            service.log.clone(),
        )
        .await;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let app = routes(service)?;
        let serve = tokio::spawn(async move { axum::serve(listener, app).await });
        let result = async {
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(API_TIMEOUT)
                .build()?;
            for (host, login, expected) in [
                ("pluto.example.ts.net", None, StatusCode::FORBIDDEN),
                (
                    "pluto.example.ts.net",
                    Some("test@example.test"),
                    StatusCode::OK,
                ),
                ("untrusted.example", None, StatusCode::FORBIDDEN),
            ] {
                let mut request = client.get(&url).header(header::HOST, host);
                if let Some(login) = login {
                    request = request.header("tailscale-user-login", login);
                }
                assert_eq!(request.send().await?.status(), expected);
            }
            assert_eq!(
                client
                    .post(format!("{url}/api/action"))
                    .header(header::ORIGIN, "https://untrusted.example")
                    .json(&serde_json::json!({"type": "history"}))
                    .send()
                    .await?
                    .status(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                client
                    .post(format!("{url}/api/action"))
                    .header(header::ORIGIN, &url)
                    .json(&serde_json::json!({"type": "clear_long_term_memory"}))
                    .send()
                    .await?
                    .status(),
                StatusCode::FORBIDDEN
            );
            let retry = format!("{url}/memory/api/ltm-retry?id=1");
            assert_eq!(
                client.post(&retry).send().await?.status(),
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                client
                    .post(&retry)
                    .header(header::ORIGIN, &url)
                    .send()
                    .await?
                    .status(),
                StatusCode::CONFLICT
            );
            let failure_page: serde_json::Value = client
                .get(format!("{url}/memory/api/ltm-failures"))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            assert_eq!(failure_page["failures"], serde_json::json!([]));
            let mut runner = Command::new("node");
            runner
                .arg("tests/web_browser.cjs")
                .env("PLUTO_TEST_URL", &url)
                .kill_on_drop(true);
            let status = timeout(Duration::from_secs(180), runner.status()).await??;
            ensure!(status.success(), "Chromium smoke test failed");
            Ok(())
        }
        .await;
        serve.abort();
        result
    }
}
