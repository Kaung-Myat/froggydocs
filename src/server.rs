use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, LOCATION,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use axum::routing::{any, get};
use axum::Router;
use futures_util::StreamExt;
use serde_json::json;

use crate::assets;

const MAX_UPLOAD_BYTES: usize = 50 * 1024 * 1024;
const MAX_PROXY_RESPONSE_BYTES: usize = 10 * 1024 * 1024;
const PROXY_TIMEOUT_SECS: u64 = 30;

const HOP_BY_HOP_HEADERS: [&str; 4] = ["host", "content-length", "transfer-encoding", "connection"];

#[derive(Clone)]
pub struct ServerConfig {
    pub proxy_url: String,
    pub base_path: String,
    pub specification_path: Option<PathBuf>,
    pub host: String,
    pub port: u16,
    pub client: reqwest::Client,
}

impl ServerConfig {
    pub fn new(
        proxy_url: String,
        base_path: String,
        specification_path: Option<PathBuf>,
        host: String,
        port: u16,
    ) -> Self {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(PROXY_TIMEOUT_SECS))
            .build()
            .expect("failed to build proxy HTTP client");
        ServerConfig {
            proxy_url,
            base_path,
            specification_path,
            host,
            port,
            client,
        }
    }
}

pub async fn start_server(config: ServerConfig) -> anyhow::Result<SocketAddr> {
    let state = Arc::new(config);
    let app = build_router(state.clone());
    let listener = tokio::net::TcpListener::bind((state.host.as_str(), state.port)).await?;
    let addr = listener.local_addr()?;
    let display_path = if state.base_path == "/" {
        "/".to_string()
    } else {
        state.base_path.clone()
    };
    println!("🐸 FroggyDocs server running at http://{addr}{display_path}");
    println!("📖 Open http://{addr}{display_path} in your browser");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(addr)
}

pub fn build_router(state: Arc<ServerConfig>) -> Router {
    let base = state.base_path.clone();
    let mut router = Router::new()
        .route("/uploads/{*path}", get(uploads_proxy))
        .route("/api/{*path}", any(api_proxy));

    if base == "/" {
        router = router
            .route("/", get(index))
            .route("/froggy_docs.json", get(spec))
            .route("/{path}", get(asset_or_proxy));
    } else {
        let without_slash = base.trim_end_matches('/').to_string();
        let spec_route = format!("{base}froggy_docs.json");
        let asset_route = format!("{base}{{*path}}");

        router = router
            .route("/", get(redirect_to_base))
            .route(&without_slash, get(redirect_to_base))
            .route(&base, get(index))
            .route(&spec_route, get(spec))
            .route(&asset_route, get(asset));
    }

    router.fallback(fallback_proxy).with_state(state)
}

async fn index(State(state): State<Arc<ServerConfig>>) -> Response {
    let _ = state;
    match assets::get_asset("index.html") {
        Some((bytes, content_type)) => asset_response(&bytes, &content_type),
        None => not_found_text("File not found: index.html"),
    }
}

async fn spec(State(state): State<Arc<ServerConfig>>) -> Response {
    if let Some(path) = &state.specification_path {
        if !path.exists() {
            return not_found_text(&format!("Specification not found: {}", path.display()));
        }
        return match std::fs::read(path) {
            Ok(bytes) => Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "application/json; charset=utf-8")
                .body(Body::from(bytes))
                .unwrap(),
            Err(_) => not_found_text(&format!("Specification not found: {}", path.display())),
        };
    }

    match assets::get_asset("froggy_docs.json") {
        Some((bytes, content_type)) => asset_response(&bytes, &content_type),
        None => not_found_text("File not found: froggy_docs.json"),
    }
}

async fn asset(Path(path): Path<String>) -> Response {
    match assets::get_asset(&path) {
        Some((bytes, content_type)) => asset_response(&bytes, &content_type),
        None => not_found_text(&format!("File not found: {path}")),
    }
}

async fn asset_or_proxy(
    State(state): State<Arc<ServerConfig>>,
    Path(path): Path<String>,
    request: Request,
) -> Response {
    if let Some((bytes, content_type)) = assets::get_asset(&path) {
        return asset_response(&bytes, &content_type);
    }
    proxy_impl(
        &state,
        request,
        Some(format!("/{path}")),
        "application/json",
        None,
    )
    .await
}

