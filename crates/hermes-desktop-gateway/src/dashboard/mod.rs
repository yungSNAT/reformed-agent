// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The web dashboard (`reformed dashboard`): read-only pages rendered on the server, on their own
//! loopback listener (default 127.0.0.1:9119). Decision record 0003 says why it is built this way.
//!
//! Sign-in: the command mints a one-use launch ticket ([`Tickets`], as the Webapp's) and prints or
//! opens `/launch#ticket=…`. The launch page posts the fragment's ticket to `/launch/redeem`,
//! which needs this listener's exact `Origin` and, for a link handed to a browser launcher (Linux
//! only), a connection owned by this user. It answers with a session cookie,
//! `HttpOnly; SameSite=Strict`, whose session lives in this process's memory only ([`auth`]).
//!
//! Every request needs a `Host` naming loopback and this port (DNS rebinding). Every method but
//! `GET` and `HEAD` needs exactly this listener's `Origin` and, when the browser sends one,
//! `Sec-Fetch-Site: same-origin`. A body over [`MAX_BODY`], or of unstated length, is refused
//! unread. No response carries CORS headers; every one carries a strict policy and refuses to load
//! into another origin's page. Nothing is served from the filesystem: the templates and stylesheet
//! are compiled in.
//!
//! Failed sign-ins are not limited. A ticket is 32 random bytes that work once within a minute, and
//! any website can open `/launch` with a made-up ticket, so a shared limit would only let it lock
//! the user out.
//!
//! Threat model: browsers do not keep cookies apart by port, so any other listener on this
//! machine's loopback receives the session cookie. A hostile local process is out of scope, as it
//! is for the Webapp; the session is short-lived ([`auth::IDLE`], [`auth::LIFETIME`]) and ends
//! with the process.

mod auth;
mod jobs;
mod settings;
#[cfg(test)]
mod tests;

use std::future::{Future, IntoFuture};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use minijinja::{context, Environment, Value};

use crate::chat::catalog_mcp_rpc::platform_name;
use crate::webapp::handoff::{self, own_origin, single_header, Kind, Tickets};
use auth::{Moment, Sessions};

/// Largest request body, in bytes, on any route.
pub const MAX_BODY: u64 = 16 << 10;
/// How long requests in progress may hold up stopping.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);
/// Header the launch page sends the ticket in.
const TICKET_HEADER: &str = "x-dashboard-ticket";
/// The dashboard has no sign-out of every browser, so its tickets share one generation.
const GENERATION: u64 = 1;
/// The policy on every response but the launch page's, which allows its one script by nonce.
const POLICY: &str = "default-src 'none'; style-src 'self'; img-src 'self'; \
                      form-action 'self'; frame-ancestors 'none'; base-uri 'none'";
const HTML: &str = "text/html; charset=utf-8";
const STYLESHEET: &str = concat!(
    include_str!("../page.css"),
    include_str!("static/dashboard.css")
);
/// Every template, each named `*.html` so minijinja escapes what it renders.
const TEMPLATES: [(&str, &str); 5] = [
    ("base.html", include_str!("templates/base.html")),
    ("expired.html", include_str!("templates/expired.html")),
    ("jobs.html", include_str!("templates/jobs.html")),
    ("not_found.html", include_str!("templates/not_found.html")),
    ("status.html", include_str!("templates/status.html")),
];

/// The pages a signed-in browser can open: address and title, in the order of the links to them.
const PAGES: [(&str, &str); 2] = [("/", "Status"), ("/jobs", "Scheduled jobs")];

/// The launch page's script: spends the fragment's ticket, then loads the dashboard at a clean
/// address, whatever the answer. The server then shows Status to a browser that is signed in, by
/// this link or an earlier one, and how to sign in to any other. The cookie is `HttpOnly`, so no
/// script ever holds a credential.
const LAUNCH_SCRIPT: &str = r#"
const params = new URLSearchParams(location.hash.slice(1));
// Leave /launch so a fresh link in this tab loads a new document even after failure.
history.replaceState(null, '', '/');
const ticket = params.get('ticket') || '';
const enter = () => location.reload();
if (/^[A-Za-z0-9_-]{43}$/.test(ticket)) {
  fetch('/launch/redeem', {method: 'POST', credentials: 'same-origin', headers: {'X-Dashboard-Ticket': ticket}})
    .then(enter, enter);
} else {
  enter();
}
"#;

