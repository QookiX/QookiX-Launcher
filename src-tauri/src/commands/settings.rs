use crate::launch;
use crate::models::*;
use crate::settings;
use crate::state::AppState;
use serde_json::{json, Value};
use tauri::{Manager, State};

// ---------------------------------------------------------------------------
// Settings & Java
// ---------------------------------------------------------------------------

/// 临时诊断命令：把前端的关键步骤写进应用数据目录下的 diagnostics.log。
/// 打包成 GUI 后看不到 console，前端排查线上问题只能靠落盘。
#[tauri::command]
pub fn log_debug(msg: String) {
    // 单条日志限长，避免前端异常调用无限写盘耗尽磁盘
    const MAX: usize = 4096;
    if msg.len() > MAX {
        let cut = msg
            .char_indices()
            .map(|(i, _)| i)
            .take_while(|&i| i <= MAX)
            .last()
            .unwrap_or(0);
        crate::util::log_line(&msg[..cut]);
    } else {
        crate::util::log_line(&msg);
    }
}

/// 读取设置。
///
/// 返回的是 `settings::frontend_view` 投影：API Key 这类敏感字段不会下发
/// （前端 DevTools 里 `await api.getSettings()` 就能看到返回值），只给
/// `*_set` / `*_hint` 告诉前端配没配、尾号是什么。
#[tauri::command]
pub fn get_settings(state: State<AppState>) -> Result<Value, String> {
    let s = state.settings();
    Ok(settings::frontend_view(&s))
}

#[tauri::command]
pub fn set_settings(app: tauri::AppHandle, state: State<AppState>, patch: Value) -> Result<Value, String> {
    let old_language = state.settings().language.clone();
    let updated = settings::update_settings(&state, patch)?;
    // 托盘是原生菜单，语言变化后重建才能切文案（A113）
    if updated.language != old_language {
        crate::refresh_tray_menu(&app);
    }
    Ok(settings::frontend_view(&updated))
}

/// 关闭窗口确认弹窗的落地动作。
/// `action` 为 "minimize"（最小化到后台）| "quit"（退出程序）；
/// `remember` 为 true 时把该选择写回 `close_behavior`，之后不再询问。
#[tauri::command]
pub fn resolve_close_request(
    app: tauri::AppHandle,
    action: String,
    remember: bool,
) -> Result<(), String> {
    if !matches!(action.as_str(), "minimize" | "quit") {
        return Err(format!("未知的关闭动作: {action}"));
    }
    if remember {
        let state = app.state::<AppState>();
        settings::update_settings(&state, serde_json::json!({ "close_behavior": &action }))?;
    }
    if action == "minimize" {
        if let Some(win) = app.get_webview_window("main") {
            let _ = win.hide();
        }
    } else {
        app.exit(0);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
/// 可用的下载镜像源预设列表。
#[tauri::command]
pub fn list_mirrors() -> Value {
    crate::mirror::presets()
}

/// 镜像/内容 API 地址的公共校验：所有探测命令共用，避免只在一个入口做防护。
fn validate_mirror_base(base: &str) -> Result<String, String> {
    let base = base.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("镜像地址不能为空".into());
    }
    if base.len() > 256 {
        return Err("镜像地址过长".into());
    }
    let parsed = reqwest::Url::parse(base).map_err(|_| "镜像地址无效".to_string())?;
    if parsed.scheme() != "https" {
        return Err("镜像地址必须使用 HTTPS".into());
    }
    let host = parsed.host_str().ok_or("镜像地址缺少主机名")?.to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".local") || !host.contains('.') {
        return Err("镜像地址指向本机或内网，已拒绝".into());
    }
    Ok(base.to_string())
}

