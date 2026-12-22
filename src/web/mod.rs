//! The web server: the audio page at `/`, the HDMI-CEC page at `/tv/`, and the DLNA player.
//! One page (the approved mockup) replaces both pages later.
pub mod access;
pub mod audio;
pub mod audio_settings;
pub mod cec;
pub mod cec_settings;

use crate::application::settings::SettingsService;
use axum::extract::{ConnectInfo, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Router;
use std::net::SocketAddr;
use std::sync::Arc;

const TV_PATH: &str = "/tv";
const NO_TV: &str = "<!DOCTYPE html><meta charset=\"utf-8\"><title>MediaDeck · TV</title>\
    <p>No HDMI-CEC adapter (/dev/cecN) was found at start: TV control is off. <a href=\"../\">Back</a></p>";

/// What the access check needs.
#[derive(Clone)]
struct Guard {
    settings: Arc<SettingsService>,
    /// The page was opened with a new LAN address of this host.
    on_new_address: Arc<dyn Fn() + Send + Sync>,
}

pub struct Pages {
    pub audio: Router,
    pub tv: Option<Router>,
    /// Not behind the access check: media controllers call it by any host name.
    pub dlna: Option<Router>,
}

pub async fn serve(settings: Arc<SettingsService>, pages: Pages, on_new_address: Arc<dyn Fn() + Send + Sync>) {
    let port = settings.get().web.port;
    let mut router = pages.audio;
    router = router.nest(TV_PATH, pages.tv.unwrap_or_else(no_tv));
    // Relative, so it also works behind Home Assistant ingress, which adds a path prefix.
    router = router.route("/tv/", axum::routing::get(|| async { axum::response::Redirect::to("../tv") }));
    let guard = Guard { settings, on_new_address };
    router = router.layer(axum::middleware::from_fn_with_state(guard, check_access));
    if let Some(dlna) = pages.dlna {
        router = router.merge(dlna);
    }
    let listener = match tokio::net::TcpListener::bind(("0.0.0.0", port)).await {
        Ok(l) => l,
        Err(e) => return log::error!("web page cannot use port {port}: {e}"),
    };
    log::info!("web page on http://0.0.0.0:{port}");
    if let Err(e) = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await {
        log::error!("web server: {e}");
    }
}

/// The TV page when the board has no HDMI-CEC adapter.
fn no_tv() -> Router {
    let page = || async { ([(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")], NO_TV) };
    Router::new().route("/", axum::routing::get(page))
}

async fn check_access(State(guard): State<Guard>, req: Request, next: Next) -> Response {
    let settings = guard.settings.get();
    let request = access::Request {
        method: req.method(),
        path: req.uri().path(),
        query: req.uri().query(),
        headers: req.headers(),
        peer: req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip()),
    };
    let rules = access::Rules {
        password: &settings.web.password,
        allowed_hosts: &settings.web.allowed_hosts,
        ingress: crate::infrastructure::environment::home_assistant(),
        closed: guard.settings.unreadable().is_some(),
    };
    match access::check(&request, &rules) {
        Ok(host_ip) => {
            // The address the page was opened with is the host's LAN address (bridge network).
            if host_ip.is_some_and(crate::net::seen) {
                (guard.on_new_address)();
            }
            next.run(req).await
        }
        Err((status, why)) => (status, why).into_response(),
    }
}