async fn uploads_proxy(
    State(state): State<Arc<ServerConfig>>,
    Path(path): Path<String>,
    request: Request,
) -> Response {
    if state.proxy_url.is_empty() {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"error": "Media proxy is not configured"}),
        );
    }
    proxy_impl(
        &state,
        request,
        Some(format!("/uploads/{path}")),
        "application/octet-stream",
        Some("private, max-age=60"),
    )
    .await
}

async fn api_proxy(
    State(state): State<Arc<ServerConfig>>,
    Path(path): Path<String>,
    request: Request,
) -> Response {
    proxy_impl(
        &state,
        request,
        Some(format!("/api/{path}")),
        "application/json",
        None,
    )
    .await
}

async fn fallback_proxy(State(state): State<Arc<ServerConfig>>, request: Request) -> Response {
    proxy_impl(&state, request, None, "application/json", None).await
}

async fn proxy_impl(
    state: &ServerConfig,
    request: Request,
    target_path: Option<String>,
    default_content_type: &'static str,
    default_cache_control: Option<&'static str>,
) -> Response {
    let (parts, body) = request.into_parts();

    if parts.method == Method::OPTIONS {
        return cors_preflight();
    }

    if state.proxy_url.is_empty() {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"error": "Proxy not configured. Use --proxy http://localhost:3000"}),
        );
    }

    let target_path = target_path.unwrap_or_else(|| parts.uri.path().to_string());
    let proxy_base = state.proxy_url.trim_end_matches('/');
    let mut target_url = match format!("{proxy_base}{target_path}").parse::<reqwest::Url>() {
        Ok(url) => url,
        Err(error) => return internal_error(format!("Proxy error: {error}")),
    };
    if let Some(query) = parts.uri.query() {
        target_url.set_query(Some(query));
    }

    let method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes())
        .unwrap_or(reqwest::Method::GET);
    let mut upstream = state.client.request(method, target_url);

    for (name, value) in &parts.headers {
        if !HOP_BY_HOP_HEADERS.contains(&name.as_str().to_ascii_lowercase().as_str()) {
            upstream = upstream.header(name, value);
        }
    }

    let request_body = if parts.method != Method::GET && parts.method != Method::HEAD {
        match axum::body::to_bytes(body, MAX_UPLOAD_BYTES).await {
            Ok(bytes) => Some(bytes),
            Err(_) => return payload_too_large(),
        }
    } else {
        None
    };
    if let Some(bytes) = request_body {
        if !bytes.is_empty() {
            upstream = upstream.body(bytes.to_vec());
        }
    }

    let response = upstream.send().await;
    let response = match response {
        Ok(response) => response,
        Err(error) if error.is_timeout() => {
            return gateway_timeout("Proxy request timed out");
        }
        Err(error) => return internal_error(format!("Proxy error: {error}")),
    };

    let status = response.status();
    let upstream_headers = response.headers().clone();
    let body_bytes = read_proxy_body(response, MAX_PROXY_RESPONSE_BYTES).await;
    let body_bytes = match body_bytes {
        Ok(bytes) => bytes,
        Err(_) => return internal_error("Proxy error: proxy response exceeded the 10 MB limit"),
    };

    proxy_response(
        status,
        &upstream_headers,
        body_bytes,
        default_content_type,
        default_cache_control,
    )
}