/// Finds the pid of the gateway running for a home, as `reformed gateway status` does.
pub type GatewayProbe = fn(&Path) -> std::io::Result<Option<u32>>;

pub struct Dashboard {
    home: PathBuf,
    local: SocketAddr,
    cookie_name: String,
    gateway: GatewayProbe,
    tickets: Tickets,
    sessions: Sessions,
    templates: Environment<'static>,
}

/// A listener on `host`:`port`. Only loopback is served (`127.0.0.1`, `::1` or `localhost`):
/// any other host is refused before anything binds.
pub fn bind(host: &str, port: u16) -> Result<std::net::TcpListener, String> {
    let ip: IpAddr = match host.trim() {
        "127.0.0.1" | "localhost" => Ipv4Addr::LOCALHOST.into(),
        "::1" | "[::1]" => Ipv6Addr::LOCALHOST.into(),
        other => {
            return Err(format!(
                "the dashboard serves loopback only: use --host 127.0.0.1, ::1 or localhost, \
                 not {other} (--insecure does not apply until the dashboard has a password sign-in)"
            ))
        }
    };
    let address = SocketAddr::new(ip, port);
    std::net::TcpListener::bind(address)
        .map_err(|e| format!("cannot bind the dashboard to {address}: {e}"))
}

impl Dashboard {
    /// The dashboard of `home`, served on `local` (the bound address).
    pub fn new(home: PathBuf, local: SocketAddr, gateway: GatewayProbe) -> Self {
        let mut templates = Environment::new();
        for (name, source) in TEMPLATES {
            templates
                .add_template(name, source)
                .expect("the dashboard's templates parse");
        }
        templates.add_global("pages", Value::from_serialize(PAGES));
        Dashboard {
            // A page names the home folder for a terminal in any folder.
            home: std::path::absolute(&home).unwrap_or(home),
            local,
            // Browsers share cookies across ports on the same host.
            cookie_name: format!("ra_dashboard_{}", local.port()),
            gateway,
            tickets: Tickets::default(),
            sessions: Sessions::default(),
            templates,
        }
    }

    /// A one-use sign-in link. `checked`: it goes to a browser launcher, so only a connection
    /// owned by this user may spend it, which [`handoff::launch_links_checked`] says is testable.
    pub fn launch_link(&self, checked: bool) -> Result<String, String> {
        let kind = if checked { Kind::Launch } else { Kind::Printed };
        let ticket = self.tickets.mint(kind, GENERATION)?;
        Ok(format!("http://{}/launch#ticket={ticket}", self.local))
    }

    fn signed_in(&self, headers: &HeaderMap) -> bool {
        auth::session_cookie(headers, &self.cookie_name)
            .is_some_and(|id| self.sessions.check(id, Moment::now()))
    }

    fn page(&self, status: StatusCode, name: &str, context: Value) -> Response {
        match self
            .templates
            .get_template(name)
            .and_then(|template| template.render(context))
        {
            Ok(html) => (status, [(header::CONTENT_TYPE, HTML)], html).into_response(),
            Err(_) => plain(StatusCode::INTERNAL_SERVER_ERROR),
        }
    }

    fn expired(&self) -> Response {
        self.page(
            StatusCode::UNAUTHORIZED,
            "expired.html",
            context! { title => "Sign in again" },
        )
    }
}

/// Serves `dashboard` on `listener` until `shutdown` completes, then gives requests in progress
/// [`SHUTDOWN_GRACE`] to finish: a client that never finishes its request must not hold the process.
pub async fn serve(
    listener: std::net::TcpListener,
    dashboard: Arc<Dashboard>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    listener.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let app = router(dashboard).into_make_service_with_connect_info::<SocketAddr>();
    let (stopping, stopped) = tokio::sync::oneshot::channel();
    let server = axum::serve(listener, app).with_graceful_shutdown(async move {
        shutdown.await;
        let _ = stopping.send(());
    });
    let deadline = async {
        let _ = stopped.await;
        tokio::time::sleep(SHUTDOWN_GRACE).await;
    };
    tokio::select! {
        result = server.into_future() => result,
        () = deadline => Ok(()),
    }
}

