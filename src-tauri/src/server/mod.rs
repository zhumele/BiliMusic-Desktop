//! fnOS / 浏览器模式：把 Tauri 命令通过 HTTP 暴露出来。
//!
//! 复用桌面端完全相同的 `#[tauri::command]` 注册表，用 Tauri 的 MockRuntime
//! 承载无窗口 App，HTTP 请求转换为一次 IPC 调用。

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path as AxPath, State as AxState};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use tauri::Manager;
use tauri::ipc::{CallbackFn, InvokeBody, InvokeResponseBody};

use crate::infrastructure::database::Database;
use crate::infrastructure::diagnostics::Diagnostics;
use crate::infrastructure::media_proxy::MediaProxy;
use crate::infrastructure::providers::bilibili::BilibiliProvider;
#[cfg(any(not(feature = "external-desktop-plugins"), test))]
use crate::infrastructure::providers::hot_search::HotSearchProvider;
use crate::infrastructure::providers::lrclib::LrclibProvider;
use crate::infrastructure::providers::music_catalog::MusicCatalogProvider;
use crate::infrastructure::repositories::auth::AuthRepository;
use crate::infrastructure::update_install::UpdateState;

type Mock = tauri::test::MockRuntime;

pub struct ServerState {
    app: tauri::AppHandle<Mock>,
    web_dir: PathBuf,
    http: reqwest::Client,
}

impl ServerState {
    /// MediaProxy 可能在播放时重建监听端口，这里每次按当前地址取值。
    async fn proxy_base(&self) -> String {
        self.app.state::<MediaProxy>().base_url().await
    }
}

