use axum::{
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use tower_http::cors::CorsLayer;

const ORIGINS: &[&str] = &[
    "http://tauri.localhost",
    "https://tauri.localhost",
    "tauri://localhost",
    "http://localhost:1420",
    "http://127.0.0.1:1420",
];

pub fn new_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub(super) fn cors() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(
            ORIGINS
                .iter()
                .map(|origin| HeaderValue::from_static(origin))
                .collect::<Vec<_>>(),
        )
        .allow_methods([Method::GET, Method::HEAD, Method::POST])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE, header::RANGE])
}

pub(super) async fn require_access(
    State(token): State<String>,
    request: Request,
    next: Next,
) -> Response {
    let origin = request.headers().get(header::ORIGIN);
    if origin.is_some_and(|value| !value.to_str().is_ok_and(|value| ORIGINS.contains(&value))) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let path = request.uri().path();
    let bearer = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    // Native media elements and browser WebSocket clients cannot set Authorization.
    let url_token = matches!(path, "/api/media" | "/ws")
        .then(|| request.uri().query())
        .flatten()
        .and_then(|query| {
            query
                .split('&')
                .find_map(|part| part.strip_prefix("access_token="))
        });

    if path != "/api/health" && bearer.or(url_token) != Some(token.as_str()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let is_media = path == "/api/media";
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if !is_media {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, middleware, routing::get};

    #[tokio::test]
    async fn protects_http_and_socket_upgrade_paths() {
        use tower::ServiceExt;
        let app = Router::new()
            .route("/api/state", get(|| async { StatusCode::OK }))
            .route("/ws", get(|| async { StatusCode::OK }))
            .layer(middleware::from_fn_with_state(
                "test-token".to_string(),
                require_access,
            ));
        for (uri, origin, auth, expected) in [
            ("/api/state", None, None, StatusCode::UNAUTHORIZED),
            ("/ws", None, None, StatusCode::UNAUTHORIZED),
            (
                "/ws?access_token=test-token",
                Some("https://example.invalid"),
                None,
                StatusCode::FORBIDDEN,
            ),
            (
                "/api/state?access_token=test-token",
                None,
                None,
                StatusCode::UNAUTHORIZED,
            ),
            (
                "/api/state",
                None,
                Some("Bearer test-token"),
                StatusCode::OK,
            ),
        ] {
            let mut request = Request::builder().uri(uri);
            if let Some(origin) = origin {
                request = request.header(header::ORIGIN, origin);
            }
            if let Some(auth) = auth {
                request = request.header(header::AUTHORIZATION, auth);
            }
            assert_eq!(
                app.clone()
                    .oneshot(request.body(axum::body::Body::empty()).unwrap())
                    .await
                    .unwrap()
                    .status(),
                expected
            );
        }
    }
}