fn router(dashboard: Arc<Dashboard>) -> Router {
    Router::new()
        .route("/", get(status_page))
        .route("/jobs", get(jobs_page))
        .route("/launch", get(launch_page))
        .route("/launch/redeem", post(redeem))
        .route("/logout", post(logout))
        .route("/static/dashboard.css", get(stylesheet))
        // Browsers ask for an icon unprompted. There is none.
        .route("/favicon.ico", get(|| async { StatusCode::NO_CONTENT }))
        .fallback(not_found)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&dashboard),
            origin_guard,
        ))
        .layer(middleware::from_fn(body_guard))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&dashboard),
            host_guard,
        ))
        .layer(middleware::from_fn(hardened))
        .with_state(dashboard)
}

fn plain(status: StatusCode) -> Response {
    let reason = status.canonical_reason().unwrap_or_default();
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        reason,
    )
        .into_response()
}

/// Refuse caching, cross-origin referrers and loading by other origins' pages (which could tell
/// from the stylesheet that the dashboard runs here) on every response, refusals included.
async fn hardened(request: Request, next: Next) -> Response {
    // A native form POST under no-referrer sends Origin: null, and sign out requires this
    // listener's exact origin. same-origin sends nothing to any other origin or port. The launch
    // page has no form and holds a ticket.
    let referrer = if request.uri().path() == "/launch" {
        "no-referrer"
    } else {
        "same-origin"
    };
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers
        .entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static(POLICY));
    for (name, value) in [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, referrer),
        (header::CACHE_CONTROL, "no-store"),
        (
            HeaderName::from_static("cross-origin-resource-policy"),
            "same-origin",
        ),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

async fn host_guard(
    State(dashboard): State<Arc<Dashboard>>,
    request: Request,
    next: Next,
) -> Response {
    let host = single_header(request.headers(), header::HOST);
    if host.is_some_and(|host| crate::is_loopback_authority(host, dashboard.local.port())) {
        next.run(request).await
    } else {
        plain(StatusCode::FORBIDDEN)
    }
}

/// Whether a request's body is over [`MAX_BODY`] or of unstated length (chunked).
fn unbounded_body(headers: &HeaderMap) -> bool {
    headers.contains_key(header::TRANSFER_ENCODING)
        || (headers.contains_key(header::CONTENT_LENGTH)
            && single_header(headers, header::CONTENT_LENGTH)
                .and_then(|length| length.parse::<u64>().ok())
                .is_none_or(|length| length > MAX_BODY))
}

/// Refuses an unbounded body before any handler runs. No handler reads a body, so a bounded one
/// is left for the server to discard.
async fn body_guard(request: Request, next: Next) -> Response {
    if unbounded_body(request.headers()) {
        plain(StatusCode::PAYLOAD_TOO_LARGE)
    } else {
        next.run(request).await
    }
}

/// Whether `headers` carry exactly this listener's own `Origin` and, when the browser sends it,
/// `Sec-Fetch-Site: same-origin`. `SameSite` cookies count any port of this host as the same
/// site, so only this exact check stops a page on another loopback port.
fn same_origin(headers: &HeaderMap, port: u16) -> bool {
    own_origin(headers, port)
        && headers
            .get_all("sec-fetch-site")
            .iter()
            .all(|site| site == "same-origin")
}

/// Lets `GET` and `HEAD` through, which change nothing, and any other method only from
/// [`same_origin`], before routing, so a route added later is guarded too.
async fn origin_guard(
    State(dashboard): State<Arc<Dashboard>>,
    request: Request,
    next: Next,
) -> Response {
    let safe = [Method::GET, Method::HEAD].contains(request.method());
    if safe || same_origin(request.headers(), dashboard.local.port()) {
        next.run(request).await
    } else {
        plain(StatusCode::FORBIDDEN)
    }
}

async fn launch_page() -> Response {
    let (html, policy) = handoff::handoff_page(
        "Opening the dashboard",
        "Opening the Reformed Agent dashboard…",
        LAUNCH_SCRIPT,
    );
    let policy = HeaderValue::try_from(policy).expect("a nonce policy is a valid header");
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(HTML)),
            (header::CONTENT_SECURITY_POLICY, policy),
        ],
        html,
    )
        .into_response()
}