/// 启动 HTTP 服务（阻塞直到进程退出）。
pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let data_dir = data_dir();
    eprintln!("[server] data_dir = {}", data_dir.display());
    std::fs::create_dir_all(&data_dir)
        .map_err(|e| format!("创建数据目录 {} 失败: {e}", data_dir.display()))?;
    let web_dir = web_dir();
    eprintln!("[server] web_dir = {}", web_dir.display());
    let host = std::env::var("BILIMUSIC_HOST").unwrap_or_else(|_| DEFAULT_HOST.into());
    let port: u16 = std::env::var("BILIMUSIC_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(8899);

    eprintln!("[server] initializing requests");
    crate::infrastructure::providers::bilibili::initialize_requests(&data_dir);

    eprintln!("[server] opening database");
    let database = Database::open_at(data_dir.clone())
        .map_err(|e| format!("打开数据库 {} 失败: {e}", data_dir.display()))?;
    eprintln!("[server] starting media proxy");
    let media_proxy = MediaProxy::start_at(&data_dir)
        .await
        .map_err(|e| format!("启动媒体代理失败: {e}"))?;
    eprintln!("[server] creating bilibili provider");
    let bilibili = BilibiliProvider::new().map_err(|e| format!("初始化 B 站客户端失败: {e}"))?;
    let saved_cookie = database.0.lock().ok().and_then(|connection| {
        AuthRepository::get_cookie(&connection, "bilibili")
            .ok()
            .flatten()
    });
    bilibili.set_session_cookie(saved_cookie).await;

    eprintln!("[server] building mock tauri app");
    let builder = tauri::test::mock_builder().manage(UpdateState::default());
    let app = crate::register_commands(builder)
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .map_err(|e| format!("构建 Tauri 应用失败: {e}"))?;
    app.manage(Diagnostics::open(data_dir.join("diagnostics-v1")));
    app.manage(database);
    app.manage(media_proxy);
    app.manage(bilibili);
    app.manage(LrclibProvider::new().map_err(|e| format!("初始化歌词源失败: {e}"))?);
    app.manage(MusicCatalogProvider::new().map_err(|e| format!("初始化音乐库失败: {e}"))?);
    // 0.4.6 新增：热搜缓存（与 providers::hot_search 的模块 cfg 保持一致；
    // 开启 external-desktop-plugins 时热搜改由外部插件提供）。
    #[cfg(any(not(feature = "external-desktop-plugins"), test))]
    app.manage(
        HotSearchProvider::new(Some(data_dir.join("music-hot-search-v1")))
            .map_err(|e| format!("初始化热搜缓存失败: {e}"))?,
    );
    // 离线歌词/字幕伴侣任务与 media_set_subtitle_preference 需要的状态。
    app.manage(crate::infrastructure::offline_media::OfflineMedia::default());
    // upstream 0.5.1 新增的插件注册表。server 模式没有第二个 WebView，
    // PluginHost / PluginServices 不注册；这里只保留纯逻辑的快照/市场能力，
    // 供 plugin_market_* 等不依赖窗口的命令使用（构造为纯内存，无 IO）。
    app.manage(crate::infrastructure::plugins::PluginRegistry::new(
        data_dir.join("plugins-v1"),
        env!("CARGO_PKG_VERSION")
            .parse()
            .map_err(|e| format!("解析应用版本失败: {e}"))?,
        "app.bilimusic",
    ));
    app.manage(crate::interface::recommendation::RecommendationState::new(
        app.handle(),
    ));
    app.manage(crate::sync::SyncState::default());
    // upstream 0.5.3 新增：下载任务运行态（download_run/download_pause/download_cancel）。
    app.manage(crate::interface::downloads::ActiveDownloads::default());

    eprintln!("[server] creating mock webview window");
    let builder = tauri::WebviewWindowBuilder::new(&app, "main", Default::default());
    // 无桌面会话时 $HOME/XDG 数据目录通常不可写，Tauri 默认会用
    // app_local_data_dir 作为 webview 数据目录并 create_dir_all，导致
    // Permission denied。这里显式指定到包自己的可写数据目录。
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    let builder = builder.data_directory(data_dir.join("webview"));
    builder
        .build()
        .map_err(|e| format!("创建 webview 失败: {e}"))?;

    let state = Arc::new(ServerState {
        app: app.handle().clone(),
        web_dir: web_dir.clone(),
        http: reqwest::Client::builder()
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .build()?,
    });

    let router = Router::new()
        .route("/api/health", get(health))
        .route("/api/invoke/{command}", post(invoke))
        .route("/media/{*path}", get(media).head(media))
        .fallback(static_file)
        .with_state(state);

    eprintln!("[server] binding listener on {}:{}", host, port);
    let (listener, bound_host) = bind_listener(&host, port).await?;
    eprintln!(
        "BiliMusic web server listening on http://{bound_host}:{port} (data: {}, web: {})",
        data_dir.display(),
        web_dir.display()
    );
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

/// 绑定监听端口。
///
/// 默认监听 `::`（IPv6 通配）。Linux 默认 `net.ipv6.bindv6only=0`，因此同一个
/// socket 同时接受 IPv4 与 IPv6 连接，飞牛桌面用 IPv4 访问、手机用 IPv6 访问
/// 都能进；只监听 `0.0.0.0` 时 IPv6 客户端会直接被拒绝（ENETUNREACH/ECONNREFUSED）。
///
/// 内核禁用 IPv6（`ipv6.disable=1` 或没有 `::` 地址）时 `::` 绑定会失败，这里
/// 回退到 `0.0.0.0`，保证纯 IPv4 环境仍然可用。显式传入 `BILIMUSIC_HOST` 时
/// 按用户给的值绑定，不做回退。
async fn bind_listener(
    host: &str,
    port: u16,
) -> Result<(tokio::net::TcpListener, String), Box<dyn std::error::Error>> {
    match tokio::net::TcpListener::bind((host, port)).await {
        Ok(listener) => Ok((listener, host.to_string())),
        Err(error) if host == DEFAULT_HOST => {
            eprintln!("[server] 监听 {host}:{port} 失败（{error}），回退到 {FALLBACK_HOST}");
            let listener = tokio::net::TcpListener::bind((FALLBACK_HOST, port))
                .await
                .map_err(|e| format!("监听 {FALLBACK_HOST}:{port} 失败: {e}"))?;
            Ok((listener, FALLBACK_HOST.to_string()))
        }
        Err(error) => Err(format!("监听 {host}:{port} 失败: {error}").into()),
    }
}

/// 默认监听地址：双栈通配，同时覆盖 IPv4 与 IPv6。
const DEFAULT_HOST: &str = "::";
/// 内核没有 IPv6 时的回退地址。
const FALLBACK_HOST: &str = "0.0.0.0";

fn data_dir() -> PathBuf {
    std::env::var_os("BILIMUSIC_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|home| PathBuf::from(home).join(".bilimusic"))
        })
        .unwrap_or_else(|| PathBuf::from(".bilimusic"))
}

fn web_dir() -> PathBuf {
    std::env::var_os("BILIMUSIC_WEB_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|dir| dir.join("web")))
        })
        .unwrap_or_else(|| PathBuf::from("web"))
}

async fn shutdown_signal() {
    let mut terminate =
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(signal) => signal,
            Err(_) => return std::future::pending::<()>().await,
        };
    tokio::select! {
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    eprintln!("BiliMusic web server shutting down");
}

async fn health(AxState(state): AxState<Arc<ServerState>>) -> Response {
    let value =
        dispatch(&state, "app_health", json!({})).unwrap_or_else(|_| json!({ "status": "ok" }));
    json_response(StatusCode::OK, &value)
}

async fn invoke(
    AxState(state): AxState<Arc<ServerState>>,
    AxPath(command): AxPath<String>,
    body: Bytes,
) -> Response {
    let args: Value = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&body) {
            Ok(value) => value,
            Err(error) => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &json!({
                        "code": "BAD_REQUEST",
                        "message": format!("参数不是合法 JSON: {error}"),
                        "retryable": false,
                    }),
                );
            }
        }
    };

    match dispatch(&state, &command, args) {
        Ok(value) => {
            let text = serde_json::to_string(&value).unwrap_or_else(|_| "null".into());
            let proxy_base = state.proxy_base().await;
            let text = if proxy_base.is_empty() {
                text
            } else {
                text.replace(&proxy_base, "/media")
            };
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
                text,
            )
                .into_response()
        }
        Err(error) => json_response(StatusCode::BAD_REQUEST, &normalize_error(error)),
    }
}