async fn read_proxy_body(response: reqwest::Response, limit: usize) -> Result<Vec<u8>, ()> {
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| ())?;
        if bytes.len() + chunk.len() > limit {
            return Err(());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn proxy_response(
    status: StatusCode,
    upstream: &HeaderMap,
    body: Vec<u8>,
    default_content_type: &'static str,
    default_cache_control: Option<&'static str>,
) -> Response {
    let content_type = upstream
        .get(CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static(default_content_type));

    let mut builder = Response::builder()
        .status(status)
        .header(CONTENT_TYPE, content_type);
    builder = add_cors(builder);

    if let Some(value) = upstream.get(CACHE_CONTROL).cloned() {
        builder = builder.header(CACHE_CONTROL, value);
    } else if let Some(value) = default_cache_control {
        builder = builder.header(CACHE_CONTROL, value);
    }
    if let Some(value) = upstream.get(CONTENT_DISPOSITION) {
        builder = builder.header(CONTENT_DISPOSITION, value);
    }
    if let Some(value) = upstream.get(LOCATION) {
        builder = builder.header(LOCATION, value);
    }

    builder.body(Body::from(body)).unwrap()
}

async fn redirect_to_base(State(state): State<Arc<ServerConfig>>) -> Response {
    Response::builder()
        .status(StatusCode::MOVED_PERMANENTLY)
        .header(LOCATION, state.base_path.clone())
        .body(Body::empty())
        .unwrap()
}

fn asset_response(bytes: &[u8], content_type: &str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, content_type)
        .body(Body::from(bytes.to_vec()))
        .unwrap()
}

fn not_found_text(message: &str) -> Response {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .body(Body::from(message.to_string()))
        .unwrap()
}

fn json_response(status: StatusCode, value: serde_json::Value) -> Response {
    let builder = Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json");
    add_cors(builder)
        .body(Body::from(value.to_string()))
        .unwrap()
}

fn cors_preflight() -> Response {
    let builder = Response::builder().status(StatusCode::OK);
    add_cors(builder).body(Body::empty()).unwrap()
}

fn gateway_timeout(message: &str) -> Response {
    json_response(StatusCode::GATEWAY_TIMEOUT, json!({"error": message}))
}

fn internal_error(message: impl Into<String>) -> Response {
    json_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        json!({"error": message.into()}),
    )
}

fn payload_too_large() -> Response {
    json_response(
        StatusCode::PAYLOAD_TOO_LARGE,
        json!({"error": "Request body exceeds the 50 MB limit"}),
    )
}

fn add_cors(builder: axum::http::response::Builder) -> axum::http::response::Builder {
    builder
        .header(ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(
            ACCESS_CONTROL_ALLOW_METHODS,
            "GET, POST, PUT, DELETE, PATCH, OPTIONS",
        )
        .header(ACCESS_CONTROL_ALLOW_HEADERS, "Content-Type, Authorization")
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use axum::body::to_bytes;
    use axum::extract::Request;
    use axum::routing::any;
    use axum::{Json, Router};

    use super::{start_server, ServerConfig};

    async fn echo(request: Request) -> Json<serde_json::Value> {
        let (parts, body) = request.into_parts();
        let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
        Json(serde_json::json!({
            "method": parts.method.as_str(),
            "path": parts.uri.path(),
            "query": parts.uri.query().unwrap_or(""),
            "body": String::from_utf8_lossy(&bytes),
        }))
    }

    async fn spawn_echo() -> SocketAddr {
        let app = Router::new().route("/{*path}", any(echo));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        addr
    }

    #[tokio::test]
    async fn serves_generated_spec_explicitly() {
        let dir = tempfile::tempdir().unwrap();
        let spec = dir.path().join("project-spec.json");
        std::fs::write(&spec, r#"{"source":"project"}"#).unwrap();

        let addr = start_server(ServerConfig::new(
            String::new(),
            "/".to_string(),
            Some(spec),
            "127.0.0.1".to_string(),
            0,
        ))
        .await
        .unwrap();

        let resp = reqwest::get(format!("http://{addr}/froggy_docs.json"))
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body, serde_json::json!({"source": "project"}));
    }

    #[tokio::test]
    async fn proxies_api_paths_not_starting_with_api() {
        let upstream = spawn_echo().await;
        let addr = start_server(ServerConfig::new(
            format!("http://{upstream}"),
            "/".to_string(),
            None,
            "127.0.0.1".to_string(),
            0,
        ))
        .await
        .unwrap();

        let client = reqwest::Client::new();
        let resp = client
            .post(format!("http://{addr}/v1/items?draft=true"))
            .header("Content-Type", "application/json")
            .body(r#"{"name":"frog"}"#)
            .send()
            .await
            .unwrap();

        assert_eq!(resp.status(), 200);
        let value: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(value["method"], "POST");
        assert_eq!(value["path"], "/v1/items");
        assert_eq!(value["query"], "draft=true");
        assert_eq!(value["body"], r#"{"name":"frog"}"#);
    }
}