/// 域名解析结果也必须落在公网，防止 DNS 指向内网或云元数据地址。
async fn validate_mirror_host(base: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(base).map_err(|_| "镜像地址无效".to_string())?;
    let host = parsed.host_str().ok_or("镜像地址缺少主机名")?.to_ascii_lowercase();
    let is_internal = |ip: std::net::IpAddr| match ip.to_canonical() {
        std::net::IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
        }
        std::net::IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified() || v6.is_unique_local(),
    };
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return if is_internal(ip) {
            Err("镜像地址指向内网，已拒绝".into())
        } else {
            Ok(())
        };
    }
    let mut resolved = false;
    let port = parsed.port_or_known_default().unwrap_or(443);
    for addr in tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|e| format!("镜像地址解析失败: {e}"))?
    {
        resolved = true;
        if is_internal(addr.ip()) {
            return Err("镜像地址解析到内网，已拒绝".into());
        }
    }
    if !resolved {
        return Err("镜像地址没有可用的解析结果".into());
    }
    Ok(())
}

/// 测试镜像源连通性并返回首字节耗时（毫秒）。
/// `base` 为空串表示测试官方源。仅发一个 GET 并读取状态，不下载正文。
#[tauri::command]
pub async fn test_mirror(state: State<'_, AppState>, base: String) -> Result<Value, String> {
    let url = if base.trim().is_empty() {
        crate::mirror::OFFICIAL_MANIFEST.to_string()
    } else {
        let base = validate_mirror_base(&base)?;
        validate_mirror_host(&base).await?;
        format!("{base}/mc/game/version_manifest_v2.json")
    };
    let start = std::time::Instant::now();
    let resp = state
        .client
        .get(&url)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("连接失败: {e}"))?;
    let ms = start.elapsed().as_millis() as u64;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    Ok(json!({ "ok": true, "ms": ms, "url": url }))
}

/// 可用的「内容 API 镜像」预设列表（发现页 / 内容详情用，与下载镜像相互独立）。
#[tauri::command]
pub fn list_content_mirrors() -> Value {
    crate::mirror::content_presets()
}

/// 测试内容 API 镜像连通性并返回耗时（毫秒）。
///
/// `base` 为空串表示测试官方源；否则按「镜像根地址」拼出 Modrinth 搜索接口。
/// 只发一个 limit=1 的搜索请求，不拉正文，测的是发现页真实会走的路径。
#[tauri::command]
pub async fn test_content_mirror(
    state: State<'_, AppState>,
    base: String,
) -> Result<Value, String> {
    let base = if base.trim().is_empty() {
        String::new()
    } else {
        let base = validate_mirror_base(&base)?;
        validate_mirror_host(&base).await?;
        base
    };
    let api = crate::mirror::content_api_from(&base, "modrinth");
    let url = format!("{api}/search?query=test&limit=1");
    let start = std::time::Instant::now();
    let resp = state
        .client
        .get(&url)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("连接失败: {e}"))?;
    let ms = start.elapsed().as_millis() as u64;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    Ok(json!({ "ok": true, "ms": ms, "url": url }))
}

/// 测试下载代理配置是否可用。
/// 用传入的 `proxy_mode`/`proxy` 临时构建客户端访问官方 manifest，
/// 返回首字节耗时（毫秒）。`proxy` 仅在 `proxy_mode == "custom"` 时生效。
#[tauri::command]
pub async fn test_proxy(proxy_mode: String, proxy: Option<String>) -> Result<Value, String> {
    // 自定义模式必须给出合法的代理地址，否则 http_client 会退化为直连，
    // 导致「没填地址也测试成功」——这里先校验，避免误报成功。
    if proxy_mode == "custom" {
        let addr = proxy.as_deref().unwrap_or("").trim();
        if addr.is_empty() {
            return Err("请先填写代理地址".to_string());
        }
        if reqwest::Proxy::all(addr).is_err() {
            return Err("代理地址格式不正确，应类似 http://127.0.0.1:7890 或 socks5://127.0.0.1:1080".to_string());
        }
    }
    let client = settings::http_client(&proxy_mode, proxy.as_deref());
    let url = crate::mirror::OFFICIAL_MANIFEST.to_string();
    let start = std::time::Instant::now();
    let resp = client
        .get(&url)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("连接失败: {e}"))?;
    let ms = start.elapsed().as_millis() as u64;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    Ok(json!({ "ok": true, "ms": ms, "url": url }))
}