/// Spends a launch ticket for a session cookie. The origin guard has checked `Origin`.
async fn redeem(
    State(dashboard): State<Arc<Dashboard>>,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let ticket = headers
        .get(TICKET_HEADER)
        .and_then(|t| t.to_str().ok())
        .unwrap_or_default();
    let spent = dashboard
        .tickets
        .take_handoff(ticket, || same_user(client, dashboard.local));
    if spent.is_none() {
        return plain(StatusCode::FORBIDDEN);
    }
    let session = dashboard.sessions.start(Moment::now());
    (
        StatusCode::NO_CONTENT,
        [(
            header::SET_COOKIE,
            auth::cookie(&dashboard.cookie_name, &session),
        )],
    )
        .into_response()
}

/// Whether the client end of a loopback connection belongs to this user (Linux's
/// `/proc/net/tcp*`); false where that cannot be read, where launch links are never minted.
fn same_user(client: SocketAddr, server: SocketAddr) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: getuid has no preconditions and cannot fail.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let uid = unsafe { libc::getuid() };
        handoff::loopback_peer_uid(client, server) == Some(uid)
    }
    #[cfg(not(unix))]
    {
        let _ = (client, server);
        false
    }
}

async fn logout(State(dashboard): State<Arc<Dashboard>>, headers: HeaderMap) -> Response {
    if let Some(id) = auth::session_cookie(&headers, &dashboard.cookie_name) {
        dashboard.sessions.end(id);
    }
    (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, "/".to_owned()),
            (header::SET_COOKIE, auth::cleared(&dashboard.cookie_name)),
        ],
    )
        .into_response()
}

async fn stylesheet() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLESHEET,
    )
        .into_response()
}

/// The same page whether or not the browser is signed in, so it tells a stranger nothing.
async fn not_found(State(dashboard): State<Arc<Dashboard>>) -> Response {
    dashboard.page(
        StatusCode::NOT_FOUND,
        "not_found.html",
        context! { title => "Page not found" },
    )
}

/// Status: the version, the gateway and what `config.yaml` and `.env` set. No key, token or
/// unlisted `.env` value is read into the page, and no config error text is shown.
async fn status_page(State(dashboard): State<Arc<Dashboard>>, headers: HeaderMap) -> Response {
    signed_in_page(dashboard, headers, render_status).await
}

async fn jobs_page(State(dashboard): State<Arc<Dashboard>>, headers: HeaderMap) -> Response {
    signed_in_page(dashboard, headers, jobs::render).await
}

/// What `render` returns, off the async workers, or how to sign in if the browser is not signed in.
async fn signed_in_page(
    dashboard: Arc<Dashboard>,
    headers: HeaderMap,
    render: fn(&Dashboard) -> Response,
) -> Response {
    if !dashboard.signed_in(&headers) {
        return dashboard.expired();
    }
    tokio::task::spawn_blocking(move || render(&dashboard))
        .await
        .unwrap_or_else(|_| plain(StatusCode::INTERNAL_SERVER_ERROR))
}

fn enabled_platforms(cfg: &hermes_config::GatewayConfig) -> Vec<&str> {
    let mut enabled: Vec<&str> = cfg
        .platforms
        .iter()
        .filter(|(_, platform)| platform.enabled)
        .map(|(name, _)| platform_name(name))
        .collect();
    enabled.sort_unstable_by_key(|name| name.to_lowercase());
    enabled
}

// The configuration loader and gateway process probe both use synchronous I/O.
fn render_status(dashboard: &Dashboard) -> Response {
    let gateway = (dashboard.gateway)(&dashboard.home);
    let config = settings::read_config(&dashboard.home);
    let managed_active = hermes_config::loader::managed_scope_dir()
        .as_deref()
        .is_some_and(settings::managed_dir_has_settings);
    let (platforms, settings_ctx) = match &config {
        Ok((raw, cfg, config_mtime)) => (
            enabled_platforms(cfg),
            settings::status_context(
                &dashboard.home,
                raw,
                cfg,
                *config_mtime,
                &gateway,
                managed_active,
            ),
        ),
        Err(_) => (
            Vec::new(),
            context! {
                settings_hidden => Option::<&str>::None,
                settings_rows => Vec::<Value>::new(),
                restart_state => "",
            },
        ),
    };
    dashboard.page(
        StatusCode::OK,
        "status.html",
        context! {
            title => "Status",
            signed_in => true,
            version => env!("CARGO_PKG_VERSION"),
            home => dashboard.home.display().to_string(),
            gateway_checked => gateway.is_ok(),
            gateway_pid => gateway.ok().flatten(),
            config_problem => config.as_ref().err(),
            platforms => platforms,
            ..settings_ctx
        },
    )
}