fn dispatch(state: &ServerState, command: &str, args: Value) -> Result<Value, Value> {
    let webview = state.app.get_webview_window("main").ok_or_else(
        || json!({ "code": "NO_WEBVIEW", "message": "webview 尚未初始化", "retryable": true }),
    )?;
    let body = if args.is_object() {
        InvokeBody::Json(args)
    } else {
        InvokeBody::default()
    };
    let request = tauri::webview::InvokeRequest {
        cmd: command.to_string(),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: "tauri://localhost"
            .parse()
            .unwrap_or_else(|_| "tauri://localhost".parse().expect("valid url")),
        body,
        headers: HeaderMap::new(),
        invoke_key: tauri::test::INVOKE_KEY.to_string(),
    };
    match tauri::test::get_ipc_response(&webview, request) {
        Ok(InvokeResponseBody::Json(text)) => {
            Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
        }
        Ok(InvokeResponseBody::Raw(bytes)) => {
            use base64::Engine;
            Ok(Value::String(
                base64::engine::general_purpose::STANDARD.encode(bytes),
            ))
        }
        Err(error) => Err(error),
    }
}

fn normalize_error(error: Value) -> Value {
    match error {
        Value::Object(mut map) if map.contains_key("message") => {
            map.entry("code")
                .or_insert_with(|| Value::String("INVOKE_ERROR".into()));
            map.entry("retryable").or_insert(Value::Bool(false));
            Value::Object(map)
        }
        Value::String(message) => json!({
            "code": "INVOKE_ERROR",
            "message": message,
            "retryable": false,
        }),
        other => json!({
            "code": "INVOKE_ERROR",
            "message": other.to_string(),
            "retryable": false,
        }),
    }
}

fn json_response(status: StatusCode, value: &Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        serde_json::to_string(value).unwrap_or_else(|_| "null".into()),
    )
        .into_response()
}

/// 反向代理到进程内 MediaProxy，保留 Range / 206，保证拖动进度可用。
async fn media(
    AxState(state): AxState<Arc<ServerState>>,
    AxPath(path): AxPath<String>,
    headers: HeaderMap,
) -> Response {
    let proxy_base = state.proxy_base().await;
    let upstream = format!("{}/{}", proxy_base, path.trim_start_matches('/'));
    let mut request = state.http.get(&upstream);
    if let Some(range) = headers.get(header::RANGE) {
        request = request.header(header::RANGE, range.clone());
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                format!("media proxy error: {error}"),
            )
                .into_response();
        }
    };

    let status = response.status();
    let mut builder = Response::builder().status(status);
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
        header::ETAG,
        header::LAST_MODIFIED,
        header::CACHE_CONTROL,
    ] {
        if let Some(value) = response.headers().get(&name) {
            builder = builder.header(name, value);
        }
    }
    let stream = response.bytes_stream();
    builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

const MIME_CSS: &str = "text/css; charset=utf-8";
const MIME_HTML: &str = "text/html; charset=utf-8";
const MIME_JS: &str = "text/javascript; charset=utf-8";
const MIME_JSON: &str = "application/json; charset=utf-8";

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|value| value.to_str()) {
        Some("html") => MIME_HTML,
        Some("js") | Some("mjs") => MIME_JS,
        Some("css") => MIME_CSS,
        Some("json") | Some("map") => MIME_JSON,
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("ico") => "image/x-icon",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("wasm") => "application/wasm",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

async fn static_file(AxState(state): AxState<Arc<ServerState>>, uri: Uri) -> Response {
    let raw = uri.path().trim_start_matches('/');
    let relative = Path::new(raw);
    let safe = !relative.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    });
    let candidate = if raw.is_empty() || !safe {
        None
    } else {
        let path = state.web_dir.join(relative);
        tokio::fs::metadata(&path)
            .await
            .ok()
            .filter(|meta| meta.is_file())
            .map(|_| path)
    };

    if let Some(path) = candidate {
        return serve_file(&path).await;
    }
    // SPA fallback
    let index = state.web_dir.join("index.html");
    if tokio::fs::metadata(&index).await.is_ok() {
        return serve_file(&index).await;
    }
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "BiliMusic web assets not found",
    )
        .into_response()
}

async fn serve_file(path: &Path) -> Response {
    match tokio::fs::read(path).await {
        Ok(bytes) => {
            let cache = if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == "index.html")
            {
                "no-cache"
            } else {
                "public, max-age=3600"
            };
            let mut headers = HeaderMap::new();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(content_type(path)),
            );
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
            (headers, bytes).into_response()
        }
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("read {} failed: {error}", path.display()),
        )
            .into_response(),
    }
}