/// Move/copy the launcher data root to a new directory.
/// `mode`: "move" | "copy" | "pointer". Returns the new data dir; the caller
/// should restart for the change to fully take effect.
#[tauri::command]
pub fn change_data_dir(
    state: State<AppState>,
    new_dir: String,
    mode: String,
) -> Result<Value, String> {
    let new_dir = settings::change_data_dir(&state, &new_dir, &mode)?;
    Ok(json!({ "ok": true, "new_dir": new_dir, "need_restart": true, "scheduled": mode != "pointer" }))
}

#[tauri::command]
pub fn data_root_migration_error() -> Option<String> {
    let bootstrap = settings::bootstrap_root(settings::portable_data_dir());
    crate::data_root_migration::latest_error(&bootstrap)
}

#[tauri::command]
pub fn cancel_failed_data_root_migration() -> Result<(), String> {
    let bootstrap = settings::bootstrap_root(settings::portable_data_dir());
    crate::data_root_migration::cancel_failed(&bootstrap)
}

/// 在系统文件管理器中打开启动器数据目录（设置页「打开」按钮）。
/// 前端不能直接 `openUrl("file://…")`：opener 插件默认权限只放行
/// `http/https/mailto/tel`，file:// 会被作用域拦掉。
#[tauri::command]
pub fn reveal_data_dir(app: tauri::AppHandle, state: State<AppState>) -> Result<(), String> {
    crate::fsutil::reveal(&app, &state.root)
}

/// Auto-detect system memory and return (total, used, available) + recommended (max, min) in MB.
#[tauri::command]
pub fn auto_detect_memory() -> Result<Value, String> {
    // One snapshot instead of three separate refreshes.
    let (total, used, available) = crate::settings::memory_snapshot_mb()
        .ok_or("无法检测系统内存")?;
    let (max, min) = crate::settings::recommended_memory(available, 0);
    Ok(json!({
        "total_mb": total,
        "used_mb": used,
        "available_mb": available,
        "max_mb": max,
        "min_mb": min
    }))
}

#[tauri::command]
pub async fn detect_java(
    state: State<'_, AppState>,
    refresh: Option<bool>,
) -> Result<JavaDetection, String> {
    let force = refresh.unwrap_or(false);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Use cache unless manually forced to refresh
    if !force {
        if let Some((_ts, list)) = state.java_cache.lock().unwrap().as_ref() {
            return Ok(JavaDetection {
                candidates: list.clone(),
                selected: list.first().cloned(),
            });
        }
    }
    let root = state.root.clone();
    let runtimes = root.join("runtimes");
    // Reuse the persisted cache when possible; `force` re-scans and updates it.
    let (ts, candidates) = tauri::async_runtime::spawn_blocking(move || {
        crate::java::cached_detect(&root, &runtimes, now, force)
    })
    .await
    .map_err(|err| err.to_string())?;
    let selected = candidates.first().cloned();
    *state.java_cache.lock().unwrap() = Some((ts, candidates.clone()));
    Ok(JavaDetection { candidates, selected })
}

/// Download a Java runtime of the given major version (if not already present).
#[tauri::command]
pub async fn download_java(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    major: u32,
) -> Result<JavaInfo, String> {
    crate::java::download_java_runtime(app, &state, major).await
}

/// Recommended Java for an instance: required major + best available match.
#[tauri::command]
pub async fn recommend_java(state: State<'_, AppState>, instance_id: String) -> Result<Value, String> {
    let instance = crate::instances::get_instance(&state, &instance_id)?;
    let required = launch::required_java_for(&state, &instance);
    let best = launch::find_best_java(&state, required).await;
    Ok(json!({
        "required": required,
        "java": best,
        "needDownload": best.as_ref().map(|j| j.major < required).unwrap_or(true),
    }))
}
