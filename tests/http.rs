//! HTTP routing decisions.

use casebmc::http::{route, Route};
use casebmc::ipc::Request;
use tiny_http::Method;

#[test]
fn static_and_metrics_routes() {
    assert_eq!(route(&Method::Get, "/metrics"), Route::Metrics);
    assert_eq!(route(&Method::Get, "/"), Route::Page);
    assert_eq!(route(&Method::Get, "/status.js"), Route::Script);
    assert_eq!(route(&Method::Get, "/?x=1"), Route::Page);
}

#[test]
fn api_get_routes() {
    assert_eq!(route(&Method::Get, "/api/v1/status"), Route::Get(Request::Status));
    assert_eq!(route(&Method::Get, "/api/v1/oled"), Route::Get(Request::OledFrame));
    assert_eq!(route(&Method::Get, "/api/v1/events?n=5"), Route::Get(Request::Events { n: Some(5) }));
    assert_eq!(route(&Method::Get, "/api/v1/events?n=abc"), Route::Get(Request::Events { n: None }));
    assert_eq!(route(&Method::Get, "/api/v1/events"), Route::Get(Request::Events { n: None }));
    assert_eq!(route(&Method::Get, "/api/v1/history?points=7"), Route::Get(Request::History { seconds: None, points: Some(7) }));
    assert_eq!(
        route(&Method::Get, "/api/v1/config?key=fan.up"),
        Route::Get(Request::ConfigGet { key: Some("fan.up".to_string()), origin: false })
    );
    assert_eq!(route(&Method::Get, "/api/v1/config"), Route::Get(Request::ConfigGet { key: None, origin: false }));
}

#[test]
fn rejected_methods_and_unknown_paths() {
    assert_eq!(route(&Method::Post, "/api/v1/request"), Route::Post);
    assert_eq!(route(&Method::Get, "/api/v1/request"), Route::BadMethod);
    assert_eq!(route(&Method::Post, "/api/v1/status"), Route::BadMethod);
    assert_eq!(route(&Method::Put, "/"), Route::BadMethod);
    assert_eq!(route(&Method::Get, "/nope"), Route::NotFound);
    assert_eq!(route(&Method::Post, "/api/v1/unknown"), Route::NotFound);
}
